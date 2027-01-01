use std::env;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use axum::http::HeaderName;
use reqwest::Url;
use tracing::warn;

use crate::limit::IpRange;
use crate::oidc::ProviderConfig;

/// Server settings, read from `CHEK_*` environment variables.
pub struct Config {
    /// `CHEK_BIND`, default `127.0.0.1:8080`. Loopback by default because the
    /// first milestone has no sign-in yet.
    pub bind: SocketAddr,
    /// `CHEK_DATA_DIR`, default `./data`. Holds the SQLite database.
    pub data_dir: PathBuf,
    /// `CHEK_SCAN_WORKERS`, default one fewer than the cores.
    pub scan_workers: usize,
    /// `CHEK_TRUSTED_PROXIES`, comma-separated addresses or CIDR ranges of
    /// reverse proxies whose `X-Forwarded-For` header names the real client.
    /// Default none.
    pub trusted_proxies: Vec<IpRange>,
    /// `CHEK_CLIENT_IP_HEADER`, a header such as `CF-Connecting-IP` that a
    /// CDN in front of the trusted proxies sets to the client's address.
    /// Believed only from trusted proxies, before `X-Forwarded-For`. Default
    /// none.
    pub client_ip_header: Option<HeaderName>,
    /// `CHEK_SETUP_TOKEN`, the token that creates the first admin, for
    /// deployments that set up the server without reading its log. Default
    /// a random token, logged at startup.
    pub setup_token: Option<String>,
    /// `CHEK_MAX_UPLOAD_BYTES`, the largest file an upload may send. Default
    /// 2 GiB.
    pub max_upload_bytes: u64,
    /// `CHEK_SOURCE_SYNC_MINUTES`, how often source libraries such as Komga
    /// are synced. Default 60; 0 syncs them only at startup and on request.
    pub source_sync_minutes: u64,
    /// `CHEK_FOLDER_SCAN_MINUTES`, how often folder libraries are scanned
    /// for files added, changed or removed. Default 60; 0 scans them only
    /// at startup and on request.
    pub folder_scan_minutes: u64,
    /// `CHEK_EXTENSION_IMAGE_CACHE_MB`, how much of the covers and pages
    /// fetched through extensions to keep on disk. Default 2048; 0 keeps
    /// none.
    pub extension_image_cache_mb: u64,
    /// `CHEK_BROWSER_SOLVER_URL`, a FlareSolverr-compatible endpoint such as
    /// `http://flaresolverr:8191/v1`, which extensions with the `browser`
    /// capability use to get past challenges. Default none.
    pub browser_solver: Option<String>,
    /// `CHEK_OUTBOUND_PROXY_*`, for browser, HTTP and image extension traffic.
    pub outbound_proxy: Option<chek_sources::OutboundProxy>,
    /// `CHEK_BROWSER_EXECUTABLE`, absolute path to a Chromium executable.
    pub browser_executable: Option<PathBuf>,
    /// `CHEK_BROWSER_ARGS`, a JSON array of Chromium launch arguments.
    /// Defaults to `["--headless=new"]`; an empty array runs headed.
    pub browser_args: Vec<String>,
    /// Keep Chromium's native HTTP transport, bounded by the site proxy.
    pub browser_native: bool,
    /// `CHEK_PUBLIC_URL`, the address people reach the server at, such as
    /// `https://chek.example.com`. Needed for sign-in providers, which send
    /// people back to it.
    pub public_url: Option<Url>,
    /// `CHEK_OIDC_PROVIDERS`, comma-separated provider ids, each set up with
    /// `CHEK_OIDC_<ID>_*` variables. Default none.
    pub oidc_providers: Vec<ProviderConfig>,
    /// `CHEK_OIDC_REDIRECTS`, comma-separated prefixes of the addresses apps
    /// may be sent back to after signing in with a provider, besides the
    /// public URL. Default `chek://`.
    pub oidc_redirects: Vec<String>,
    /// `CHEK_DEMO_USERS`, comma-separated names of shared demo accounts,
    /// whose password is public. Their account, extensions and annotations
    /// can't be changed, and their reading places aren't kept, so one
    /// visitor can't lock the others out or see where they are. Default
    /// none.
    pub demo_users: Vec<String>,
    /// `CHEK_WEB_ORIGINS`, comma-separated origins of the Chek web app,
    /// which may call the API from a browser. Default
    /// `https://app.chek.page`.
    pub web_origins: Vec<String>,
    /// `CHEK_WEB_DIR`, the web app's build, served at the root with the
    /// admin panel at `/admin`. `CHEK_ADMIN_DIR` is its old name. Default
    /// none; the image sets it.
    pub web_dir: Option<PathBuf>,
}

/// Long enough that a chosen token can't be guessed like a password.
const MIN_SETUP_TOKEN_LEN: usize = 32;

#[derive(Debug, thiserror::Error)]
#[error("{name} is invalid: {reason}")]
pub struct ConfigError {
    name: &'static str,
    reason: String,
}

impl Config {
    pub fn from_env() -> Result<Self, ConfigError> {
        Ok(Self {
            bind: bind()?,
            data_dir: data_dir()?,
            scan_workers: match setting("CHEK_SCAN_WORKERS") {
                Some(_) => parse::<usize>("CHEK_SCAN_WORKERS", "")?.max(1),
                None => chek_library::default_scan_workers(),
            },
            trusted_proxies: list("CHEK_TRUSTED_PROXIES", "")
                .iter()
                .map(|s| {
                    s.parse::<IpRange>().map_err(|e| ConfigError {
                        name: "CHEK_TRUSTED_PROXIES",
                        reason: format!("{s:?}: {e}"),
                    })
                })
                .collect::<Result<_, _>>()?,
            client_ip_header: match setting("CHEK_CLIENT_IP_HEADER") {
                Some(_) => Some(parse::<HeaderName>("CHEK_CLIENT_IP_HEADER", "")?),
                None => None,
            },
            setup_token: match setting("CHEK_SETUP_TOKEN") {
                Some(token) if token.len() < MIN_SETUP_TOKEN_LEN => {
                    return Err(ConfigError {
                        name: "CHEK_SETUP_TOKEN",
                        reason: format!("use at least {MIN_SETUP_TOKEN_LEN} characters"),
                    });
                }
                token => token,
            },
            max_upload_bytes: parse("CHEK_MAX_UPLOAD_BYTES", "2147483648")?,
            source_sync_minutes: parse("CHEK_SOURCE_SYNC_MINUTES", "60")?,
            folder_scan_minutes: parse("CHEK_FOLDER_SCAN_MINUTES", "60")?,
            extension_image_cache_mb: parse("CHEK_EXTENSION_IMAGE_CACHE_MB", "2048")?,
            outbound_proxy: outbound_proxy()?,
            browser_solver: match setting("CHEK_BROWSER_SOLVER_URL") {
                Some(url) => {
                    let parsed = parse::<Url>("CHEK_BROWSER_SOLVER_URL", "")?;
                    if !matches!(parsed.scheme(), "http" | "https") {
                        return Err(ConfigError {
                            name: "CHEK_BROWSER_SOLVER_URL",
                            reason: "use an http or https address".to_owned(),
                        });
                    }
                    Some(url)
                }
                None => None,
            },
            public_url: match setting("CHEK_PUBLIC_URL") {
                Some(_) => {
                    let url = parse::<Url>("CHEK_PUBLIC_URL", "")?;
                    if !matches!(url.scheme(), "http" | "https") {
                        return Err(ConfigError {
                            name: "CHEK_PUBLIC_URL",
                            reason: "use an http or https address".to_owned(),
                        });
                    }
                    Some(url)
                }
                None => None,
            },
            browser_executable: env::var_os("CHEK_BROWSER_EXECUTABLE")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            browser_native: parse("CHEK_BROWSER_NATIVE", "false")?,
            browser_args: serde_json::from_str(
                &setting("CHEK_BROWSER_ARGS").unwrap_or_else(|| r#"["--headless=new"]"#.into()),
            )
            .map_err(|error| ConfigError {
                name: "CHEK_BROWSER_ARGS",
                reason: error.to_string(),
            })?,
            oidc_providers: list("CHEK_OIDC_PROVIDERS", "")
                .iter()
                .map(|id| provider(id))
                .collect::<Result<_, _>>()?,
            oidc_redirects: list("CHEK_OIDC_REDIRECTS", "chek://"),
            demo_users: list("CHEK_DEMO_USERS", ""),
            web_origins: list("CHEK_WEB_ORIGINS", "https://app.chek.page"),
            web_dir: env::var_os("CHEK_WEB_DIR")
                .or_else(|| env::var_os("CHEK_ADMIN_DIR"))
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
        })
        .and_then(|config| {
            if !config.oidc_providers.is_empty() && config.public_url.is_none() {
                return Err(ConfigError {
                    name: "CHEK_PUBLIC_URL",
                    reason: "sign-in providers need it, to send people back to the server"
                        .to_owned(),
                });
            }
            Ok(config)
        })
    }
}

/// Every setting [`Config::from_env`] reads, apart from `CHEK_OIDC_<ID>_*`,
/// and those the image's entrypoint and Compose files read.
const SETTINGS: &[&str] = &[
    "CHEK_ADMIN_DIR",
    "CHEK_BIND",
    "CHEK_BROWSER_ARGS",
    "CHEK_BROWSER_DIR",
    "CHEK_BROWSER_EXECUTABLE",
    "CHEK_BROWSER_NATIVE",
    "CHEK_BROWSER_SOLVER_URL",
    "CHEK_CLIENT_IP_HEADER",
    "CHEK_DATA_DIR",
    "CHEK_DEMO_USERS",
    "CHEK_EXTENSION_IMAGE_CACHE_MB",
    "CHEK_FOLDER_SCAN_MINUTES",
    "CHEK_IMAGE",
    "CHEK_MAX_UPLOAD_BYTES",
    "CHEK_OIDC_PROVIDERS",
    "CHEK_OIDC_REDIRECTS",
    "CHEK_OUTBOUND_PROXY_PASSWORD",
    "CHEK_OUTBOUND_PROXY_URL",
    "CHEK_OUTBOUND_PROXY_USERNAME",
    "CHEK_PUBLIC_URL",
    "CHEK_SCAN_WORKERS",
    "CHEK_SETUP_TOKEN",
    "CHEK_SOURCE_SYNC_MINUTES",
    "CHEK_TRUSTED_PROXIES",
    "CHEK_WEB_DIR",
    "CHEK_WEB_ORIGINS",
];

/// Warns about `CHEK_*` variables nothing reads, which are usually a typo
/// that would otherwise leave the default in place without a word.
pub fn warn_about_unknown_settings(providers: &[ProviderConfig]) {
    for (name, _) in env::vars_os() {
        let Some(name) = name.to_str() else { continue };
        // Kubernetes adds the last two for a service named chek.
        if !name.starts_with("CHEK_")
            || SETTINGS.contains(&name)
            || name.starts_with("CHEK_SERVICE_")
            || name.starts_with("CHEK_PORT")
        {
            continue;
        }
        if name.starts_with("CHEK_OIDC_") {
            if !providers
                .iter()
                .any(|p| name.starts_with(&oidc_prefix(&p.id)))
            {
                warn!("{name} is ignored: CHEK_OIDC_PROVIDERS doesn't list its provider");
            }
            continue;
        }
        warn!("{name} is ignored: the server has no setting by that name");
    }
}

/// `CHEK_BIND`, where the server listens.
pub fn bind() -> Result<SocketAddr, ConfigError> {
    parse("CHEK_BIND", "127.0.0.1:8080").map_err(|e: ConfigError| ConfigError {
        reason: format!(
            "{}; give an IP address and a port, such as 0.0.0.0:8080",
            e.reason
        ),
        ..e
    })
}

/// `CHEK_DATA_DIR` as an absolute path. `./data`, the default, and any
/// other relative folder are taken from the folder the server runs in:
/// the extension host's compile cache refuses a relative path, which
/// stopped a server run from source before it listened.
pub fn data_dir() -> Result<PathBuf, ConfigError> {
    let configured = env::var_os("CHEK_DATA_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let running_in = env::current_dir().map_err(|e| ConfigError {
        name: "CHEK_DATA_DIR",
        reason: format!("the folder the server runs in can't be read: {e}"),
    })?;
    Ok(absolute_data_dir(configured, &running_in))
}

fn absolute_data_dir(configured: Option<PathBuf>, running_in: &Path) -> PathBuf {
    running_in.join(configured.unwrap_or_else(|| PathBuf::from("data")))
}

fn outbound_proxy() -> Result<Option<chek_sources::OutboundProxy>, ConfigError> {
    let value = |name| env::var(name).ok().filter(|value| !value.is_empty());
    let url = value("CHEK_OUTBOUND_PROXY_URL");
    let username = value("CHEK_OUTBOUND_PROXY_USERNAME");
    let password = value("CHEK_OUTBOUND_PROXY_PASSWORD");
    let invalid = |reason: String| ConfigError {
        name: "CHEK_OUTBOUND_PROXY_URL",
        reason,
    };
    match url {
        Some(url) => chek_sources::OutboundProxy::new(&url, username, password)
            .map(Some)
            .map_err(invalid),
        None if username.is_some() || password.is_some() => {
            Err(invalid("proxy credentials require a proxy URL".into()))
        }
        None => Ok(None),
    }
}

/// Reads one sign-in provider from `CHEK_OIDC_<ID>_*`.
fn provider(id: &str) -> Result<ProviderConfig, ConfigError> {
    if id.is_empty()
        || id.len() > 32
        || !id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(ConfigError {
            name: "CHEK_OIDC_PROVIDERS",
            reason: format!(
                "{id:?} must be 1 to 32 lowercase letters, digits and hyphens, such as authentik"
            ),
        });
    }
    let prefix = oidc_prefix(id);
    let var = |suffix: &str| {
        env::var(format!("{prefix}{suffix}"))
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    let required = |suffix: &'static str| {
        var(suffix).ok_or_else(|| ConfigError {
            name: "CHEK_OIDC_PROVIDERS",
            reason: format!("provider {id:?} needs {prefix}{suffix}"),
        })
    };
    let issuer = required("ISSUER")?;
    let invalid_issuer = |reason: &str| ConfigError {
        name: "CHEK_OIDC_PROVIDERS",
        reason: format!("{prefix}ISSUER {issuer:?} {reason}"),
    };
    let url = Url::parse(&issuer).map_err(|e| invalid_issuer(&e.to_string()))?;
    // Sign-in trusts what the issuer says about who someone is, so it must
    // be reached over TLS, except on this machine for testing.
    let loopback = match url.host_str() {
        Some("localhost") => true,
        Some(host) => host
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback()),
        None => false,
    };
    if url.scheme() != "https" && !(url.scheme() == "http" && loopback) {
        return Err(invalid_issuer("must be an https address"));
    }
    let create_users = match var("CREATE_USERS").as_deref() {
        None | Some("false") => false,
        Some("true") => true,
        Some(other) => {
            return Err(ConfigError {
                name: "CHEK_OIDC_PROVIDERS",
                reason: format!("{prefix}CREATE_USERS is {other:?}; use true or false"),
            });
        }
    };
    Ok(ProviderConfig {
        id: id.to_owned(),
        name: var("NAME").unwrap_or_else(|| id.to_owned()),
        issuer,
        client_id: required("CLIENT_ID")?,
        client_secret: var("CLIENT_SECRET"),
        scopes: var("SCOPES").unwrap_or_else(|| "openid profile email".to_owned()),
        create_users,
        admin_groups: list(&format!("{prefix}ADMIN_GROUPS"), ""),
        groups_claim: var("GROUPS_CLAIM").unwrap_or_else(|| "groups".to_owned()),
    })
}

/// What the variables of the provider `id` start with.
fn oidc_prefix(id: &str) -> String {
    format!("CHEK_OIDC_{}_", id.to_ascii_uppercase().replace('-', "_"))
}

/// A variable's value. A blank one counts as unset, since Compose files pass
/// `${CHEK_BIND:-}` on as an empty string.
fn setting(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// A comma-separated variable, without blanks.
fn list(name: &str, default: &str) -> Vec<String> {
    env::var(name)
        .unwrap_or_else(|_| default.to_owned())
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn parse<T>(name: &'static str, default: &str) -> Result<T, ConfigError>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    let value = setting(name).unwrap_or_else(|| default.to_owned());
    value.parse().map_err(|e: T::Err| ConfigError {
        name,
        reason: format!("{value:?}: {e}"),
    })
}

#[cfg(test)]
mod data_dir_tests {
    use super::*;

    #[test]
    fn the_default_and_relative_folders_are_made_absolute() {
        let running_in = Path::new("/srv/chek");
        assert_eq!(
            absolute_data_dir(None, running_in),
            Path::new("/srv/chek/data")
        );
        assert_eq!(
            absolute_data_dir(Some(PathBuf::from("./state")), running_in),
            Path::new("/srv/chek/./state")
        );
        assert!(absolute_data_dir(None, running_in).is_absolute());
    }

    #[test]
    fn an_absolute_folder_is_kept() {
        assert_eq!(
            absolute_data_dir(Some(PathBuf::from("/data")), Path::new("/srv/chek")),
            Path::new("/data")
        );
    }
}
