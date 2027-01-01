//! OAuth 2.1 for MCP clients, so Claude, Codex and other assistants sign in
//! with nothing but the server's address, as the MCP authorization spec
//! describes.
//!
//! The server is its own authorization server. A client learns where to sign
//! in from the protected resource metadata (RFC 9728) named in `/mcp`'s 401,
//! then from the authorization server metadata (RFC 8414). It identifies
//! itself with a Client ID Metadata Document (an https URL), or registers
//! (RFC 7591). The person signs in on a page here, with a password or a
//! sign-in provider, and the client trades the code with its PKCE verifier
//! for an ordinary Chek session token. Sessions last 90 days from last use,
//! like the apps', so no refresh token is needed, and the person can see and
//! end them among their devices.
//!
//! Registration is stateless: a registered client's id holds its name and
//! redirect addresses, so clients stay registered across restarts. That
//! trusts no more than open registration does, since anyone may register.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::extract::{Form, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::api::AppState;
use crate::auth;
use crate::limit::ClientIp;
use crate::oidc::Expiring;

const REQUEST_TTL: Duration = Duration::from_secs(10 * 60);
const CODE_TTL: Duration = Duration::from_secs(60);
const METADATA_TTL: Duration = Duration::from_secs(60 * 60);
/// Matches the lifetime of a session since its last use.
const TOKEN_SECONDS: u64 = 90 * 24 * 60 * 60;
const MAX_REDIRECT_URIS: usize = 10;
const MAX_METADATA_BYTES: usize = 5 * 1024;
const PAGE_POLICY: &str = "default-src 'none'; style-src 'unsafe-inline'; img-src 'self'; frame-ancestors 'none'; base-uri 'none'";

#[derive(Default)]
pub struct OAuth {
    requests: Expiring<AuthRequest>,
    codes: Expiring<Grant>,
    /// Client ID Metadata Documents fetched lately, by URL.
    documents: Mutex<HashMap<String, (Instant, Client)>>,
    /// Fetches those documents. Anyone can name one before signing in, so
    /// it reaches only public addresses.
    metadata_http: OnceLock<reqwest::Client>,
}

/// A client asking to act for someone.
#[derive(Clone)]
struct Client {
    id: String,
    name: String,
    redirect_uris: Vec<String>,
}

/// A sign-in in progress on the page.
struct AuthRequest {
    client: Client,
    redirect_uri: Url,
    state: Option<String>,
    code_challenge: String,
    /// The verifier this server made up for a sign-in provider, when the
    /// person picked one.
    provider_verifier: Option<String>,
    /// A hash of the cookie given to the browser that was shown the sign-in
    /// page. Coming back from a provider proves who someone is but not that
    /// they chose to let this client in, so only that browser may finish.
    browser: String,
}

/// A finished sign-in waiting for the client to trade its code.
struct Grant {
    client_id: String,
    client_name: String,
    redirect_uri: Url,
    code_challenge: String,
    who: Who,
}

enum Who {
    /// Signed in with a password; the session starts when the code is traded.
    User(i64),
    /// Signed in through a provider, which already started a session.
    Session(String),
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/.well-known/oauth-protected-resource",
            get(resource_metadata),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(resource_metadata),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(server_metadata),
        )
        .route("/oauth/register", post(register))
        .route(
            "/oauth/authorize",
            get(authorize_page).post(authorize_submit),
        )
        .route("/oauth/provider/{id}", get(provider_start))
        .route("/oauth/provider-return", get(provider_return))
        .route("/oauth/token", post(token))
}

/// The address people reach the server at: `CHEK_PUBLIC_URL` when set, or
/// else what the request was sent to, as a reverse proxy passes it on.
pub fn base_url(state: &AppState, headers: &HeaderMap) -> String {
    if let Some(url) = &state.public_url {
        return url.as_str().trim_end_matches('/').to_owned();
    }
    let header_value = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    let scheme = header_value("x-forwarded-proto")
        .filter(|s| s == "https" || s == "http")
        .unwrap_or_else(|| "http".to_owned());
    let host = header_value("x-forwarded-host")
        .or_else(|| header_value("host"))
        .unwrap_or_else(|| "localhost".to_owned());
    format!("{scheme}://{host}")
}

async fn resource_metadata(State(state): State<AppState>, headers: HeaderMap) -> Json<Value> {
    let base = base_url(&state, &headers);
    Json(json!({
        "resource": format!("{base}/mcp"),
        "authorization_servers": [base],
        "bearer_methods_supported": ["header"],
        "resource_name": "Chek",
    }))
}

async fn server_metadata(State(state): State<AppState>, headers: HeaderMap) -> Json<Value> {
    let base = base_url(&state, &headers);
    Json(json!({
        "issuer": base,
        "authorization_endpoint": format!("{base}/oauth/authorize"),
        "token_endpoint": format!("{base}/oauth/token"),
        "registration_endpoint": format!("{base}/oauth/register"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "client_id_metadata_document_supported": true,
        "authorization_response_iss_parameter_supported": true,
    }))
}

/// An OAuth error answer (RFC 6749 section 5.2).
fn oauth_error(status: StatusCode, error: &str, description: &str) -> Response {
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({ "error": error, "error_description": description })),
    )
        .into_response()
}

/// Where a client may send people back to: https, a loopback address for a
/// program on the person's own computer (RFC 8252), or an app's own scheme.
fn redirect_uri_allowed(uri: &str) -> bool {
    let Ok(url) = Url::parse(uri) else {
        return false;
    };
    if url.fragment().is_some() {
        return false;
    }
    match url.scheme() {
        "https" => true,
        "http" => is_loopback(&url),
        "javascript" | "data" | "file" | "blob" | "about" | "ftp" | "ws" | "wss" => false,
        // A private-use scheme, such as com.example.app:/callback.
        _ => true,
    }
}

fn is_loopback(url: &Url) -> bool {
    match url.host_str() {
        Some("localhost") => true,
        Some(host) => host
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback()),
        None => false,
    }
}

/// Whether `requested` is one of the client's addresses. A loopback address
/// matches on any port, since a program picks a free one each time (RFC 8252
/// section 7.3).
fn redirect_matches(registered: &[String], requested: &Url) -> bool {
    registered.iter().any(|uri| {
        let Ok(registered) = Url::parse(uri) else {
            return false;
        };
        if registered == *requested {
            return true;
        }
        is_loopback(&registered)
            && is_loopback(requested)
            && registered.scheme() == requested.scheme()
            && registered.host_str() == requested.host_str()
            && registered.path() == requested.path()
            && registered.query() == requested.query()
    })
}

#[derive(Deserialize)]
struct Registration {
    redirect_uris: Vec<String>,
    client_name: Option<String>,
    #[serde(default)]
    token_endpoint_auth_method: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct RegisteredClient {
    #[serde(rename = "n")]
    name: String,
    #[serde(rename = "r")]
    redirect_uris: Vec<String>,
}

const REGISTERED_PREFIX: &str = "chek-client.";

async fn register(Json(body): Json<Value>) -> Response {
    let Ok(registration) = serde_json::from_value::<Registration>(body) else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_client_metadata",
            "send redirect_uris and, optionally, client_name",
        );
    };
    if registration.redirect_uris.is_empty()
        || registration.redirect_uris.len() > MAX_REDIRECT_URIS
        || !registration
            .redirect_uris
            .iter()
            .all(|u| u.len() <= 512 && redirect_uri_allowed(u))
    {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_redirect_uri",
            "redirect_uris must be https, loopback http or an app's own scheme, and at most 10",
        );
    }
    if registration
        .token_endpoint_auth_method
        .as_deref()
        .is_some_and(|m| m != "none")
    {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_client_metadata",
            "only public clients are supported; use token_endpoint_auth_method none",
        );
    }
    let name: String = registration
        .client_name
        .unwrap_or_else(|| "An MCP client".to_owned())
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect();
    let client = RegisteredClient {
        name: name.clone(),
        redirect_uris: registration.redirect_uris.clone(),
    };
    let encoded = serde_json::to_vec(&client).unwrap_or_default();
    let client_id = format!("{REGISTERED_PREFIX}{}", URL_SAFE_NO_PAD.encode(encoded));
    (
        StatusCode::CREATED,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "client_id": client_id,
            "client_name": name,
            "redirect_uris": registration.redirect_uris,
            "token_endpoint_auth_method": "none",
            "grant_types": ["authorization_code"],
            "response_types": ["code"],
        })),
    )
        .into_response()
}

/// Finds who a client id names: a registered client's own id, or the URL of
/// its Client ID Metadata Document.
async fn find_client(state: &AppState, client_id: &str) -> Result<Client, String> {
    if let Some(encoded) = client_id.strip_prefix(REGISTERED_PREFIX) {
        let client: RegisteredClient = URL_SAFE_NO_PAD
            .decode(encoded)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .ok_or("this client id isn't one this server issued; register again")?;
        return Ok(Client {
            id: client_id.to_owned(),
            name: client.name,
            redirect_uris: client.redirect_uris,
        });
    }
    let url = Url::parse(client_id).map_err(|_| "the client id isn't known here".to_owned())?;
    if url.scheme() != "https" || url.path() == "/" || url.fragment().is_some() {
        return Err("a client id URL must be https with a path".to_owned());
    }
    // The resolver checks names; an address in the URL is never resolved.
    let literal = url
        .host_str()
        .map(|host| host.trim_start_matches('[').trim_end_matches(']'))
        .and_then(|host| host.parse::<IpAddr>().ok());
    if literal.is_some_and(|ip| !chek_sources::resolve::public(ip)) {
        return Err("a client id URL must name a public address".to_owned());
    }
    {
        let documents = state
            .oauth
            .documents
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some((fetched, client)) = documents.get(client_id)
            && fetched.elapsed() < METADATA_TTL
        {
            return Ok(client.clone());
        }
    }
    let client = fetch_client_document(state, client_id).await?;
    let mut documents = state
        .oauth
        .documents
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if documents.len() > 1_000 {
        documents.retain(|_, (fetched, _)| fetched.elapsed() < METADATA_TTL);
        // Anyone can name documents without signing in, so when even the
        // fresh ones fill it, start over rather than grow.
        if documents.len() > 1_000 {
            documents.clear();
        }
    }
    documents.insert(client_id.to_owned(), (Instant::now(), client.clone()));
    Ok(client)
}

async fn fetch_client_document(state: &AppState, url: &str) -> Result<Client, String> {
    // Errors stay generic: the client id is anyone's to choose, so the page
    // mustn't describe what answered at an address they picked.
    const UNREACHABLE: &str = "couldn't fetch the client's metadata";
    let http = match state.oauth.metadata_http.get() {
        Some(http) => http,
        None => {
            let http = reqwest::Client::builder()
                .user_agent(concat!("Chek/", env!("CARGO_PKG_VERSION")))
                .dns_resolver(Arc::new(chek_sources::resolve::PublicResolver))
                .no_proxy()
                .https_only(true)
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(10))
                .build()
                .map_err(|_| UNREACHABLE.to_owned())?;
            state.oauth.metadata_http.get_or_init(|| http)
        }
    };
    let mut response = http
        .get(url)
        .header("accept", "application/json")
        .send()
        .await
        .map_err(|_| UNREACHABLE.to_owned())?;
    if !response.status().is_success() {
        return Err(UNREACHABLE.to_owned());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| UNREACHABLE.to_owned())? {
        if bytes.len() + chunk.len() > MAX_METADATA_BYTES {
            return Err("the client's metadata is too large".to_owned());
        }
        bytes.extend_from_slice(&chunk);
    }
    let document: Value = serde_json::from_slice(&bytes)
        .map_err(|_| "the client's metadata isn't JSON".to_owned())?;
    if document.get("client_id").and_then(Value::as_str) != Some(url) {
        return Err("the client's metadata names a different client_id".to_owned());
    }
    let redirect_uris: Vec<String> = document
        .get("redirect_uris")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|u| redirect_uri_allowed(u))
        .map(str::to_owned)
        .collect();
    if redirect_uris.is_empty() {
        return Err("the client's metadata lists no usable redirect_uris".to_owned());
    }
    let host = Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_default();
    let name = document
        .get("client_name")
        .and_then(Value::as_str)
        .map(|n| n.chars().filter(|c| !c.is_control()).take(64).collect())
        .unwrap_or(host);
    Ok(Client {
        id: url.to_owned(),
        name,
        redirect_uris,
    })
}

#[derive(Deserialize)]
struct AuthorizeQuery {
    response_type: Option<String>,
    client_id: Option<String>,
    redirect_uri: Option<String>,
    state: Option<String>,
    code_challenge: Option<String>,
    code_challenge_method: Option<String>,
    resource: Option<String>,
}

/// Names the browser that was shown the sign-in page; see
/// [`AuthRequest::browser`].
const BROWSER_COOKIE: &str = "chek_oauth";

/// The cookie's name on this server. Over https it carries the `__Host-`
/// prefix, which browsers let only this exact host set, so a page on a
/// neighbouring subdomain can't plant a value it knows.
fn browser_cookie_name(issuer: &str) -> String {
    if issuer.starts_with("https://") {
        format!("__Host-{BROWSER_COOKIE}")
    } else {
        BROWSER_COOKIE.to_owned()
    }
}

fn browser_cookie<'a>(headers: &'a HeaderMap, issuer: &str) -> Option<&'a str> {
    let wanted = browser_cookie_name(issuer);
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, value)| *name == wanted && value.len() == 43)
        .map(|(_, value)| value)
}

/// Whether the request comes from the browser the sign-in page was shown to.
fn same_browser(request: &AuthRequest, headers: &HeaderMap, issuer: &str) -> bool {
    browser_cookie(headers, issuer).is_some_and(|cookie| {
        auth::constant_time_eq(s256(cookie).as_bytes(), request.browser.as_bytes())
    })
}

const OTHER_BROWSER: &str = "This sign-in was started somewhere else. Start again from your app, \
and allow cookies for this page.";

fn with_params(url: &Url, pairs: &[(&str, &str)]) -> Url {
    let mut url = url.clone();
    {
        let mut query = url.query_pairs_mut();
        for (key, value) in pairs {
            query.append_pair(key, value);
        }
    }
    url
}

fn see_other(url: &Url) -> Response {
    (
        StatusCode::SEE_OTHER,
        [
            (header::LOCATION, url.as_str()),
            (header::CACHE_CONTROL, "no-store"),
        ],
    )
        .into_response()
}

/// Sends the browser back to the client with an error.
fn redirect_error(request: &AuthRequest, issuer: &str, error: &str, description: &str) -> Response {
    let mut pairs = vec![
        ("error", error),
        ("error_description", description),
        ("iss", issuer),
    ];
    if let Some(state) = &request.state {
        pairs.push(("state", state));
    }
    see_other(&with_params(&request.redirect_uri, &pairs))
}

async fn authorize_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<AuthorizeQuery>,
) -> Response {
    let issuer = base_url(&state, &headers);
    let Some(client_id) = query.client_id.as_deref() else {
        return page(
            StatusCode::BAD_REQUEST,
            &error_page("The app didn't say who it is (no client_id)."),
        );
    };
    let client = match find_client(&state, client_id).await {
        Ok(client) => client,
        Err(message) => return page(StatusCode::BAD_REQUEST, &error_page(&message)),
    };
    // Only once the redirect address is known good may errors go back to it.
    let redirect_uri = match query.redirect_uri.as_deref().map(Url::parse) {
        Some(Ok(url)) if redirect_matches(&client.redirect_uris, &url) => url,
        None if client.redirect_uris.len() == 1 => match Url::parse(&client.redirect_uris[0]) {
            Ok(url) => url,
            Err(_) => {
                return page(
                    StatusCode::BAD_REQUEST,
                    &error_page("The app's address is invalid."),
                );
            }
        },
        _ => {
            return page(
                StatusCode::BAD_REQUEST,
                &error_page("The app asked to be sent somewhere it didn't register."),
            );
        }
    };
    // Kept when the browser already has one, so two sign-ins open at once
    // both work.
    let cookie = browser_cookie(&headers, &issuer).map_or_else(auth::random_token, str::to_owned);
    let mut request = AuthRequest {
        client,
        redirect_uri,
        state: query.state.clone(),
        code_challenge: String::new(),
        provider_verifier: None,
        browser: s256(&cookie),
    };
    if query.response_type.as_deref() != Some("code") {
        return redirect_error(
            &request,
            &issuer,
            "unsupported_response_type",
            "only code is supported",
        );
    }
    let challenge = query.code_challenge.unwrap_or_default();
    if query.code_challenge_method.as_deref() != Some("S256") || !is_s256_challenge(&challenge) {
        return redirect_error(
            &request,
            &issuer,
            "invalid_request",
            "PKCE with S256 is required",
        );
    }
    if let Some(resource) = &query.resource
        && !resource_matches(resource, &issuer)
    {
        return redirect_error(
            &request,
            &issuer,
            "invalid_target",
            "the resource must be this server's /mcp",
        );
    }
    request.code_challenge = challenge;
    let name = request.client.name.clone();
    let host = request
        .redirect_uri
        .host_str()
        .unwrap_or(request.redirect_uri.scheme())
        .to_owned();
    let key = match state.oauth.requests.insert(REQUEST_TTL, request) {
        Ok(key) => key,
        Err(e) => return page(StatusCode::SERVICE_UNAVAILABLE, &error_page(&e.message)),
    };
    let providers: Vec<(String, String)> = state.oidc.provider_names();
    let mut response = page(
        StatusCode::OK,
        &sign_in_page(&name, &host, &key, &providers, None),
    );
    // Lax, so the cookie comes back when the provider returns the browser.
    let secure = if issuer.starts_with("https://") {
        "; Secure"
    } else {
        ""
    };
    if let Ok(value) = HeaderValue::from_str(&format!(
        "{}={cookie}; Path=/; Max-Age={}; HttpOnly; SameSite=Lax{secure}",
        browser_cookie_name(&issuer),
        REQUEST_TTL.as_secs()
    )) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
    response
}

fn resource_matches(resource: &str, issuer: &str) -> bool {
    let resource = resource.trim_end_matches('/');
    resource == format!("{issuer}/mcp") || resource == issuer
}

fn is_s256_challenge(challenge: &str) -> bool {
    challenge.len() == 43
        && challenge
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn s256(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

#[derive(Deserialize)]
struct SignInForm {
    request: String,
    name: Option<String>,
    password: Option<String>,
    deny: Option<String>,
}

async fn authorize_submit(
    State(state): State<AppState>,
    headers: HeaderMap,
    ClientIp(ip): ClientIp,
    Form(form): Form<SignInForm>,
) -> Response {
    let issuer = base_url(&state, &headers);
    let Some(request) = state.oauth.requests.take(&form.request) else {
        return page(
            StatusCode::BAD_REQUEST,
            &error_page("This sign-in has expired. Start again from your app."),
        );
    };
    if form.deny.is_some() {
        return redirect_error(
            &request,
            &issuer,
            "access_denied",
            "the person didn't allow access",
        );
    }
    let name = form.name.unwrap_or_default();
    let password = form.password.unwrap_or_default();
    match auth::check_password(&state, ip, &name, password).await {
        Ok(user) => grant(&state, &issuer, request, Who::User(user.id)),
        Err(e) => {
            // Let them try again on the same page.
            let (client_name, host) = (
                request.client.name.clone(),
                request
                    .redirect_uri
                    .host_str()
                    .unwrap_or(request.redirect_uri.scheme())
                    .to_owned(),
            );
            let message = if e.status == StatusCode::TOO_MANY_REQUESTS {
                e.message
            } else {
                "The name or password is wrong.".to_owned()
            };
            match state.oauth.requests.insert(REQUEST_TTL, request) {
                Ok(key) => page(
                    StatusCode::OK,
                    &sign_in_page(
                        &client_name,
                        &host,
                        &key,
                        &state.oidc.provider_names(),
                        Some(&message),
                    ),
                ),
                Err(e) => page(StatusCode::SERVICE_UNAVAILABLE, &error_page(&e.message)),
            }
        }
    }
}

/// Makes a one-time code and sends the browser back to the client with it.
fn grant(state: &AppState, issuer: &str, request: AuthRequest, who: Who) -> Response {
    let code = state.oauth.codes.insert(
        CODE_TTL,
        Grant {
            client_id: request.client.id.clone(),
            client_name: request.client.name.clone(),
            redirect_uri: request.redirect_uri.clone(),
            code_challenge: request.code_challenge.clone(),
            who,
        },
    );
    match code {
        Ok(code) => {
            let mut pairs = vec![("code", code.as_str()), ("iss", issuer)];
            if let Some(state) = &request.state {
                pairs.push(("state", state));
            }
            see_other(&with_params(&request.redirect_uri, &pairs))
        }
        Err(e) => redirect_error(&request, issuer, "temporarily_unavailable", &e.message),
    }
}

#[derive(Deserialize)]
struct ProviderQuery {
    request: String,
}

/// Signs in through a provider, the way an app does: this server is the app,
/// with a PKCE verifier of its own, and comes back to `/oauth/provider-return`.
async fn provider_start(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<ProviderQuery>,
) -> Response {
    let Some(mut request) = state.oauth.requests.take(&query.request) else {
        return page(
            StatusCode::BAD_REQUEST,
            &error_page("This sign-in has expired. Start again from your app."),
        );
    };
    if !same_browser(&request, &headers, &base_url(&state, &headers)) {
        return page(StatusCode::BAD_REQUEST, &error_page(OTHER_BROWSER));
    }
    let verifier = auth::random_token();
    let challenge = s256(&verifier);
    request.provider_verifier = Some(verifier);
    let key = match state.oauth.requests.insert(REQUEST_TTL, request) {
        Ok(key) => key,
        Err(e) => return page(StatusCode::SERVICE_UNAVAILABLE, &error_page(&e.message)),
    };
    let base = base_url(&state, &headers);
    let return_to = with_params(
        &Url::parse(&format!("{base}/oauth/provider-return")).expect("the base URL is a URL"),
        &[("request", &key)],
    );
    let body = serde_json::from_value(json!({
        "redirectUri": return_to.as_str(),
        "codeChallenge": challenge,
    }));
    let Ok(body) = body else {
        return page(
            StatusCode::INTERNAL_SERVER_ERROR,
            &error_page("Couldn't start signing in."),
        );
    };
    match crate::oidc::authorize(State(state.clone()), Path(id), Ok(Json(body))).await {
        Ok(Json(answer)) => match serde_json::to_value(answer).ok().and_then(|v| {
            v.get("url")
                .and_then(Value::as_str)
                .and_then(|u| Url::parse(u).ok())
        }) {
            Some(url) => see_other(&url),
            None => page(
                StatusCode::BAD_GATEWAY,
                &error_page("The provider gave no sign-in page."),
            ),
        },
        Err(e) => page(e.status, &error_page(&e.message)),
    }
}

#[derive(Deserialize)]
struct ProviderReturn {
    request: String,
    code: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

async fn provider_return(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ProviderReturn>,
) -> Response {
    let issuer = base_url(&state, &headers);
    let Some(request) = state.oauth.requests.take(&query.request) else {
        return page(
            StatusCode::BAD_REQUEST,
            &error_page("This sign-in has expired. Start again from your app."),
        );
    };
    if !same_browser(&request, &headers, &issuer) {
        return page(StatusCode::BAD_REQUEST, &error_page(OTHER_BROWSER));
    }
    let (Some(code), Some(verifier)) = (query.code, request.provider_verifier.clone()) else {
        let description = query
            .error_description
            .or(query.error)
            .unwrap_or_else(|| "the provider sent no code".to_owned());
        return page(
            StatusCode::BAD_REQUEST,
            &error_page(&format!("Signing in failed: {description}")),
        );
    };
    let device = format!("{} (MCP)", request.client.name);
    let body =
        serde_json::from_value(json!({ "code": code, "codeVerifier": verifier, "device": device }));
    let Ok(body) = body else {
        return page(
            StatusCode::INTERNAL_SERVER_ERROR,
            &error_page("Couldn't finish signing in."),
        );
    };
    match crate::oidc::exchange(State(state.clone()), Ok(Json(body))).await {
        Ok(Json(answer)) => {
            let token = serde_json::to_value(answer)
                .ok()
                .and_then(|v| v.get("token").and_then(Value::as_str).map(str::to_owned));
            match token {
                Some(token) => grant(&state, &issuer, request, Who::Session(token)),
                None => page(
                    StatusCode::BAD_GATEWAY,
                    &error_page("The provider started no session."),
                ),
            }
        }
        Err(e) => page(e.status, &error_page(&e.message)),
    }
}

#[derive(Deserialize)]
struct TokenForm {
    grant_type: String,
    code: Option<String>,
    redirect_uri: Option<String>,
    client_id: Option<String>,
    code_verifier: Option<String>,
    resource: Option<String>,
}

async fn token(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<TokenForm>,
) -> Response {
    if form.grant_type != "authorization_code" {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "unsupported_grant_type",
            "only authorization_code is supported; sessions last 90 days from last use",
        );
    }
    // Taken before any check, so each code gets one try.
    let Some(grant) = form
        .code
        .as_deref()
        .and_then(|code| state.oauth.codes.take(code))
    else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_grant",
            "the code has expired or was already used",
        );
    };
    if form.client_id.as_deref() != Some(grant.client_id.as_str()) {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_grant",
            "the code was issued to another client",
        );
    }
    // Compared as parsed addresses, as when the sign-in began: parsing adds
    // the `/` that a client may leave off a bare host.
    if form
        .redirect_uri
        .as_deref()
        .is_some_and(|uri| Url::parse(uri).ok().as_ref() != Some(&grant.redirect_uri))
    {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_grant",
            "redirect_uri doesn't match the sign-in's",
        );
    }
    let verifier = form.code_verifier.unwrap_or_default();
    if !auth::constant_time_eq(s256(&verifier).as_bytes(), grant.code_challenge.as_bytes()) {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_grant",
            "code_verifier doesn't match the code_challenge",
        );
    }
    if let Some(resource) = &form.resource
        && !resource_matches(resource, &base_url(&state, &headers))
    {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_target",
            "the resource must be this server's /mcp",
        );
    }
    let token = match grant.who {
        Who::Session(token) => token,
        Who::User(user_id) => {
            let device = format!("{} (MCP)", grant.client_name);
            match auth::start_session(&state, user_id, Some(&device)).await {
                Ok(token) => token,
                Err(e) => {
                    return oauth_error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "server_error",
                        &e.message,
                    );
                }
            }
        }
    };
    (
        [
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
            (header::PRAGMA, HeaderValue::from_static("no-cache")),
        ],
        Json(json!({
            "access_token": token,
            "token_type": "Bearer",
            "expires_in": TOKEN_SECONDS,
        })),
    )
        .into_response()
}

fn page(status: StatusCode, html: &str) -> Response {
    (
        status,
        [
            (header::CONTENT_SECURITY_POLICY, PAGE_POLICY),
            (header::CACHE_CONTROL, "no-store"),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
        Html(html.to_owned()),
    )
        .into_response()
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

const STYLE: &str = "\
:root{color-scheme:light dark;--blue:#2443d6;--paper:#fbfaf7;--ink:#1d1d22;--mist:#6b6b78;--line:#e3e1db}\
@media (prefers-color-scheme:dark){:root{--paper:#16161b;--ink:#f1f0ec;--mist:#a3a3ad;--line:#34343c;--blue:#7d93ff}}\
*{box-sizing:border-box}body{margin:0;min-height:100vh;display:grid;place-items:center;background:var(--paper);\
color:var(--ink);font:16px/1.5 system-ui,-apple-system,sans-serif}main{width:min(100% - 32px,380px);padding:32px 0}\
h1{font-size:24px;line-height:1.25;margin:0 0 8px}p{margin:0 0 20px;color:var(--mist)}\
label{display:block;font-size:14px;font-weight:600;margin:14px 0 6px}\
input{width:100%;padding:10px 12px;border:1px solid var(--line);border-radius:10px;background:transparent;color:inherit;font:inherit}\
button,a.button{display:block;width:100%;margin-top:12px;padding:11px;border-radius:10px;border:1px solid var(--line);\
background:transparent;color:inherit;font:inherit;font-weight:600;text-align:center;text-decoration:none;cursor:pointer}\
button.primary{background:var(--blue);border-color:var(--blue);color:#fff;margin-top:20px}\
.error{color:#c0392b;font-weight:600}.or{text-align:center;margin:20px 0 4px;font-size:14px}";

fn sign_in_page(
    client: &str,
    host: &str,
    key: &str,
    providers: &[(String, String)],
    error: Option<&str>,
) -> String {
    let key = escape(key);
    let error = error
        .map(|e| format!("<p class=\"error\">{}</p>", escape(e)))
        .unwrap_or_default();
    let provider_links: String = providers
        .iter()
        .map(|(id, name)| {
            format!(
                "<a class=\"button\" href=\"/oauth/provider/{}?request={key}\">Sign in with {}</a>",
                escape(id),
                escape(name)
            )
        })
        .collect();
    let providers_block = if provider_links.is_empty() {
        String::new()
    } else {
        format!("<p class=\"or\">or</p>{provider_links}")
    };
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>Sign in to Chek</title>\
<style>{STYLE}</style></head><body><main>\
<h1>Let {client} use your Chek library</h1>\
<p>Sign in to give {client} the access you have: your libraries, sources and reading progress. \
You'll go back to {host}. You can end this from your devices in Chek at any time.</p>{error}\
<form method=\"post\" action=\"/oauth/authorize\"><input type=\"hidden\" name=\"request\" value=\"{key}\">\
<label for=\"name\">Name</label><input id=\"name\" name=\"name\" autocomplete=\"username\" required autofocus>\
<label for=\"password\">Password</label><input id=\"password\" name=\"password\" type=\"password\" autocomplete=\"current-password\" required>\
<button class=\"primary\" type=\"submit\">Sign in and allow</button></form>{providers_block}\
<form method=\"post\" action=\"/oauth/authorize\"><input type=\"hidden\" name=\"request\" value=\"{key}\">\
<button type=\"submit\" name=\"deny\" value=\"1\">Don't allow</button></form>\
</main></body></html>",
        client = escape(client),
        host = escape(host),
    )
}

fn error_page(message: &str) -> String {
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>Chek</title>\
<style>{STYLE}</style></head><body><main><h1>Couldn't sign in</h1><p>{}</p></main></body></html>",
        escape(message)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_redirects_match_any_port() {
        let registered = vec!["http://127.0.0.1/callback".to_owned()];
        let at = |uri: &str| Url::parse(uri).unwrap();
        assert!(redirect_matches(
            &registered,
            &at("http://127.0.0.1:53124/callback")
        ));
        assert!(!redirect_matches(
            &registered,
            &at("http://127.0.0.1:53124/other")
        ));
        assert!(!redirect_matches(
            &registered,
            &at("http://evil.test/callback")
        ));
        assert!(!redirect_uri_allowed("http://evil.test/callback"));
        assert!(!redirect_uri_allowed("javascript:alert(1)"));
        assert!(redirect_uri_allowed(
            "https://claude.ai/api/mcp/auth_callback"
        ));
    }
}
