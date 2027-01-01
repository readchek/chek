//! HTTP handlers. Routes, request and response shapes follow `openapi.yaml`
//! at the repository root; change both together.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post, put};
use axum::{Json, Router};
use chek_catalog::{
    Catalog, CatalogError, Library, LibraryKind, PageRecord, PublicationFile, PublicationSummary,
    ReadingCursor, RecentBy, RecentSeriesCursor, ScanStatus, SeriesSummary,
};
use chek_formats::{Compression, PageEntry, natural_key};
use chek_library::{KavitaConfig, KomgaAuth, KomgaConfig, ScanOptions, SourceConfig};
use serde::{Deserialize, Serialize};
use tower::ServiceExt;

use crate::auth::{self, CurrentUser};
use crate::{annotations, browse, extensions, installs, oidc, progress};
use tower_http::CompressionLevel;
use tower_http::compression::CompressionLayer;
use tower_http::compression::predicate::{Predicate, SizeAbove};
use tower_http::services::ServeFile;
use tracing::error;

#[derive(Clone)]
pub struct AppState {
    pub catalog: Arc<Catalog>,
    pub scan: ScanOptions,
    /// Present until the first admin is created; see [`crate::auth::setup`].
    pub setup_token: Arc<std::sync::Mutex<Option<String>>>,
    /// Basic auth checks that passed; see [`crate::auth`].
    pub basic_auth_cache: Arc<std::sync::Mutex<std::collections::HashSet<[u8; 32]>>>,
    pub password_limiter: Arc<crate::limit::PasswordLimiter>,
    /// Reverse proxies whose `X-Forwarded-For` is believed.
    pub trusted_proxies: Arc<Vec<crate::limit::IpRange>>,
    /// A header those proxies set to the client's address, believed before
    /// `X-Forwarded-For`.
    pub client_ip_header: Option<axum::http::HeaderName>,
    /// The largest file an upload may send.
    pub max_upload_bytes: u64,
    /// Installed extension components and the sources loaded from them.
    pub extensions: Arc<chek_sources::Extensions>,
    /// Missing extension files being fetched again; see [`crate::restore`].
    pub restores: Arc<crate::restore::Restores>,
    /// Reading progress waiting to be written to Komga libraries.
    pub progress_writes: crate::remote::ProgressWrites,
    /// Sign-in providers and the sign-ins in progress with them.
    pub oidc: Arc<crate::oidc::Oidc>,
    /// Names of shared demo accounts; see [`crate::auth::CurrentUser::demo`].
    pub demo_users: Arc<Vec<String>>,
    /// Complete chapter lists read from sources lately; see
    /// [`crate::browse::ChapterLists`].
    pub chapter_lists: Arc<crate::browse::ChapterLists>,
    /// Comment answers read from sources lately; see
    /// [`crate::comments::CommentPages`].
    pub comment_pages: Arc<crate::comments::CommentPages>,
    /// Origins of the Chek web app, which may call the API from a browser.
    pub web_origins: Arc<Vec<String>>,
    /// One-time codes that sign the web app in; see [`crate::web`].
    pub web_links: Arc<crate::web::WebLinks>,
    /// The web app's build, served at the root; see [`crate::app`].
    pub web_dir: Option<PathBuf>,
    /// `CHEK_PUBLIC_URL`, the address people reach the server at.
    pub public_url: Option<reqwest::Url>,
    /// MCP clients signing in; see [`crate::oauth`].
    pub oauth: Arc<crate::oauth::OAuth>,
}

/// Starts a background scan of every library.
pub async fn scan_all_libraries(state: &AppState) -> Result<(), CatalogError> {
    let catalog = state.catalog.clone();
    let libraries = tokio::task::spawn_blocking(move || catalog.libraries())
        .await
        .expect("listing libraries does not panic")?;
    for library in &libraries {
        start_scan(state, library.id);
    }
    Ok(())
}

/// Scans every library of `kind` again each `interval`, skipping one still
/// scanning: a sync for source libraries, a walk of the folder for the rest.
pub fn scan_every(state: AppState, kind: LibraryKind, interval: std::time::Duration) {
    tokio::spawn(async move {
        let mut ticks = tokio::time::interval(interval);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // The first tick is immediate, and startup already scanned.
        ticks.tick().await;
        loop {
            ticks.tick().await;
            match blocking(&state, |c| c.libraries()).await {
                Ok(libraries) => {
                    for library in libraries.iter().filter(|l| l.kind == kind) {
                        start_scan(&state, library.id);
                    }
                }
                Err(e) => error!(error = %e.message, "could not list libraries to scan"),
            }
        }
    });
}

/// What a browser finds on a server run from source without the web app.
async fn no_web_app() -> (StatusCode, &'static str) {
    (
        StatusCode::NOT_FOUND,
        "This Chek server is running, but without the web app and admin panel.\n\n\
         The Docker image has them. From source, run `bun run build:server` in the web\n\
         folder of https://github.com/readchek/app, then start the server with\n\
         CHEK_WEB_DIR set to the dist-server folder it makes.\n",
    )
}

pub fn router(state: AppState) -> Router {
    let app = match &state.web_dir {
        Some(dir) => crate::app::router(dir, state.public_url.as_ref()),
        None => Router::new()
            .route("/", get(no_web_app))
            .route("/admin", get(no_web_app)),
    };
    let api = Router::new()
        .route("/health", get(health))
        .route("/api/v1/server", get(crate::admin::server_info))
        .route("/api/v1/server/folders", get(crate::admin::list_folders))
        .route("/verify", get(crate::verification::page))
        .route(
            "/api/v1/me/extensions/{id}/browser/resume",
            post(crate::verification::resume),
        )
        .route(
            "/api/v1/me/extensions/{id}/browser",
            post(crate::verification::start).delete(crate::verification::close),
        )
        .route(
            "/api/v1/me/extensions/{id}/browser/frame",
            get(crate::verification::frame),
        )
        .route(
            "/api/v1/me/extensions/{id}/browser/click",
            post(crate::verification::click),
        )
        .route("/api/v1/libraries", get(list_libraries).post(add_library))
        .route(
            "/api/v1/libraries/{id}",
            get(get_library)
                .patch(crate::admin::update_library)
                .delete(crate::admin::delete_library),
        )
        .route("/api/v1/libraries/{id}/scan", post(scan_library))
        .route("/api/v1/libraries/{id}/scan/failures", get(scan_failures))
        .route(
            "/api/v1/libraries/{id}/files/{*path}",
            put(crate::upload::upload),
        )
        .route(
            "/api/v1/libraries/{id}/publications",
            get(list_publications),
        )
        .route(
            "/api/v1/libraries/{id}/series",
            get(list_series).post(crate::source_libraries::follow_series),
        )
        .route("/api/v1/libraries/{id}/series/letters", get(series_letters))
        .route(
            "/api/v1/series/{id}",
            get(get_series).patch(crate::edits::edit_series),
        )
        .route(
            "/api/v1/series/{id}/edits",
            axum::routing::delete(crate::edits::clear_series_edits),
        )
        .route(
            "/api/v1/series/{id}/publications",
            get(list_series_publications),
        )
        .route("/api/v1/search", get(search))
        .route("/api/v1/setup", post(auth::setup))
        .route("/api/v1/auth/sign-in", post(auth::sign_in))
        .route("/api/v1/auth/sign-out", post(auth::sign_out))
        .route("/api/v1/auth/providers", get(oidc::list_providers))
        .route(
            "/api/v1/auth/providers/{id}/authorize",
            post(oidc::authorize),
        )
        .route("/api/v1/auth/callback", get(oidc::callback))
        .route("/api/v1/auth/exchange", post(oidc::exchange))
        .route("/api/v1/auth/web-link", post(crate::web::open_link))
        .route("/api/v1/me", get(auth::me))
        .route("/api/v1/me/web-link", post(crate::web::create_link))
        .route("/api/v1/me/password", put(auth::change_password))
        .route("/api/v1/me/sessions", get(auth::list_sessions))
        .route("/api/v1/me/identities", get(oidc::list_identities))
        .route(
            "/api/v1/me/identities/{provider}",
            axum::routing::delete(oidc::unlink),
        )
        .route(
            "/api/v1/me/identities/{provider}/authorize",
            post(oidc::authorize_link),
        )
        .route("/api/v1/me/continue-reading", get(continue_reading))
        .route("/api/v1/recently-added", get(recently_added))
        .route(
            "/api/v1/me/sessions/{id}",
            axum::routing::delete(auth::delete_session),
        )
        .route(
            "/api/v1/users",
            get(auth::list_users).post(auth::create_user),
        )
        .route(
            "/api/v1/users/{id}",
            patch(auth::update_user).delete(auth::delete_user),
        )
        .route(
            "/api/v1/publications/{id}",
            get(get_publication).patch(crate::edits::edit_publication),
        )
        .route(
            "/api/v1/publications/{id}/edits",
            axum::routing::delete(crate::edits::clear_edits),
        )
        .route("/api/v1/publications/{id}/file", get(get_file))
        .route("/api/v1/publications/{id}/cover", get(get_cover))
        .route("/api/v1/publications/{id}/pages", get(list_pages))
        .route("/api/v1/publications/{id}/pages/{index}", get(get_page))
        .route(
            "/api/v1/publications/{id}/progress",
            get(progress::get_progress)
                .put(progress::save_progress)
                .delete(progress::clear_progress),
        )
        .route(
            "/api/v1/publications/{id}/finished",
            axum::routing::put(progress::finish_publication),
        )
        .route(
            "/api/v1/series/{id}/progress",
            axum::routing::delete(progress::clear_series_progress),
        )
        .route(
            "/api/v1/series/{id}/finished",
            axum::routing::put(progress::finish_series),
        )
        .route(
            "/api/v1/publications/{id}/annotations",
            get(annotations::list_annotations).post(annotations::add_annotation),
        )
        .route(
            "/api/v1/annotations/{id}",
            patch(annotations::update_annotation).delete(annotations::delete_annotation),
        )
        .route(
            "/api/v1/extension-repositories",
            get(extensions::list_repositories).post(extensions::add_repository),
        )
        .route(
            "/api/v1/extension-repositories/{id}",
            axum::routing::delete(extensions::delete_repository)
                .patch(extensions::update_repository),
        )
        .route(
            "/api/v1/extension-repositories/{id}/refresh",
            post(extensions::refresh_repository),
        )
        .route("/api/v1/extensions", get(extensions::list_extensions))
        .route(
            "/api/v1/me/content-ratings",
            get(crate::content_ratings::get_content_ratings)
                .put(crate::content_ratings::set_content_ratings),
        )
        .route("/api/v1/me/extensions", get(installs::list_installed))
        .route(
            "/api/v1/users/{userId}/extensions/{id}",
            put(installs::install_for_user),
        )
        .route(
            "/api/v1/me/extensions/{id}",
            put(installs::install).delete(installs::uninstall),
        )
        .route("/api/v1/me/extensions/{id}/search", get(browse::search))
        .route("/api/v1/me/extensions/{id}/series", get(browse::series))
        .route("/api/v1/me/extensions/{id}/chapters", get(browse::chapters))
        .route(
            "/api/v1/me/extensions/{id}/release-group",
            put(browse::set_release_group),
        )
        .route("/api/v1/me/extensions/{id}/pages", get(browse::pages))
        .route("/api/v1/me/extensions/{id}/content", get(browse::content))
        .route("/api/v1/me/extensions/{id}/file", get(browse::file))
        .route("/api/v1/me/extensions/{id}/image", get(browse::image))
        .route(
            "/api/v1/me/extensions/{id}/comments",
            get(crate::comments::list),
        )
        .route(
            "/api/v1/me/extensions/{id}/comments/summary",
            get(crate::comments::summary),
        )
        .route(
            "/api/v1/me/extensions/{id}/comments/replies",
            get(crate::comments::replies),
        )
        .route(
            "/api/v1/settings",
            get(extensions::get_settings).put(extensions::update_settings),
        )
        .merge(crate::opds::router(state.clone()))
        .merge(crate::oauth::router())
        .merge(app)
        .layer(axum::middleware::from_fn(crate::rejections::as_api_errors))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::telemetry::trace_request,
        ))
        .layer(
            CompressionLayer::new()
                .quality(CompressionLevel::Fastest)
                .compress_when(SizeAbove::new(1024).and(is_json)),
        )
        .layer(crate::web::cors(&state.web_origins))
        .with_state(state.clone());
    // MCP tool calls go through the API's own routes, so every rule they
    // enforce applies to assistants too.
    let mcp = crate::mcp::router(state.clone(), api.clone()).layer(
        axum::middleware::from_fn_with_state(state, crate::telemetry::trace_request),
    );
    // Merged ahead of the app, whose fallback would otherwise answer /mcp.
    mcp.merge(api)
}

/// Whether an answer is one of the API's or OPDS's own. Pages, covers and
/// books are compressed already, and a book's file is read by byte ranges.
fn is_json(
    _: StatusCode,
    _: axum::http::Version,
    headers: &HeaderMap,
    _: &axum::http::Extensions,
) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|t| t.starts_with("application/json") || t.starts_with("application/opds"))
}

const DEFAULT_PAGE_SIZE: u32 = 50;
const MAX_PAGE_SIZE: u32 = 200;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LibraryDto {
    id: i64,
    name: String,
    kind: &'static str,
    path: Option<String>,
    /// Where a source library reads from. Credentials are never returned.
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<SourceDto>,
    scan: ScanDto,
    created_at: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SourceDto {
    r#type: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    library_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    extension_id: Option<String>,
    /// The Chek user whose progress is written back to the source's account.
    #[serde(skip_serializing_if = "Option::is_none")]
    progress_user_id: Option<i64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ScanDto {
    status: &'static str,
    error: Option<String>,
    finished_at: Option<String>,
    /// How many files or source items the last scan couldn't read.
    failures: u64,
}

impl From<Library> for LibraryDto {
    fn from(l: Library) -> Self {
        Self {
            id: l.id,
            name: l.name,
            kind: match l.kind {
                LibraryKind::Folder => "folder",
                LibraryKind::Source => "source",
            },
            path: l.root_path,
            source: l
                .source_config
                .and_then(|c| serde_json::from_str::<SourceConfig>(&c).ok())
                .map(|c| match c {
                    SourceConfig::Komga(c) => SourceDto {
                        r#type: "komga",
                        url: Some(c.url),
                        library_ids: c.library_ids,
                        extension_id: None,
                        progress_user_id: c.progress_user_id,
                    },
                    SourceConfig::Kavita(c) => SourceDto {
                        r#type: "kavita",
                        url: Some(c.url),
                        library_ids: c.library_ids.iter().map(ToString::to_string).collect(),
                        extension_id: None,
                        progress_user_id: c.progress_user_id,
                    },
                    SourceConfig::Extension(c) => SourceDto {
                        r#type: "extension",
                        url: None,
                        library_ids: Vec::new(),
                        extension_id: Some(c.extension_id),
                        progress_user_id: None,
                    },
                }),
            scan: ScanDto {
                status: l.scan_status.as_str(),
                error: l.scan_error,
                finished_at: l.scanned_at,
                failures: l.scan_failures,
            },
            created_at: l.created_at,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PublicationDto {
    id: i64,
    series: SeriesRefDto,
    title: String,
    number_label: Option<String>,
    format: String,
    page_count: Option<i64>,
    available: bool,
    has_cover: bool,
}

/// A publication with the metadata shown when it's opened.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PublicationDetailDto {
    #[serde(flatten)]
    summary: PublicationDto,
    /// Fields an admin changed by hand, which rescans keep.
    edited_fields: Vec<&'static str>,
    contributors: Vec<ContributorDto>,
    description: Option<String>,
    publisher: Option<String>,
    language: Option<String>,
    published: Option<String>,
    reading_direction: Option<String>,
}

#[derive(Serialize)]
struct ContributorDto {
    name: String,
    role: String,
}

#[derive(Serialize)]
struct SeriesRefDto {
    id: i64,
    title: String,
}

impl From<PublicationSummary> for PublicationDto {
    fn from(p: PublicationSummary) -> Self {
        Self {
            id: p.id,
            series: SeriesRefDto {
                id: p.series_id,
                title: p.series_title,
            },
            title: p.title,
            number_label: p.number_label,
            format: p.format,
            page_count: p.page_count,
            available: p.available,
            has_cover: p.has_cover,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Page<T> {
    items: Vec<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_cursor: Option<String>,
}

/// The number of items a client asked for in one page, within bounds.
fn page_limit(limit: Option<u32>) -> u32 {
    limit.unwrap_or(DEFAULT_PAGE_SIZE).clamp(1, MAX_PAGE_SIZE)
}

/// The cursor for the page after `items`, made from the last one. A page
/// that isn't full is the last, and has none.
fn cursor_after<T>(items: &[T], limit: u32, cursor: impl Fn(&T) -> String) -> Option<String> {
    items
        .last()
        .filter(|_| items.len() == limit as usize)
        .map(cursor)
}

async fn health() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "status": "ok" }))
}

async fn list_libraries(
    State(state): State<AppState>,
    current: CurrentUser,
) -> Result<Json<Page<LibraryDto>>, ApiError> {
    let libraries = blocking(&state, |c| c.libraries()).await?;
    Ok(Json(Page {
        items: libraries
            .into_iter()
            .filter(|l| current.user.can_read(l.id))
            .map(Into::into)
            .collect(),
        next_cursor: None,
    }))
}

/// A folder library names a `path`, a Komga library names `komga`, a Kavita
/// library names `kavita`, and a library of followed series names the
/// `extension` it runs on.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewLibrary {
    name: String,
    path: Option<String>,
    komga: Option<NewKomga>,
    kavita: Option<NewKavita>,
    extension: Option<crate::source_libraries::NewExtensionSource>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct NewKomga {
    url: String,
    api_key: Option<String>,
    username: Option<String>,
    password: Option<String>,
    library_ids: Option<Vec<String>>,
    /// Whether the admin adding the library has their reading progress
    /// written back to this Komga account. Default true.
    write_progress: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct NewKavita {
    url: String,
    api_key: String,
    library_ids: Option<Vec<i64>>,
    /// Whether the admin adding the library has their reading progress
    /// written back to this Kavita account. Default true.
    write_progress: Option<bool>,
}

async fn add_library(
    State(state): State<AppState>,
    current: CurrentUser,
    body: Result<Json<NewLibrary>, JsonRejection>,
) -> Result<(StatusCode, Json<LibraryDto>), ApiError> {
    current.require_admin()?;
    let Json(body) = body?;
    let name = body.name.trim().to_owned();
    if name.is_empty() {
        return Err(ApiError::bad_request("name must not be empty"));
    }
    let path = match (body.path, body.komga, body.kavita, body.extension) {
        (Some(path), None, None, None) => path,
        (None, Some(komga), None, None) => {
            let config = SourceConfig::Komga(komga_config(current.user.id, komga, None)?);
            return add_source_library(state, name, config).await;
        }
        (None, None, Some(kavita), None) => {
            let config = SourceConfig::Kavita(kavita_config(current.user.id, kavita, None));
            return add_source_library(state, name, config).await;
        }
        (None, None, None, Some(extension)) => {
            return crate::source_libraries::add_library(&state, &current, name, extension).await;
        }
        _ => {
            return Err(ApiError::bad_request(
                "send one of path, for a folder library, komga, for a Komga library, \
                 kavita, for a Kavita library, or extension, for series followed \
                 through an installed extension",
            ));
        }
    };
    let path = library_folder(&path).await?;

    let library = blocking(&state, move |c| c.add_folder_library(&name, &path)).await?;
    start_scan(&state, library.id);
    Ok((StatusCode::CREATED, Json(library.into())))
}

/// The full path of a folder a library can read, or why it can't.
pub(crate) async fn library_folder(path: &str) -> Result<String, ApiError> {
    let path = PathBuf::from(path);
    if !path.is_absolute() {
        return Err(ApiError::bad_request(
            "path must be an absolute path on the server",
        ));
    }
    let path = tokio::fs::canonicalize(&path)
        .await
        .map_err(|e| ApiError::bad_request(format!("cannot open {}: {e}", path.display())))?;
    if !path.is_dir() {
        return Err(ApiError::bad_request(format!(
            "{} is not a folder",
            path.display()
        )));
    }
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| ApiError::bad_request("path must be valid UTF-8"))
}

/// A source's settings as an admin sent them, for a new library or, with
/// `current`, in place of a library's settings. Which of the source's
/// libraries to read and whose progress to write back stay as they are
/// unless they're sent. The credentials never do, so a key can't be sent to
/// another address without knowing it.
pub(crate) fn komga_config(
    admin_id: i64,
    komga: NewKomga,
    current: Option<&KomgaConfig>,
) -> Result<KomgaConfig, ApiError> {
    let auth = match (komga.api_key, komga.username, komga.password) {
        (Some(api_key), None, None) => KomgaAuth::ApiKey { api_key },
        (None, Some(username), Some(password)) => KomgaAuth::Basic { username, password },
        _ => {
            return Err(ApiError::bad_request(
                "komga needs either apiKey, or username and password",
            ));
        }
    };
    Ok(KomgaConfig {
        url: komga.url,
        auth,
        library_ids: komga
            .library_ids
            .or_else(|| current.map(|c| c.library_ids.clone()))
            .unwrap_or_default(),
        progress_user_id: progress_user(
            admin_id,
            komga.write_progress,
            current.map(|c| c.progress_user_id),
        ),
    })
}

/// [`komga_config`], for Kavita.
pub(crate) fn kavita_config(
    admin_id: i64,
    kavita: NewKavita,
    current: Option<&KavitaConfig>,
) -> KavitaConfig {
    KavitaConfig {
        url: kavita.url,
        api_key: kavita.api_key,
        library_ids: kavita
            .library_ids
            .or_else(|| current.map(|c| c.library_ids.clone()))
            .unwrap_or_default(),
        progress_user_id: progress_user(
            admin_id,
            kavita.write_progress,
            current.map(|c| c.progress_user_id),
        ),
    }
}

fn progress_user(
    admin_id: i64,
    write_progress: Option<bool>,
    current: Option<Option<i64>>,
) -> Option<i64> {
    match (write_progress, current) {
        // Whoever's progress it already is stays.
        (None | Some(true), Some(Some(user_id))) => Some(user_id),
        (None, Some(None)) | (Some(false), _) => None,
        (None | Some(true), _) => Some(admin_id),
    }
}

/// Checks that a source answers, and returns its settings as they're stored.
pub(crate) async fn checked_source(
    state: &AppState,
    config: &SourceConfig,
) -> Result<String, ApiError> {
    config.check(&state.scan.http).await.map_err(|e| ApiError {
        status: StatusCode::BAD_REQUEST,
        code: "source_check_failed",
        message: e.to_string(),
    })?;
    serde_json::to_string(config).map_err(ApiError::internal)
}

/// Adds a Komga or Kavita library and starts its first sync.
async fn add_source_library(
    state: AppState,
    name: String,
    config: SourceConfig,
) -> Result<(StatusCode, Json<LibraryDto>), ApiError> {
    // Checked first, so a typo fails here rather than in the first sync.
    let config = checked_source(&state, &config).await?;
    let library = blocking(&state, move |c| c.add_source_library(&name, &config)).await?;
    start_scan(&state, library.id);
    Ok((StatusCode::CREATED, Json(library.into())))
}

async fn get_library(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<i64>,
) -> Result<Json<LibraryDto>, ApiError> {
    let library = blocking(&state, move |c| c.library(id)).await?;
    library
        .filter(|l| current.user.can_read(l.id))
        .map(|l| Json(l.into()))
        .ok_or_else(|| ApiError::library_not_found(id))
}

async fn scan_library(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    current.require_admin()?;
    let library = blocking(&state, move |c| c.library(id))
        .await?
        .ok_or_else(|| ApiError::library_not_found(id))?;
    if library.scan_status == ScanStatus::Scanning {
        return Err(ApiError {
            status: StatusCode::CONFLICT,
            code: "scan_in_progress",
            message: format!("library {id} is already being scanned"),
        });
    }
    start_scan(&state, id);
    Ok(StatusCode::ACCEPTED)
}

#[derive(Serialize)]
struct ScanFailureDto {
    path: String,
    reason: String,
}

/// `GET /api/v1/libraries/{id}/scan/failures`: what the library's last scan
/// couldn't read, by path. Admin only, since paths and reasons describe the
/// server's folders.
async fn scan_failures(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<i64>,
    Query(query): Query<PageQuery>,
) -> Result<Json<Page<ScanFailureDto>>, ApiError> {
    current.require_admin()?;
    let limit = page_limit(query.limit);
    let found = blocking(&state, move |c| {
        if c.library(id)?.is_none() {
            return Ok(None);
        }
        Ok(Some(c.scan_failures(id, query.cursor.as_deref(), limit)?))
    })
    .await?
    .ok_or_else(|| ApiError::library_not_found(id))?;
    // The cursor is the last path, which the list is ordered by.
    let next_cursor = cursor_after(&found, limit, |f| f.path.clone());
    Ok(Json(Page {
        items: found
            .into_iter()
            .map(|f| ScanFailureDto {
                path: f.path,
                reason: f.reason,
            })
            .collect(),
        next_cursor,
    }))
}

#[derive(Deserialize)]
struct PageQuery {
    cursor: Option<String>,
    limit: Option<u32>,
}

#[derive(Deserialize)]
struct SeriesPublicationsQuery {
    cursor: Option<String>,
    limit: Option<u32>,
    #[serde(default)]
    order: ListOrder,
}

/// Which way a list runs.
#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ListOrder {
    #[default]
    Asc,
    Desc,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecentQuery {
    library_id: Option<i64>,
    cursor: Option<String>,
    limit: Option<u32>,
}

/// Newest publications first, across every readable library or one.
async fn recently_added(
    State(state): State<AppState>,
    current: CurrentUser,
    Query(query): Query<RecentQuery>,
) -> Result<Json<Page<PublicationDto>>, ApiError> {
    let after = parse_cursor(query.cursor.as_deref())?;
    let limit = page_limit(query.limit);
    let items = recent_publications(&state, &current, query.library_id, after, limit).await?;
    let next_cursor = cursor_after(&items, limit, |p| p.id.to_string());
    Ok(Json(Page {
        items: items.into_iter().map(Into::into).collect(),
        next_cursor,
    }))
}

/// One page of recently added publications for the API and OPDS.
pub(crate) async fn recent_publications(
    state: &AppState,
    current: &CurrentUser,
    library_id: Option<i64>,
    after: Option<i64>,
    limit: u32,
) -> Result<Vec<PublicationSummary>, ApiError> {
    let user = current.user.clone();
    let read = move |c: &Catalog| c.recently_added(&user, library_id, after, limit);
    match library_id {
        Some(id) => in_library(state, current, id, move |c, _| read(c)).await,
        None => blocking(state, read).await,
    }
}

/// Answers as not found when the user may not read the library `id`. Lists
/// check it before their cursor, so a hidden library looks the same whatever
/// the query.
pub(crate) fn readable_library(current: &CurrentUser, id: i64) -> Result<(), ApiError> {
    if current.user.can_read(id) {
        Ok(())
    } else {
        Err(ApiError::library_not_found(id))
    }
}

/// Reads from the catalog with the library `id`, or answers as not found
/// unless it exists and the user may read it.
pub(crate) async fn in_library<T, F>(
    state: &AppState,
    current: &CurrentUser,
    id: i64,
    read: F,
) -> Result<T, ApiError>
where
    F: FnOnce(&Catalog, Library) -> Result<T, CatalogError> + Send + 'static,
    T: Send + 'static,
{
    readable_library(current, id)?;
    blocking(state, move |c| {
        c.library(id)?.map(|library| read(c, library)).transpose()
    })
    .await?
    .ok_or_else(|| ApiError::library_not_found(id))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ReadingDto {
    publication: PublicationDto,
    progress: progress::ProgressDto,
}

/// Publications the user has started and not finished, most recently read
/// first.
async fn continue_reading(
    State(state): State<AppState>,
    current: CurrentUser,
    Query(query): Query<PageQuery>,
) -> Result<Json<Page<ReadingDto>>, ApiError> {
    let after = parse_reading_cursor(query.cursor.as_deref())?;
    let limit = page_limit(query.limit);
    if current.demo {
        // Demo places aren't kept; see `progress::save_progress`.
        return Ok(Json(Page {
            items: Vec::new(),
            next_cursor: None,
        }));
    }
    let user = current.user.clone();
    let items = blocking(&state, move |c| {
        c.continue_reading(&user, after.as_ref(), limit)
    })
    .await?;
    let next_cursor = cursor_after(&items, limit, |item| ReadingCursor::after(item).to_string());
    let items = items
        .into_iter()
        .map(|(publication, progress)| {
            Ok(ReadingDto {
                publication: publication.into(),
                progress: progress.try_into()?,
            })
        })
        .collect::<Result<_, ApiError>>()?;
    Ok(Json(Page { items, next_cursor }))
}

async fn list_publications(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<i64>,
    Query(query): Query<PageQuery>,
) -> Result<Json<Page<PublicationDto>>, ApiError> {
    readable_library(&current, id)?;
    let after = parse_cursor(query.cursor.as_deref())?;
    let limit = page_limit(query.limit);
    let items = in_library(&state, &current, id, move |c, _| {
        c.publications(id, after, limit)
    })
    .await?;
    let next_cursor = cursor_after(&items, limit, |p| p.id.to_string());
    Ok(Json(Page {
        items: items.into_iter().map(Into::into).collect(),
        next_cursor,
    }))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SeriesDto {
    id: i64,
    library_id: i64,
    title: String,
    publication_count: i64,
    cover_publication_id: Option<i64>,
    /// Fields an admin set by hand, which scans keep.
    edited_fields: Vec<&'static str>,
}

impl From<SeriesSummary> for SeriesDto {
    fn from(s: SeriesSummary) -> Self {
        Self {
            id: s.id,
            library_id: s.library_id,
            title: s.title,
            publication_count: s.publication_count,
            cover_publication_id: s.cover_publication_id,
            edited_fields: if s.title_edited {
                vec!["title"]
            } else {
                Vec::new()
            },
        }
    }
}

/// Reads a continue reading cursor.
pub(crate) fn parse_reading_cursor(
    cursor: Option<&str>,
) -> Result<Option<ReadingCursor>, ApiError> {
    cursor
        .map(|c| {
            c.parse()
                .map_err(|_| ApiError::bad_request("cursor is not valid"))
        })
        .transpose()
}

/// Reads any other list's cursor, which is the id of the last item on the
/// previous page.
pub(crate) fn parse_cursor(cursor: Option<&str>) -> Result<Option<i64>, ApiError> {
    cursor
        .map(|c| {
            c.parse::<i64>()
                .map_err(|_| ApiError::bad_request("cursor is not valid"))
        })
        .transpose()
}

/// Longer queries are almost certainly not typed by a person.
const MAX_QUERY_CHARS: usize = 200;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchQuery {
    q: Option<String>,
    library_id: Option<i64>,
    cursor: Option<String>,
    limit: Option<u32>,
}

async fn search(
    State(state): State<AppState>,
    current: CurrentUser,
    Query(query): Query<SearchQuery>,
) -> Result<Json<Page<PublicationDto>>, ApiError> {
    let offset = parse_cursor(query.cursor.as_deref())?;
    let limit = page_limit(query.limit);
    let items = search_publications(
        &state,
        &current,
        query.q.as_deref().unwrap_or_default(),
        query.library_id,
        offset,
        limit,
    )
    .await?;
    let next_cursor = cursor_after(&items, limit, |_| {
        (offset.unwrap_or(0) + i64::from(limit)).to_string()
    });
    Ok(Json(Page {
        items: items.into_iter().map(Into::into).collect(),
        next_cursor,
    }))
}

/// One page of search results for the API and OPDS. The cursor is the
/// number of results already returned.
pub(crate) async fn search_publications(
    state: &AppState,
    current: &CurrentUser,
    query: &str,
    library_id: Option<i64>,
    offset: Option<i64>,
    limit: u32,
) -> Result<Vec<PublicationSummary>, ApiError> {
    let query = query.trim().to_owned();
    if query.is_empty() {
        return Err(ApiError::bad_request("q is required"));
    }
    if query.chars().count() > MAX_QUERY_CHARS {
        return Err(ApiError::bad_request(format!(
            "q is longer than {MAX_QUERY_CHARS} characters"
        )));
    }
    let offset = u32::try_from(offset.unwrap_or(0))
        .map_err(|_| ApiError::bad_request("cursor is not valid"))?;
    let user = current.user.clone();
    let read = move |c: &Catalog| c.search(&user, library_id, &query, offset, limit);
    match library_id {
        Some(id) => in_library(state, current, id, move |c, _| read(c)).await,
        None => blocking(state, read).await,
    }
}

/// What a library's series are listed by.
#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum SeriesSort {
    #[default]
    Title,
    Added,
    Read,
}

#[derive(Deserialize)]
struct SeriesQuery {
    cursor: Option<String>,
    limit: Option<u32>,
    #[serde(default)]
    sort: SeriesSort,
    from: Option<String>,
}

async fn list_series(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<i64>,
    Query(query): Query<SeriesQuery>,
) -> Result<Json<Page<SeriesDto>>, ApiError> {
    readable_library(&current, id)?;
    let limit = page_limit(query.limit);
    let by = match query.sort {
        SeriesSort::Title => {
            let after = parse_cursor(query.cursor.as_deref())?;
            // `#` is the start of the list: it stands for all that sorts before A.
            let from = query.from.filter(|from| from != "#");
            if from
                .as_ref()
                .is_some_and(|from| from.chars().count() > MAX_QUERY_CHARS)
            {
                return Err(ApiError::bad_request(format!(
                    "from is longer than {MAX_QUERY_CHARS} characters"
                )));
            }
            let items = in_library(&state, &current, id, move |c, _| {
                c.series_list(
                    id,
                    from.as_deref().map(natural_key).as_deref(),
                    after,
                    limit,
                )
            })
            .await?;
            let next_cursor = cursor_after(&items, limit, |s| s.id.to_string());
            return Ok(Json(Page {
                items: items.into_iter().map(Into::into).collect(),
                next_cursor,
            }));
        }
        SeriesSort::Added => RecentBy::Added,
        SeriesSort::Read => RecentBy::Read,
    };
    if query.from.is_some() {
        return Err(ApiError::bad_request(
            "from needs the series sorted by title",
        ));
    }
    let after: Option<RecentSeriesCursor> = query
        .cursor
        .map(|c| c.parse())
        .transpose()
        .map_err(|_| ApiError::bad_request("cursor is not valid"))?;
    let user = current.user.id;
    let items = in_library(&state, &current, id, move |c, _| {
        c.recent_series(id, user, by, after.as_ref(), limit)
    })
    .await?;
    let next_cursor = cursor_after(&items, limit, |(_, cursor)| cursor.to_string());
    Ok(Json(Page {
        items: items.into_iter().map(|(series, _)| series.into()).collect(),
        next_cursor,
    }))
}

/// The letters a library's series titles start with, to jump to in its list.
async fn series_letters(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<i64>,
) -> Result<Json<Page<String>>, ApiError> {
    let items = in_library(&state, &current, id, move |c, _| c.series_letters(id)).await?;
    Ok(Json(Page {
        items,
        next_cursor: None,
    }))
}

/// A series the user may open; others answer as not found.
pub(crate) async fn readable_series(
    state: &AppState,
    current: &CurrentUser,
    id: i64,
) -> Result<SeriesSummary, ApiError> {
    blocking(state, move |c| c.series(id))
        .await?
        .filter(|s| current.user.can_read(s.library_id))
        .ok_or_else(|| ApiError::series_not_found(id))
}

async fn get_series(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<i64>,
) -> Result<Json<SeriesDto>, ApiError> {
    Ok(Json(readable_series(&state, &current, id).await?.into()))
}

/// A publication in its series, with the reader's place in it.
#[derive(Serialize)]
struct SeriesPublicationDto {
    #[serde(flatten)]
    publication: PublicationDto,
    /// `None` when there's no saved place.
    progress: Option<progress::ProgressDto>,
}

async fn list_series_publications(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<i64>,
    Query(query): Query<SeriesPublicationsQuery>,
) -> Result<Json<Page<SeriesPublicationDto>>, ApiError> {
    readable_series(&state, &current, id).await?;
    let reversed = query.order == ListOrder::Desc;
    let after = parse_cursor(query.cursor.as_deref())?;
    let limit = page_limit(query.limit);
    // Demo places aren't kept; see `progress::save_progress`.
    let reader = (!current.demo).then_some(current.user.id);
    let (items, mut places) = blocking(&state, move |c| {
        let items = c.series_publications(id, after, limit, reversed)?;
        let ids: Vec<i64> = items.iter().map(|p| p.id).collect();
        let places = match reader {
            Some(user_id) => c.progress_in(user_id, &ids)?,
            None => HashMap::new(),
        };
        Ok((items, places))
    })
    .await?;
    let next_cursor = cursor_after(&items, limit, |p| p.id.to_string());
    let items = items
        .into_iter()
        .map(|publication| {
            let progress = places.remove(&publication.id);
            Ok(SeriesPublicationDto {
                publication: publication.into(),
                progress: progress.map(TryInto::try_into).transpose()?,
            })
        })
        .collect::<Result<_, ApiError>>()?;
    Ok(Json(Page { items, next_cursor }))
}

async fn get_publication(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<i64>,
) -> Result<Json<PublicationDetailDto>, ApiError> {
    check_publication(&state, &current, id).await?;
    Ok(Json(publication_detail(&state, id).await?))
}

/// A publication with its metadata and which fields an admin edited.
pub(crate) async fn publication_detail(
    state: &AppState,
    id: i64,
) -> Result<PublicationDetailDto, ApiError> {
    let found = blocking(state, move |c| {
        let edited = c.edited_fields(id)?;
        Ok(c.publication(id)?
            .zip(c.publication_details(id)?)
            .map(|found| (found, edited)))
    })
    .await?;
    let ((publication, details), edited_fields) =
        found.ok_or_else(|| ApiError::publication_not_found(id))?;
    Ok(PublicationDetailDto {
        edited_fields,
        summary: publication.into(),
        contributors: details
            .contributors
            .into_iter()
            .map(|c| ContributorDto {
                name: c.name,
                role: c.role,
            })
            .collect(),
        description: details.summary,
        publisher: details.publisher,
        language: details.language,
        published: details.published,
        reading_direction: details.reading_direction,
    })
}

/// The media type of a publication's file. A FictionBook inside a ZIP is
/// `fb2` too, told apart by its name.
pub(crate) fn file_media_type_at(format: &str, relative_path: &str) -> &'static str {
    let name = relative_path.to_ascii_lowercase();
    if format == "fb2" && (name.ends_with(".zip") || name.ends_with(".fbz")) {
        return "application/x-zip-compressed-fb2";
    }
    file_media_type(format)
}

/// The media type of a publication's file.
pub(crate) fn file_media_type(format: &str) -> &'static str {
    match format {
        "epub" => "application/epub+zip",
        "pdf" => "application/pdf",
        "cbz" => "application/vnd.comicbook+zip",
        "cbt" => "application/x-cbt",
        "cbr" => "application/vnd.comicbook-rar",
        "cb7" => "application/x-cb7",
        "mobi" => "application/x-mobipocket-ebook",
        "azw3" => "application/vnd.amazon.mobi8-ebook",
        "fb2" => "application/x-fictionbook+xml",
        "txt" => "text/plain",
        "markdown" => "text/markdown",
        _ => "application/octet-stream",
    }
}

/// The original file, with byte ranges and conditional requests.
pub(crate) async fn get_file(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<i64>,
    request: Request,
) -> Result<Response, ApiError> {
    check_publication(&state, &current, id).await?;
    if let Some(remote) = blocking(&state, move |c| c.publication_remote(id)).await? {
        if crate::source_libraries::is_extension(&remote) {
            return crate::source_libraries::file(&state, remote).await;
        }
        return crate::remote::file(&state, remote, request.headers()).await;
    }
    let (file, path) = current_file(&state, id).await?;
    let mut response = ServeFile::new(&path)
        .oneshot(request)
        .await
        .map_err(ApiError::internal)?
        .map(Body::new);
    let headers = response.headers_mut();
    // ServeFile guesses from the extension and calls a CBZ a RAR comic, so
    // the type comes from the detected format instead.
    let guessed = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok());
    if guessed.is_some_and(|t| !t.starts_with("multipart/")) {
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static(file_media_type_at(&file.format, &file.relative_path)),
        );
    }
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );
    if let Ok(etag) = HeaderValue::from_str(&format!("\"{}\"", file.hash)) {
        headers.insert(header::ETAG, etag);
    }
    let name = file
        .relative_path
        .rsplit('/')
        .next()
        .unwrap_or(&file.relative_path);
    if let Ok(disposition) = HeaderValue::from_str(&content_disposition(name)) {
        headers.insert(header::CONTENT_DISPOSITION, disposition);
    }
    Ok(response)
}

pub(crate) async fn get_cover(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    check_publication(&state, &current, id).await?;
    let cover = blocking(&state, move |c| c.publication_cover(id))
        .await?
        .ok_or_else(|| ApiError::publication_not_found(id))?;
    let no_cover = || ApiError::not_found(format!("publication {id} has no cover"));
    let cover = cover.ok_or_else(no_cover)?;
    let etag = format!("\"{cover}\"");
    if matches_etag(&headers, &etag) {
        return Ok(not_modified(&etag));
    }
    let path = state.scan.covers_dir.join(format!("{cover}.jpg"));
    let bytes = match tokio::fs::read(&path).await {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // The covers folder was cleared; the next scan of a changed file
            // remakes it, so report it as missing for now.
            return Err(no_cover());
        }
        Err(e) => return Err(ApiError::internal(e)),
    };
    Ok(image_response(bytes, "image/jpeg", &etag))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PageDto {
    index: usize,
    media_type: &'static str,
    /// `None` for an extension's pages, whose size isn't known until fetched.
    size: Option<u64>,
}

async fn list_pages(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<i64>,
) -> Result<Json<Page<PageDto>>, ApiError> {
    check_publication(&state, &current, id).await?;
    if let Some(remote) = blocking(&state, move |c| c.publication_remote(id)).await?
        && crate::source_libraries::is_extension(&remote)
    {
        let types = crate::source_libraries::page_types(&state, remote).await?;
        return Ok(Json(Page {
            items: types
                .into_iter()
                .enumerate()
                .map(|(index, media_type)| PageDto {
                    index,
                    media_type,
                    size: None,
                })
                .collect(),
            next_cursor: None,
        }));
    }
    let pages = blocking(&state, move |c| c.pages(id)).await?;
    Ok(Json(Page {
        items: pages
            .into_iter()
            .enumerate()
            .map(|(index, p)| PageDto {
                index,
                media_type: chek_formats::page_media_type(&p.entry_name),
                size: Some(p.size),
            })
            .collect(),
        next_cursor: None,
    }))
}

/// One comic page, read from its offset in the archive using the page index
/// stored at scan time, or fetched from the library's source.
async fn get_page(
    State(state): State<AppState>,
    current: CurrentUser,
    Path((id, index)): Path<(i64, u32)>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    check_publication(&state, &current, id).await?;
    let remote = blocking(&state, move |c| c.publication_remote(id)).await?;
    // An extension's chapter has no page index until it's first read.
    if let Some(remote) = remote.as_ref()
        && crate::source_libraries::is_extension(remote)
    {
        return crate::source_libraries::get_page(&state, remote.clone(), index).await;
    }
    let page = blocking(&state, move |c| c.page(id, index))
        .await?
        .ok_or_else(|| ApiError::not_found(format!("publication {id} has no page {index}")))?;
    if let Some(remote) = remote {
        return crate::remote::page(&state, remote, page, index, &headers).await;
    }
    let (file, path) = current_file(&state, id).await?;
    let etag = format!("\"{}-{index}\"", file.hash);
    if matches_etag(&headers, &etag) {
        return Ok(not_modified(&etag));
    }

    let media_type = chek_formats::page_media_type(&page.entry_name);
    let entry = page_entry(page);
    let bytes = tokio::task::spawn_blocking(move || chek_formats::read_page(&path, &entry))
        .await
        .map_err(ApiError::internal)?;
    match bytes {
        Ok(bytes) => Ok(image_response(bytes, media_type, &etag)),
        // The file changed between the check and the read.
        Err(chek_formats::FormatError::Truncated) => Err(content_changed(&state, file.library_id)),
        Err(e) => Err(ApiError::internal(e)),
    }
}

/// Fails with not found unless the publication exists in a library the user
/// may read. Publications in other libraries look the same as missing ones.
pub async fn check_publication(
    state: &AppState,
    current: &CurrentUser,
    id: i64,
) -> Result<(), ApiError> {
    match blocking(state, move |c| c.publication_library(id)).await? {
        Some(library_id) if current.user.can_read(library_id) => Ok(()),
        _ => Err(ApiError::publication_not_found(id)),
    }
}

/// Loads a publication's file and checks it is still the file the last scan
/// read. If it changed, a rescan starts and the request gets a conflict, since
/// stored offsets and hashes no longer describe it.
async fn current_file(state: &AppState, id: i64) -> Result<(PublicationFile, PathBuf), ApiError> {
    let file = blocking(state, move |c| c.publication_file(id))
        .await?
        .ok_or_else(|| ApiError::publication_not_found(id))?;
    if !file.available {
        return Err(ApiError {
            status: StatusCode::NOT_FOUND,
            code: "unavailable",
            message: format!(
                "publication {id}'s file is missing from its library folder, or can no longer be read"
            ),
        });
    }
    let path = PathBuf::from(&file.root_path).join(&file.relative_path);
    let stamp = {
        let path = path.clone();
        tokio::task::spawn_blocking(move || chek_library::file_stamp(&path))
            .await
            .map_err(ApiError::internal)?
    };
    match (stamp, file.stamp) {
        (Ok(on_disk), Some(scanned)) if on_disk == scanned => Ok((file, path)),
        _ => Err(content_changed(state, file.library_id)),
    }
}

fn content_changed(state: &AppState, library_id: i64) -> ApiError {
    start_scan(state, library_id);
    ApiError {
        status: StatusCode::CONFLICT,
        code: "content_changed",
        message:
            "the file changed since it was scanned; a rescan has started, so try again shortly"
                .to_owned(),
    }
}

fn page_entry(page: PageRecord) -> PageEntry {
    PageEntry {
        name: page.entry_name,
        data_offset: page.data_offset,
        compressed_size: page.compressed_size,
        size: page.size,
        compression: match page.compression {
            "deflated" => Compression::Deflated,
            "archive" => Compression::Archive,
            _ => Compression::Stored,
        },
    }
}

pub(crate) fn image_response(bytes: Vec<u8>, media_type: &str, etag: &str) -> Response {
    let mut response = Response::new(Body::from(bytes));
    let headers = response.headers_mut();
    if let Ok(media_type) = HeaderValue::from_str(media_type) {
        headers.insert(header::CONTENT_TYPE, media_type);
    }
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=3600"),
    );
    if let Ok(etag) = HeaderValue::from_str(etag) {
        headers.insert(header::ETAG, etag);
    }
    response
}

pub(crate) fn not_modified(etag: &str) -> Response {
    let mut response = StatusCode::NOT_MODIFIED.into_response();
    if let Ok(etag) = HeaderValue::from_str(etag) {
        response.headers_mut().insert(header::ETAG, etag);
    }
    response
}

pub(crate) fn matches_etag(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|tag| tag.trim().trim_start_matches("W/"))
        .any(|tag| tag == etag || tag == "*")
}

/// `attachment` with the file's name, encoded per RFC 6266 so names outside
/// ASCII survive. An extension may choose the name, and clients save the
/// file under it, so only its last path segment is sent.
pub(crate) fn content_disposition(name: &str) -> String {
    let name = match name.rsplit(['/', '\\']).next().unwrap_or_default().trim() {
        "" | "." | ".." => "download",
        name => name,
    };
    let mut encoded = String::with_capacity(name.len());
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&byte) {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    let fallback: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() && c != '"' && c != '\\' || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("attachment; filename=\"{fallback}\"; filename*=UTF-8''{encoded}")
}

/// Scans a folder library or syncs a source library in the background.
pub fn start_scan(state: &AppState, library_id: i64) {
    let state = state.clone();
    tokio::spawn(async move {
        // Extensions run in the server, so their libraries sync here.
        if crate::source_libraries::is_extension_library(&state, library_id).await {
            crate::source_libraries::sync(&state, library_id).await;
            return;
        }
        match chek_library::scan(state.catalog.clone(), library_id, state.scan.clone()).await {
            Ok(_) | Err(chek_library::ScanError::AlreadyScanning(_)) => {}
            Err(e) => error!(library_id, error = %e, "scan failed"),
        }
    });
}

/// Runs a catalog call on a blocking thread, since SQLite calls block.
pub async fn blocking<T, F>(state: &AppState, f: F) -> Result<T, ApiError>
where
    F: FnOnce(&Catalog) -> Result<T, CatalogError> + Send + 'static,
    T: Send + 'static,
{
    let catalog = state.catalog.clone();
    match tokio::task::spawn_blocking(move || f(&catalog)).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(CatalogError::NameTaken(name))) => Err(ApiError {
            status: StatusCode::CONFLICT,
            code: "name_taken",
            message: format!("a user named {name:?} already exists"),
        }),
        Ok(Err(CatalogError::RepositoryExists(url))) => Err(ApiError {
            status: StatusCode::CONFLICT,
            code: "repository_exists",
            message: format!("the repository {url} has already been added"),
        }),
        Ok(Err(e)) => Err(ApiError::internal(e)),
        Err(e) => Err(ApiError::internal(e)),
    }
}

/// An error response: `{ "code": "...", "message": "..." }`.
pub struct ApiError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
}

impl ApiError {
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            code: "bad_request",
            message: message.into(),
        }
    }

    pub fn not_found(message: String) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            code: "not_found",
            message,
        }
    }

    pub fn library_not_found(id: i64) -> Self {
        Self::not_found(format!("library {id} does not exist"))
    }

    pub fn series_not_found(id: i64) -> Self {
        Self::not_found(format!("series {id} does not exist"))
    }

    pub fn publication_not_found(id: i64) -> Self {
        Self::not_found(format!("publication {id} does not exist"))
    }

    pub fn internal(e: impl std::fmt::Display) -> Self {
        error!(error = %e, "request failed");
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            code: "internal",
            message: "the server could not complete the request; see its log".to_owned(),
        }
    }
}

/// A body that isn't the JSON a route takes. Handlers take the rejection
/// rather than let Axum answer with it, so permission is checked first and
/// the answer has the API's shape.
impl From<JsonRejection> for ApiError {
    fn from(rejection: JsonRejection) -> Self {
        Self::bad_request(rejection.body_text())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = serde_json::json!({ "code": self.code, "message": self.message });
        (self.status, Json(body)).into_response()
    }
}
