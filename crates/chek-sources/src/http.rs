//! Requests made for an extension, limited to the sites its manifest declares.

use std::io::Read;
use std::sync::Arc;
use std::time::Duration;

use reqwest::blocking::Client;
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, USER_AGENT};
use reqwest::redirect::Policy;
use reqwest::{Method, Url};

use crate::bindings::chek::source::http::Method as RequestMethod;
use crate::bindings::chek::source::http::{HttpError, Request, Response};
use crate::browser::{Browser, is_challenge};
use crate::cookies::Jar;
use crate::resolve::PublicResolver;
use crate::sites::Sites;

pub(crate) const TIMEOUT: Duration = Duration::from_secs(30);
const MAX_REDIRECTS: usize = 10;

/// The network one extension may use.
pub(crate) struct Net {
    pub(crate) outbound_proxy: Option<crate::OutboundProxy>,
    client: Client,
    browser_client: Client,
    sites: Arc<Sites>,
    /// Set when the extension may use the browser solver.
    browser: Option<Arc<Browser>>,
    allow_solver: bool,
}

/// A failed request, before it's mapped to what the extension or the
/// server's caller sees.
pub(crate) enum FetchError {
    NotAllowed(String),
    TooLarge,
    Timeout,
    Failed(String),
}

impl FetchError {
    /// What went wrong, for a body limited to `max_body` bytes.
    pub(crate) fn describe(self, max_body: u64) -> String {
        match self {
            FetchError::NotAllowed(reason) | FetchError::Failed(reason) => reason,
            FetchError::TooLarge => format!("larger than {max_body} bytes"),
            FetchError::Timeout => "timed out".to_owned(),
        }
    }
}

impl Net {
    /// Sends and fills `jar` on every request, and passes challenges through
    /// `browser` when there is one.
    pub(crate) fn new(
        outbound_proxy: Option<crate::OutboundProxy>,
        sites: Sites,
        jar: Arc<Jar>,
        browser: Option<Arc<Browser>>,
        allow_solver: bool,
    ) -> Result<Self, String> {
        let sites = Arc::new(sites);
        let redirect_sites = Arc::clone(&sites);
        // Through a proxy, the only name resolved here is the proxy's own,
        // which the admin chose and may be on a private network; the proxy
        // resolves the extension's sites. Directly, every site name goes
        // through the public-address check.
        let proxied = || -> Result<reqwest::blocking::ClientBuilder, String> {
            let client = Client::builder().no_proxy();
            Ok(match &outbound_proxy {
                Some(proxy) => client.proxy(proxy.reqwest()?),
                None => client.dns_resolver(Arc::new(PublicResolver)),
            })
        };
        let client = proxied()?
            .user_agent(concat!("Chek/", env!("CARGO_PKG_VERSION")))
            .cookie_provider(Arc::clone(&jar))
            .timeout(TIMEOUT)
            .https_only(true)
            .redirect(Policy::custom(move |attempt| {
                if attempt.previous().len() >= MAX_REDIRECTS {
                    attempt.error("too many redirects")
                } else if attempt
                    .url()
                    .host_str()
                    .is_some_and(|host| redirect_sites.allows(host))
                {
                    attempt.follow()
                } else {
                    attempt.error("redirected to a site the extension doesn't declare")
                }
            }))
            .build()
            .map_err(|error| error.to_string())?;
        // Chromium asked for these bytes itself, so they pass through as the
        // site encoded them.
        let browser_client = proxied()?
            .no_brotli()
            .no_deflate()
            .no_gzip()
            .no_zstd()
            .timeout(TIMEOUT)
            .https_only(true)
            .redirect(Policy::none())
            .build()
            .map_err(|error| error.to_string())?;
        Ok(Net {
            outbound_proxy,
            client,
            browser_client,
            sites,
            browser,
            allow_solver,
        })
    }

    pub(crate) fn sites(&self) -> &Sites {
        &self.sites
    }

    /// One browser request. Redirects return to Chromium and pass this
    /// check again; never invoke the challenge solver recursively here.
    pub(crate) fn send_browser(
        &self,
        method: &str,
        url: &str,
        headers: &[(String, String)],
        body: Vec<u8>,
        timeout: Duration,
    ) -> Result<(u16, HeaderMap, Vec<u8>), String> {
        let url = self.allowed_url(url)?;
        let method = match method {
            "GET" => Method::GET,
            "POST" => Method::POST,
            "HEAD" => Method::HEAD,
            "OPTIONS" => Method::OPTIONS,
            _ => return Err("browser request method isn't allowed".to_owned()),
        };
        let mut request = self
            .browser_client
            .request(method, url)
            .timeout(timeout.min(TIMEOUT));
        for (name, value) in headers {
            if matches!(
                name.to_ascii_lowercase().as_str(),
                "host"
                    | "connection"
                    | "content-length"
                    | "proxy-authorization"
                    | "proxy-connection"
                    | "transfer-encoding"
            ) {
                continue;
            }
            request = request.header(name, value);
        }
        let response = request.body(body).send().map_err(|e| describe(&e))?;
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let mut bytes = Vec::new();
        response
            .take(crate::MAX_RESPONSE + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if bytes.len() as u64 > crate::MAX_RESPONSE {
            return Err("browser response is too large".to_owned());
        }
        Ok((status, headers, bytes))
    }

    pub(crate) fn browser(&self) -> Option<&Browser> {
        self.browser.as_deref()
    }

    pub(crate) fn solver(&self) -> Option<&Browser> {
        self.browser().filter(|_| self.allow_solver)
    }

    /// Parses `url` and checks that it's HTTPS on a declared site.
    pub(crate) fn allowed_url(&self, url: &str) -> Result<Url, String> {
        let url = Url::parse(url).map_err(|error| format!("`{url}`: {error}"))?;
        if url.scheme() != "https" {
            return Err(format!("`{url}` isn't HTTPS"));
        }
        let host = url.host_str().unwrap_or_default();
        if !self.sites.allows(host) {
            return Err(format!(
                "`{url}` isn't on a site the extension declares; its manifest's `sites` would need `{host}`"
            ));
        }
        Ok(url)
    }

    /// Sends a request and reads at most `max_body` bytes of the response
    /// within `timeout`.
    pub(crate) fn send(
        &self,
        method: Method,
        url: &str,
        headers: &[(String, String)],
        body: Option<Vec<u8>>,
        max_body: u64,
        timeout: Duration,
    ) -> Result<(u16, HeaderMap, Vec<u8>), FetchError> {
        let url = self.allowed_url(url).map_err(FetchError::NotAllowed)?;
        let mut header_map = HeaderMap::new();
        for (name, value) in headers {
            let name = HeaderName::try_from(name.as_str())
                .map_err(|_| FetchError::Failed(format!("invalid header name `{name}`")))?;
            let value = HeaderValue::try_from(value.as_str())
                .map_err(|_| FetchError::Failed(format!("invalid value for header `{name}`")))?;
            header_map.append(name, value);
        }
        let Some(browser) = self.solver() else {
            return self.send_once(method, url, header_map, body, max_body, timeout);
        };
        let seen = browser.solves();
        let first = self.send_once(
            method.clone(),
            url.clone(),
            header_map.clone(),
            body.clone(),
            max_body,
            timeout,
        )?;
        if !is_challenge(first.0, &first.1, &first.2) {
            return Ok(first);
        }
        // A failed solve answers with the challenge page, as the site did.
        if browser.clear(&url, seen).is_err() {
            return Ok(first);
        }
        self.send_once(method, url, header_map, body, max_body, timeout)
    }

    fn send_once(
        &self,
        method: Method,
        url: Url,
        mut headers: HeaderMap,
        body: Option<Vec<u8>>,
        max_body: u64,
        timeout: Duration,
    ) -> Result<(u16, HeaderMap, Vec<u8>), FetchError> {
        if let Some(agent) = self.browser.as_ref().and_then(|b| b.user_agent())
            && let Ok(agent) = HeaderValue::try_from(agent)
        {
            headers.insert(USER_AGENT, agent);
        }
        let mut request = self
            .client
            .request(method, url)
            .headers(headers)
            .timeout(timeout);
        if let Some(body) = body {
            request = request.body(body);
        }
        let response = request.send().map_err(map_error)?;
        if response
            .content_length()
            .is_some_and(|length| length > max_body)
        {
            return Err(FetchError::TooLarge);
        }
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let mut bytes = Vec::new();
        response
            .take(max_body + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| FetchError::Failed(error.to_string()))?;
        if bytes.len() as u64 > max_body {
            return Err(FetchError::TooLarge);
        }
        Ok((status, headers, bytes))
    }

    pub(crate) fn fetch(&self, request: Request, max_body: u64) -> Result<Response, HttpError> {
        let method = match request.method {
            RequestMethod::Get => Method::GET,
            RequestMethod::Post => Method::POST,
        };
        let (status, headers, body) = self
            .send(
                method,
                &request.url,
                &request.headers,
                request.body,
                max_body,
                TIMEOUT,
            )
            .map_err(|error| match error {
                FetchError::NotAllowed(reason) => HttpError::NotAllowed(reason),
                FetchError::TooLarge => HttpError::TooLarge,
                FetchError::Timeout => HttpError::Timeout,
                FetchError::Failed(reason) => HttpError::Failed(reason),
            })?;
        let headers = headers
            .iter()
            .filter_map(|(name, value)| Some((name.to_string(), value.to_str().ok()?.to_owned())))
            .collect();
        Ok(Response {
            status,
            headers,
            body,
            cached: false,
        })
    }
}

pub(crate) fn content_type(headers: &HeaderMap) -> Option<String> {
    headers.get(CONTENT_TYPE)?.to_str().ok().map(str::to_owned)
}

fn map_error(error: reqwest::Error) -> FetchError {
    if error.is_timeout() {
        FetchError::Timeout
    } else if error.is_redirect() {
        FetchError::NotAllowed(describe(&error))
    } else {
        FetchError::Failed(describe(&error))
    }
}

/// An error and its causes, since reqwest's own message leaves out why a
/// request failed.
pub(crate) fn describe(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}
