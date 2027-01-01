//! Extension repositories: an `index.json` listing the extensions a
//! repository offers, and the component files next to it.
//!
//! A repository is named by its index's URL, by the folder that holds
//! `index.json`, or by a GitHub repository as `github:owner/repo`. Private
//! repositories take credentials, which are sent only to the index's own
//! origin.

use std::io::Read;
use std::sync::Arc;
use std::time::Duration;

use reqwest::StatusCode;
use reqwest::Url;
use reqwest::blocking::Client;
use reqwest::header::{AUTHORIZATION, HeaderName, HeaderValue, WWW_AUTHENTICATE};
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};

use crate::resolve::{PublicResolver, private_literal};
use crate::{MAX_FIELD, valid_id};

/// The largest index the server reads.
const MAX_INDEX: u64 = 1 << 20;
/// Indexes can't list more extensions than this.
const MAX_ENTRIES: usize = 1_000;
/// The largest component the server downloads.
const MAX_COMPONENT: u64 = 32 << 20;
const TIMEOUT: Duration = Duration::from_secs(30);
/// The newest version of the repository format this server reads. See
/// `docs/extension-repositories.md`.
pub const SPEC_VERSION: u32 = 1;
/// The most headers a `headers` credential can send.
const MAX_HEADERS: usize = 8;

/// A repository's `index.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Index {
    /// The version of the repository format the index is written in; absent
    /// means 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec: Option<u32>,
    /// What the repository calls itself.
    #[serde(default)]
    pub name: Option<String>,
    pub extensions: Vec<IndexEntry>,
}

/// One extension a repository offers. Its id, version and sites must match
/// the manifest inside the component.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexEntry {
    pub id: String,
    pub name: String,
    pub version: String,
    /// The component's URL, relative to the index.
    pub file: String,
    /// The component's SHA-256 digest in lowercase hex.
    pub sha256: String,
    #[serde(default)]
    pub sites: Vec<String>,
    #[serde(default)]
    pub languages: Vec<String>,
    /// What the extension needs beyond plain requests, such as `browser`.
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// What the extension's chapters come in: `images`, `epub` or `pdf`.
    /// Empty means images.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub formats: Vec<String>,
    /// The orders the extension lists readers' comments in, `top`, `newest`
    /// or `oldest`, the site's default first. Empty means it gives only a
    /// count; absent means it gives no comments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comments: Option<Vec<String>>,
    /// The oldest Chek server release that runs this build, such as
    /// `0.6.0`. Absent means any server that links its contract.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_server: Option<String>,
    /// Older builds of the same extension, newest first, for servers too
    /// old to run this one. Servers that predate the field ignore it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub previous: Vec<IndexEntry>,
}

impl IndexEntry {
    /// Whether this build, leaving `previous` aside, runs on this server.
    pub fn runs_here(&self) -> bool {
        self.min_server
            .as_deref()
            .is_none_or(|needed| at_least(SERVER_VERSION, needed))
    }

    /// The newest build this server runs: this one, or the first of
    /// `previous` that runs here.
    pub fn build_for_server(&self) -> Option<&IndexEntry> {
        std::iter::once(self)
            .chain(&self.previous)
            .find(|build| build.runs_here())
    }

    /// The oldest server release that runs any of the builds listed, for
    /// saying what to update to when none runs here.
    pub fn oldest_min_server(&self) -> Option<&str> {
        std::iter::once(self)
            .chain(&self.previous)
            .map(|build| build.min_server.as_deref())
            .min_by(|a, b| match (a, b) {
                (None, None) => std::cmp::Ordering::Equal,
                (None, _) => std::cmp::Ordering::Less,
                (_, None) => std::cmp::Ordering::Greater,
                (Some(a), Some(b)) => compare_versions(a, b),
            })
            .flatten()
    }
}

/// The Chek release this server is, which index entries' `minServer` is
/// compared with.
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// A release's major, minor and patch numbers. A pre-release or build
/// suffix is ignored, so a server built from `0.6.0-dev` counts as 0.6.0.
pub fn parse_version(version: &str) -> Option<[u64; 3]> {
    let core = version.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let mut numbers = [0; 3];
    for number in &mut numbers {
        let part = parts.next()?;
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *number = part.parse().ok()?;
    }
    parts.next().is_none().then_some(numbers)
}

/// Orders two release versions, putting one that doesn't parse first.
pub fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    parse_version(a).cmp(&parse_version(b))
}

/// Whether release `have` is `needed` or newer.
pub fn at_least(have: &str, needed: &str) -> bool {
    compare_versions(have, needed).is_ge()
}

/// How to sign in to a private repository.
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Credentials {
    /// `Authorization: Bearer`, such as a GitHub access token.
    Bearer { token: String },
    /// HTTP Basic.
    Basic { username: String, password: String },
    /// Any other header, such as an API key.
    Header { name: String, value: String },
    /// Several headers, such as the ID and secret of a Cloudflare Access
    /// service token.
    Headers { headers: Vec<NamedHeader> },
}

/// One header of [`Credentials::Headers`].
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NamedHeader {
    pub name: String,
    pub value: String,
}

// Credentials are secrets, so they never reach a log.
impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = match self {
            Credentials::Bearer { .. } => "Bearer",
            Credentials::Basic { .. } => "Basic",
            Credentials::Header { .. } => "Header",
            Credentials::Headers { .. } => "Headers",
        };
        write!(f, "Credentials::{kind}(..)")
    }
}

impl Credentials {
    /// Checks the credentials can be sent as a header.
    pub fn check(&self) -> Result<(), RepositoryError> {
        let invalid = |what: &str| Err(RepositoryError::Credentials(what.to_owned()));
        match self {
            Credentials::Bearer { token } if token.trim().is_empty() => {
                invalid("the token is empty")
            }
            Credentials::Basic { username, .. } if username.is_empty() => {
                invalid("the username is empty")
            }
            Credentials::Header { name, .. } if HeaderName::try_from(name.as_str()).is_err() => {
                invalid("the header name isn't valid")
            }
            Credentials::Headers { headers } if headers.is_empty() => {
                invalid("there are no headers")
            }
            Credentials::Headers { headers } if headers.len() > MAX_HEADERS => {
                invalid(&format!("there are more than {MAX_HEADERS} headers"))
            }
            Credentials::Headers { headers }
                if headers
                    .iter()
                    .any(|h| HeaderName::try_from(h.name.as_str()).is_err()) =>
            {
                invalid("a header name isn't valid")
            }
            _ => match self.headers() {
                Some(_) => Ok(()),
                None => invalid("a value can't be sent as a header"),
            },
        }
    }

    fn headers(&self) -> Option<Vec<(HeaderName, HeaderValue)>> {
        use base64::Engine;
        let pairs = match self {
            Credentials::Bearer { token } => {
                vec![(AUTHORIZATION, format!("Bearer {}", token.trim()))]
            }
            Credentials::Basic { username, password } => vec![(
                AUTHORIZATION,
                format!(
                    "Basic {}",
                    base64::engine::general_purpose::STANDARD
                        .encode(format!("{username}:{password}"))
                ),
            )],
            Credentials::Header { name, value } => {
                vec![(HeaderName::try_from(name.as_str()).ok()?, value.clone())]
            }
            Credentials::Headers { headers } => headers
                .iter()
                .map(|h| Some((HeaderName::try_from(h.name.as_str()).ok()?, h.value.clone())))
                .collect::<Option<_>>()?,
        };
        pairs
            .into_iter()
            .map(|(name, value)| {
                let mut value = HeaderValue::try_from(value).ok()?;
                value.set_sensitive(true);
                Some((name, value))
            })
            .collect()
    }
}

/// How a private repository asked to be signed in to, from the scheme of
/// its `WWW-Authenticate` header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Challenge {
    Bearer,
    Basic,
    /// Another scheme, or none: the repository refused without saying how
    /// to sign in, as a host checking a custom header does.
    Other,
}

impl Challenge {
    /// Reads the first scheme a `WWW-Authenticate` header offers.
    pub fn parse(header: Option<&str>) -> Self {
        let scheme = header
            .and_then(|h| h.split([' ', ',']).find(|s| !s.is_empty()))
            .unwrap_or("");
        if scheme.eq_ignore_ascii_case("bearer") {
            Challenge::Bearer
        } else if scheme.eq_ignore_ascii_case("basic") {
            Challenge::Basic
        } else {
            Challenge::Other
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RepositoryError {
    #[error("`{0}` isn't an HTTPS URL")]
    NotHttps(String),
    #[error("couldn't fetch the index: {0}")]
    Fetch(String),
    #[error("the index is invalid: {0}")]
    Invalid(String),
    #[error("the credentials can't be used: {0}")]
    Credentials(String),
    /// The repository refused, or looks private: it answered 401 or 403,
    /// or is a host known to answer otherwise (see [`get`]). `signed` says
    /// whether credentials were sent, and so were refused rather than
    /// missing.
    #[error("{}", unauthorized_message(url, *status, *signed))]
    Unauthorized {
        url: String,
        status: u16,
        challenge: Challenge,
        signed: bool,
    },
}

fn unauthorized_message(url: &str, status: u16, signed: bool) -> String {
    let why = if signed {
        "it refused the credentials"
    } else if status == 401 || status == 403 {
        "it's private and needs credentials"
    } else {
        "it may be private and need credentials, or the address may be wrong"
    };
    format!("{url} answered {status}; {why}")
}

/// Turns what a user typed into the URL of the repository's index, which is
/// how the repository is stored. It accepts:
///
/// - the index itself, such as `https://example.org/chek/index.json`;
/// - the folder holding it, such as `https://chek.page/extensions`, with or
///   without `https://`;
/// - a GitHub repository as `github:owner/repo`, optionally with a branch
///   or tag as `@ref` and a folder as `/path`, read from the repository's
///   raw files.
pub fn repository_url(input: &str) -> Result<String, RepositoryError> {
    let input = input.trim();
    let not_https = || RepositoryError::NotHttps(input.to_owned());
    let url = if let Some(github) = input.strip_prefix("github:") {
        github_url(github).ok_or_else(not_https)?
    } else if input.contains("://") {
        input.to_owned()
    } else {
        format!("https://{input}")
    };
    let mut parsed = Url::parse(&url).map_err(|_| not_https())?;
    if parsed.scheme() != "https" || parsed.host_str().is_none() {
        return Err(not_https());
    }
    // The address is shown to everyone who can use the repository and kept
    // in fetch errors, so a password in it would leak.
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(RepositoryError::Credentials(
            "the address has a user name or password in it; give them as credentials instead"
                .to_owned(),
        ));
    }
    if !parsed.path().ends_with(".json") {
        if !parsed.path().ends_with('/') {
            let path = format!("{}/", parsed.path());
            parsed.set_path(&path);
        }
        parsed = parsed.join("index.json").map_err(|_| not_https())?;
    }
    Ok(parsed.to_string())
}

/// `owner/repo[@ref][/path]` as the raw URL of the folder holding the
/// index. Without a ref, GitHub serves the default branch as `HEAD`.
fn github_url(spec: &str) -> Option<String> {
    let mut parts = spec.trim_matches('/').splitn(3, '/');
    let owner = parts.next().filter(|s| !s.is_empty())?;
    let repo = parts.next().filter(|s| !s.is_empty())?;
    let path = parts.next().unwrap_or("");
    let (repo, reference) = match repo.split_once('@') {
        Some((repo, reference)) if !reference.is_empty() => (repo, reference),
        Some(_) => return None,
        None => (repo, "HEAD"),
    };
    let plain = |s: &str| {
        s.bytes().any(|b| b != b'.')
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    };
    if !plain(owner) || !plain(repo) || reference.contains("..") {
        return None;
    }
    Some(format!(
        "https://raw.githubusercontent.com/{owner}/{repo}/{reference}/{path}"
    ))
}

/// Which addresses a repository fetch may reach.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    /// Only public addresses. For repositories a user added for
    /// themselves, so a user can't make the server reach its own network.
    Public,
    /// Any address, including the server's own network. For server-wide
    /// repositories, which only an admin adds, so a self-hoster can keep
    /// one on their LAN.
    Any,
}

/// Fetches and checks a repository's index.
pub fn fetch_index(
    url: &str,
    credentials: Option<&Credentials>,
    reach: Reach,
) -> Result<Index, RepositoryError> {
    let bytes = get(url, url, credentials, MAX_INDEX, reach)?;
    parse_index(&bytes)
}

/// Reads an index fetched earlier.
pub fn parse_index(bytes: &[u8]) -> Result<Index, RepositoryError> {
    let mut index: Index =
        serde_json::from_slice(bytes).map_err(|e| RepositoryError::Invalid(e.to_string()))?;
    if let Some(spec) = index.spec.filter(|&spec| spec > SPEC_VERSION) {
        return Err(RepositoryError::Invalid(format!(
            "it's written in repository format {spec}, and this server reads up to {SPEC_VERSION}; update Chek"
        )));
    }
    if index.spec == Some(0) {
        return Err(RepositoryError::Invalid(
            "repository formats count from 1".to_owned(),
        ));
    }
    if index.extensions.len() > MAX_ENTRIES {
        return Err(RepositoryError::Invalid(format!(
            "lists {} extensions; the limit is {MAX_ENTRIES}",
            index.extensions.len()
        )));
    }
    if let Some(name) = &mut index.name {
        crate::truncate(name, MAX_FIELD);
    }
    let builds: usize = index.extensions.iter().map(|e| 1 + e.previous.len()).sum();
    if builds > MAX_ENTRIES {
        return Err(RepositoryError::Invalid(format!(
            "lists {builds} builds; the limit is {MAX_ENTRIES}"
        )));
    }
    for entry in &index.extensions {
        for build in &entry.previous {
            if build.id != entry.id {
                return Err(RepositoryError::Invalid(format!(
                    "`{}` lists a previous build of `{}`",
                    entry.id, build.id
                )));
            }
            if !build.previous.is_empty() {
                return Err(RepositoryError::Invalid(format!(
                    "a previous build of `{}` lists previous builds of its own",
                    entry.id
                )));
            }
        }
    }
    for entry in index
        .extensions
        .iter()
        .flat_map(|e| std::iter::once(e).chain(&e.previous))
    {
        if let Some(version) = &entry.min_server
            && parse_version(version).is_none()
        {
            return Err(RepositoryError::Invalid(format!(
                "`{}` has minServer `{version}`, which isn't a release such as 0.6.0",
                entry.id
            )));
        }
        if !valid_id(&entry.id) {
            return Err(RepositoryError::Invalid(format!(
                "extension id `{}` isn't in reverse-DNS form",
                entry.id
            )));
        }
        if !is_digest(&entry.sha256) {
            return Err(RepositoryError::Invalid(format!(
                "`{}` has no lowercase hex SHA-256 digest",
                entry.id
            )));
        }
        if entry.name.trim().is_empty()
            || entry.version.trim().is_empty()
            || entry.name.len() > MAX_FIELD
            || entry.version.len() > MAX_FIELD
        {
            return Err(RepositoryError::Invalid(format!(
                "`{}` needs a name and version of at most {MAX_FIELD} bytes",
                entry.id
            )));
        }
    }
    Ok(index)
}

/// Downloads an entry's component from the repository at `index_url` and
/// checks it against the entry's digest.
pub fn download(
    index_url: &str,
    entry: &IndexEntry,
    credentials: Option<&Credentials>,
    reach: Reach,
) -> Result<Vec<u8>, RepositoryError> {
    let base =
        Url::parse(index_url).map_err(|_| RepositoryError::NotHttps(index_url.to_owned()))?;
    let url = base
        .join(&entry.file)
        .map_err(|e| RepositoryError::Invalid(format!("`{}`: {e}", entry.file)))?;
    let bytes = get(url.as_str(), index_url, credentials, MAX_COMPONENT, reach)?;
    if sha256_hex(&bytes) != entry.sha256 {
        return Err(RepositoryError::Invalid(format!(
            "{url} doesn't match the digest in the index"
        )));
    }
    Ok(bytes)
}

/// A component's SHA-256 digest in lowercase hex, as indexes write it.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub(crate) fn is_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Sends a GET over HTTPS and reads at most `max` bytes. Credentials go
/// only to the index's origin, and a request carrying them isn't followed
/// to another origin, so a repository can't send them elsewhere.
fn get(
    url: &str,
    index_url: &str,
    credentials: Option<&Credentials>,
    max: u64,
    reach: Reach,
) -> Result<Vec<u8>, RepositoryError> {
    let url = Url::parse(url).map_err(|_| RepositoryError::NotHttps(url.to_owned()))?;
    if url.scheme() != "https" {
        return Err(RepositoryError::NotHttps(url.to_string()));
    }
    let public = reach == Reach::Public;
    if public && private_literal(&url) {
        return Err(RepositoryError::Fetch(format!(
            "{url} isn't on a public address"
        )));
    }
    let origin = Url::parse(index_url)
        .map_err(|_| RepositoryError::NotHttps(index_url.to_owned()))?
        .origin();
    let credentials = credentials.filter(|_| url.origin() == origin);
    let headers = match credentials {
        Some(credentials) => credentials.headers().ok_or_else(|| {
            RepositoryError::Credentials("a value can't be sent as a header".to_owned())
        })?,
        None => Vec::new(),
    };
    let signed = !headers.is_empty();
    let mut client = Client::builder()
        .user_agent(concat!("Chek/", env!("CARGO_PKG_VERSION")))
        .no_proxy();
    if public {
        client = client.dns_resolver(Arc::new(PublicResolver));
    }
    let client = client
        .timeout(TIMEOUT)
        .https_only(true)
        .redirect(Policy::custom(move |attempt| {
            if attempt.previous().len() >= 5 {
                attempt.error("too many redirects")
            } else if public && private_literal(attempt.url()) {
                attempt.error("redirected to an address that isn't public")
            } else if signed && attempt.url().origin() != origin {
                attempt.error("redirected to another site, which isn't sent the credentials")
            } else {
                attempt.follow()
            }
        }))
        .build()
        .map_err(|e| RepositoryError::Fetch(e.to_string()))?;
    let mut request = client.get(url.clone());
    for (name, value) in headers {
        request = request.header(name, value);
    }
    let response = request
        .send()
        .map_err(|e| RepositoryError::Fetch(crate::http::describe(&e)))?;
    let status = response.status();
    let challenge = if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        let header = response
            .headers()
            .get(WWW_AUTHENTICATE)
            .and_then(|h| h.to_str().ok());
        Some(Challenge::parse(header))
    } else if status == StatusCode::NOT_FOUND && url.host_str() == Some("raw.githubusercontent.com")
    {
        // GitHub hides a private repository's files behind 404 from anyone
        // not signed in to it, a wrong token included, and takes a token.
        Some(Challenge::Bearer)
    } else if signed {
        None
    } else if response
        .url()
        .host_str()
        .is_some_and(|host| host.ends_with(".cloudflareaccess.com"))
    {
        // Cloudflare Access sends requests without a service token to its
        // sign-in page; the token is two headers.
        Some(Challenge::Other)
    } else {
        None
    };
    if let Some(challenge) = challenge {
        return Err(RepositoryError::Unauthorized {
            url: url.to_string(),
            status: status.as_u16(),
            challenge,
            signed,
        });
    }
    if !status.is_success() {
        return Err(RepositoryError::Fetch(format!(
            "{url} answered {}",
            response.status()
        )));
    }
    if response.content_length().is_some_and(|length| length > max) {
        return Err(RepositoryError::Fetch(format!("larger than {max} bytes")));
    }
    let mut bytes = Vec::new();
    response
        .take(max + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| RepositoryError::Fetch(e.to_string()))?;
    if bytes.len() as u64 > max {
        return Err(RepositoryError::Fetch(format!("larger than {max} bytes")));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_with_passwords_are_refused() {
        assert!(matches!(
            repository_url("https://reader:secret@example.org/chek"),
            Err(RepositoryError::Credentials(_))
        ));
        assert!(matches!(
            repository_url("reader@example.org/chek"),
            Err(RepositoryError::Credentials(_))
        ));
        assert_eq!(
            repository_url("example.org/chek").unwrap(),
            "https://example.org/chek/index.json"
        );
    }

    /// `localhost` and address literals need no network, so this holds anywhere.
    #[test]
    fn repositories_on_the_servers_network_are_refused() {
        for url in [
            "https://127.0.0.1/index.json",
            "https://[::1]/index.json",
            "https://localhost/index.json",
        ] {
            let Err(RepositoryError::Fetch(error)) = fetch_index(url, None, Reach::Public) else {
                panic!("{url} was fetched");
            };
            assert!(error.contains("public address"), "{url}: {error}");
        }
    }

    /// An admin's server-wide repository may sit on the server's own
    /// network, so the address check doesn't stop it. Nothing listens on
    /// port 9 here, so the fetch fails to connect instead.
    #[test]
    fn server_wide_repositories_may_be_on_the_servers_network() {
        let Err(RepositoryError::Fetch(error)) =
            fetch_index("https://127.0.0.1:9/index.json", None, Reach::Any)
        else {
            panic!("the fetch didn't fail to connect");
        };
        assert!(!error.contains("public address"), "{error}");
    }

    #[test]
    fn challenges_name_their_scheme() {
        assert_eq!(
            Challenge::parse(Some(r#"Bearer realm="chek""#)),
            Challenge::Bearer
        );
        assert_eq!(Challenge::parse(Some("basic realm=x")), Challenge::Basic);
        assert_eq!(Challenge::parse(Some("  Basic")), Challenge::Basic);
        assert_eq!(Challenge::parse(Some("Negotiate")), Challenge::Other);
        assert_eq!(Challenge::parse(None), Challenge::Other);
    }

    #[test]
    fn several_headers_are_all_sent() {
        let credentials: Credentials = serde_json::from_str(
            r#"{"type":"headers","headers":[{"name":"CF-Access-Client-Id","value":"id"},{"name":"CF-Access-Client-Secret","value":"secret"}]}"#,
        )
        .unwrap();
        credentials.check().unwrap();
        let headers = credentials.headers().unwrap();
        assert_eq!(headers.len(), 2);
        assert_eq!(headers[1].0, "cf-access-client-secret");
        assert!(headers.iter().all(|(_, value)| value.is_sensitive()));
    }

    #[test]
    fn bad_header_lists_are_refused() {
        let empty = Credentials::Headers { headers: vec![] };
        assert!(empty.check().is_err());
        let invalid = Credentials::Headers {
            headers: vec![NamedHeader {
                name: "not a header".to_owned(),
                value: "v".to_owned(),
            }],
        };
        assert!(invalid.check().is_err());
        let many = Credentials::Headers {
            headers: (0..=MAX_HEADERS)
                .map(|i| NamedHeader {
                    name: format!("x-{i}"),
                    value: "v".to_owned(),
                })
                .collect(),
        };
        assert!(many.check().is_err());
    }

    fn entry(version: &str, min_server: Option<&str>) -> IndexEntry {
        IndexEntry {
            id: "com.example.mine".to_owned(),
            name: "Mine".to_owned(),
            version: version.to_owned(),
            file: format!("mine-{version}.wasm"),
            sha256: "a".repeat(64),
            sites: Vec::new(),
            languages: Vec::new(),
            capabilities: Vec::new(),
            formats: Vec::new(),
            comments: None,
            min_server: min_server.map(str::to_owned),
            previous: Vec::new(),
        }
    }

    #[test]
    fn versions_compare_by_number() {
        assert!(at_least("0.10.0", "0.9.9"));
        assert!(at_least("0.6.0-dev", "0.6.0"));
        assert!(!at_least("0.5.3", "0.6.0"));
        assert_eq!(parse_version("1.2"), None);
        assert_eq!(parse_version("1.2.3.4"), None);
        assert_eq!(parse_version("1.x.3"), None);
    }

    /// `chek ext index` can't write `minServer` for a contract without a row.
    #[test]
    fn the_linked_contract_names_its_first_release() {
        let (_, release) = crate::CONTRACTS
            .iter()
            .find(|(version, _)| *version == crate::CONTRACT_VERSION)
            .unwrap();
        assert!(parse_version(release).is_some());
    }

    #[test]
    fn servers_pick_the_newest_build_they_run() {
        let mut newest = entry("2.0.0", Some("999.0.0"));
        newest.previous = vec![entry("1.1.0", Some("998.0.0")), entry("1.0.0", None)];
        assert_eq!(newest.build_for_server().unwrap().version, "1.0.0");
        newest.previous[1].min_server = Some("997.0.0".to_owned());
        assert!(newest.build_for_server().is_none());
        assert_eq!(newest.oldest_min_server(), Some("997.0.0"));
        assert_eq!(
            entry("1.0.0", Some("0.0.1"))
                .build_for_server()
                .unwrap()
                .version,
            "1.0.0"
        );
    }

    #[test]
    fn previous_builds_are_checked() {
        let mut newest = entry("2.0.0", Some("999.0.0"));
        newest.previous = vec![entry("1.0.0", Some("0.5"))];
        let index = |e: &IndexEntry| {
            format!(
                r#"{{"extensions":[{}]}}"#,
                serde_json::to_string(e).unwrap()
            )
        };
        assert!(parse_index(index(&newest).as_bytes()).is_err());
        newest.previous[0].min_server = None;
        newest.previous[0].id = "com.example.other".to_owned();
        assert!(parse_index(index(&newest).as_bytes()).is_err());
        newest.previous[0].id = newest.id.clone();
        let read = parse_index(index(&newest).as_bytes()).unwrap();
        assert_eq!(read.extensions[0].previous[0].version, "1.0.0");
        assert_eq!(read.extensions[0].min_server.as_deref(), Some("999.0.0"));
    }

    #[test]
    fn newer_formats_are_refused() {
        let index = |spec: &str| format!(r#"{{{spec}"extensions":[]}}"#);
        assert!(parse_index(index("").as_bytes()).is_ok());
        assert!(parse_index(index(r#""spec":1,"#).as_bytes()).is_ok());
        assert!(parse_index(index(r#""spec":0,"#).as_bytes()).is_err());
        assert!(matches!(
            parse_index(index(r#""spec":2,"#).as_bytes()),
            Err(RepositoryError::Invalid(_))
        ));
    }
}
