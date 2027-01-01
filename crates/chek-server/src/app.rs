//! The Chek web app, served at the server's root when `CHEK_WEB_DIR` points
//! at its build, so a server on plain http, such as one at home, has a
//! reading app and an admin panel at `/admin` without app.chek.page. Every
//! address that isn't a file is one of the app's screens, so it gets the
//! app's page. Addresses under `/api`, `/opds` and `/assets` never do: a
//! missing endpoint or built file is a 404, not the app.

use std::path::Path;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::middleware::Next;
use axum::response::Response;
use reqwest::Url;
use tower_http::services::{ServeDir, ServeFile};

use crate::api::{ApiError, AppState};

/// The app's own pages: scripts and styles from this server only, and
/// connections to any https Chek server the reader signs in to.
const APP_POLICY: &str = "default-src 'self'; connect-src 'self' https:; img-src 'self' blob: data:; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

/// The book reader's frame shows a publication's own pages. It runs in a
/// sandbox of its own origin, takes the book's styles, images and fonts as
/// blob URLs, runs only the reader's scripts, and reaches nothing on the
/// network. Only the app may frame it. [`frame_policy`] adds the server's
/// address to it.
const FRAME_POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'unsafe-inline' blob:; img-src blob: data:; font-src blob: data:; media-src blob:; base-uri 'none'; form-action 'none'; frame-ancestors 'self'";

/// Serves the app's build from `dir`. `public_url` is `CHEK_PUBLIC_URL`.
pub fn router(dir: &Path, public_url: Option<&Url>) -> Router<AppState> {
    // The image keeps a brotli and a gzip copy beside each built file (see
    // the Dockerfile), so browsers download a fraction of the app's bytes.
    let files = |dir: &Path| ServeDir::new(dir).precompressed_br().precompressed_gzip();
    let screens = files(dir).fallback(
        ServeFile::new(dir.join("index.html"))
            .precompressed_br()
            .precompressed_gzip(),
    );
    let public = public_url.map(|url| url.origin().ascii_serialization());
    Router::new()
        .route("/api/{*rest}", axum::routing::any(missing))
        .route("/opds/{*rest}", axum::routing::any(missing))
        // A tab from before an update can ask for a built file that's gone.
        // Given the app's page instead, the browser could keep it as the file.
        .nest_service("/assets", files(&dir.join("assets")))
        .fallback_service(screens)
        .layer(axum::middleware::from_fn_with_state(public, headers))
}

async fn missing(request: Request) -> ApiError {
    ApiError::not_found(format!("there's nothing at {}", request.uri().path()))
}

/// `FRAME_POLICY` with the server's own address beside `'self'` in
/// `script-src`. In some versions of Safari `'self'` matches nothing in a
/// sandboxed frame: an http address before 26.5, and any address in 26.5 on
/// iPhone. Without the address the reader's scripts don't load there and
/// books are blank. It's `CHEK_PUBLIC_URL` when set, and what the request
/// was sent to, since a server is often opened at home by another.
fn frame_policy(public: Option<&str>, headers: &HeaderMap) -> HeaderValue {
    let mut scripts = "script-src 'self'".to_owned();
    let asked = asked_host(headers);
    // A proxy that serves https may not say so, and then it could be either.
    let schemes: &[&str] = if forwarded_https(headers) {
        &["https"]
    } else {
        &["http", "https"]
    };
    let asked = asked.iter().flat_map(|host| {
        schemes
            .iter()
            .map(move |scheme| format!("{scheme}://{host}"))
    });
    for address in public.map(str::to_owned).into_iter().chain(asked) {
        scripts.push(' ');
        scripts.push_str(&address);
    }
    HeaderValue::from_str(&FRAME_POLICY.replacen("script-src 'self'", &scripts, 1))
        .unwrap_or(HeaderValue::from_static(FRAME_POLICY))
}

fn forwarded_https(headers: &HeaderMap) -> bool {
    headers
        .get("x-forwarded-proto")
        .is_some_and(|scheme| scheme == "https")
}

/// The host and port in the request's `Host`. The visitor writes that
/// header, so one that isn't a plain host and port is left out: a space,
/// `;` or `*` would change what the policy allows. `X-Forwarded-Host` isn't
/// read, because a cache may keep an answer without telling two of them
/// apart.
fn asked_host(headers: &HeaderMap) -> Option<&str> {
    let host = headers.get(header::HOST)?.to_str().ok()?;
    let (name, port) = host.split_once(':').unwrap_or((host, "80"));
    let plain = !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
        && port.bytes().all(|b| b.is_ascii_digit())
        && port.parse::<u16>().is_ok();
    plain.then_some(host)
}

async fn headers(State(public): State<Option<String>>, request: Request, next: Next) -> Response {
    let path = request.uri().path().to_owned();
    let frame = path
        .starts_with("/reader-frame/")
        .then(|| frame_policy(public.as_deref(), request.headers()));
    let mut response = next.run(request).await;
    let found = !response.status().is_client_error();
    if path.starts_with("/api/") || path.starts_with("/opds/") {
        return response;
    }
    let headers = response.headers_mut();
    let html = headers
        .get(header::CONTENT_TYPE)
        .is_some_and(|t| t.as_bytes().starts_with(b"text/html"));
    // Built scripts and styles are named by their content, so they never
    // change; everything else is fetched fresh to pick up a new build.
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if path.starts_with("/assets/") && found && !html {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        }),
    );
    if let Some(policy) = frame {
        headers.insert(header::CONTENT_SECURITY_POLICY, policy);
    } else if html {
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(APP_POLICY),
        );
        headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    }
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}
