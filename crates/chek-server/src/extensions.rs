//! Extension repositories and the extensions they offer.
//!
//! Repositories without an owner make up the admin's allow list, which
//! everyone sees. When an admin allows any repository, users may also add
//! their own, which only they see; turning the switch off again leaves
//! those in place but unusable.

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use chek_catalog::{CatalogError, ExtensionRepository, Role};
use chek_sources::repository::{self, Challenge, Credentials, Index, Reach, RepositoryError};
use serde::{Deserialize, Serialize};

use crate::api::{ApiError, AppState, blocking};
use crate::auth::CurrentUser;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryDto {
    id: i64,
    url: String,
    name: Option<String>,
    /// On the admin's allow list rather than added by the user.
    allow_listed: bool,
    /// Whether its extensions can be installed and run. A user's own
    /// repository isn't while the admin allows only the allow list.
    usable: bool,
    /// Whether credentials are stored for it. They're never returned.
    has_credentials: bool,
    extension_count: usize,
    fetched_at: Option<String>,
    fetch_error: Option<String>,
    created_at: String,
}

impl RepositoryDto {
    fn new(repository: ExtensionRepository, allow_any: bool) -> Self {
        let extension_count = parsed_index(&repository).map_or(0, |i| i.extensions.len());
        Self {
            id: repository.id,
            allow_listed: repository.owner_id.is_none(),
            usable: repository.owner_id.is_none() || allow_any,
            has_credentials: repository.credentials.is_some(),
            url: repository.url,
            name: repository.name,
            extension_count,
            fetched_at: repository.fetched_at,
            fetch_error: repository.fetch_error,
            created_at: repository.created_at,
        }
    }
}

#[derive(Serialize)]
pub struct RepositoryList {
    items: Vec<RepositoryDto>,
}

/// An extension a usable repository offers.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionDto {
    repository_id: i64,
    id: String,
    name: String,
    version: String,
    sites: Vec<String>,
    languages: Vec<String>,
    capabilities: Vec<String>,
    /// What its chapters come in, `images`, `epub` or `pdf`.
    formats: Vec<String>,
    /// The orders its readers' comments come in, when it gives comments and
    /// the admin turned them on for its repository.
    #[serde(skip_serializing_if = "Option::is_none")]
    comments: Option<Vec<String>>,
    /// The version the user installed from this repository, if any.
    installed_version: Option<String>,
    /// The oldest Chek release that runs this build, when the repository
    /// says.
    #[serde(skip_serializing_if = "Option::is_none")]
    min_server: Option<String>,
    /// False when every build the repository lists needs a newer server.
    /// `minServer` is then the oldest release that runs one of them.
    supported: bool,
}

#[derive(Serialize)]
pub struct ExtensionList {
    items: Vec<ExtensionDto>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsDto {
    allow_any_repository: bool,
    extension_comments: bool,
}

/// Settings to change; the ones left out keep their value.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SettingsChanges {
    allow_any_repository: Option<bool>,
    extension_comments: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewRepository {
    url: String,
    credentials: Option<Credentials>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepositoryChanges {
    /// New credentials, or `null` to remove them.
    credentials: Option<Credentials>,
}

pub async fn list_repositories(
    State(state): State<AppState>,
    current: CurrentUser,
) -> Result<Json<RepositoryList>, ApiError> {
    let user_id = current.user.id;
    let (repositories, allow_any) = blocking(&state, move |c| {
        Ok((
            c.extension_repositories(user_id)?,
            c.allow_any_repository()?,
        ))
    })
    .await?;
    Ok(Json(RepositoryList {
        items: repositories
            .into_iter()
            .map(|r| RepositoryDto::new(r, allow_any))
            .collect(),
    }))
}

/// Admins add to the allow list. Other users add a repository of their own,
/// which needs the admin to allow any repository.
pub async fn add_repository(
    State(state): State<AppState>,
    current: CurrentUser,
    body: Result<Json<NewRepository>, JsonRejection>,
) -> Result<(StatusCode, Json<RepositoryDto>), ApiError> {
    current.refuse_demo()?;
    let Json(body) = body.map_err(|e| ApiError::bad_request(e.body_text()))?;
    let url = repository::repository_url(&body.url).map_err(repository_error)?;
    let owner_id = (current.user.role != Role::Admin).then_some(current.user.id);
    let allow_any = blocking(&state, |c| c.allow_any_repository()).await?;
    if owner_id.is_some() && !allow_any {
        return Err(ApiError {
            status: StatusCode::FORBIDDEN,
            code: "repository_not_allowed",
            message: "only an admin can add repositories while just the allow list is allowed"
                .to_owned(),
        });
    }
    // The allow list's repositories are already everyone's, so a reader
    // adding one again would only see it twice.
    let wanted = url.clone();
    let user_id = current.user.id;
    blocking(&state, move |c| {
        let taken = c
            .extension_repositories(user_id)?
            .into_iter()
            .any(|r| r.url == wanted && (r.owner_id.is_none() || r.owner_id == owner_id));
        if taken {
            return Err(CatalogError::RepositoryExists(wanted));
        }
        Ok(())
    })
    .await?;
    let credentials = checked(body.credentials)?;
    let index = fetch(url.clone(), credentials.clone(), reach(owner_id)).await?;
    let stored = serde_json::to_string(&index).map_err(ApiError::internal)?;
    let credentials = stored_credentials(credentials.as_ref())?;
    let repository = blocking(&state, move |c| {
        c.add_extension_repository(
            &url,
            owner_id,
            index.name.as_deref(),
            &stored,
            credentials.as_deref(),
        )
    })
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(RepositoryDto::new(repository, allow_any)),
    ))
}

pub async fn delete_repository(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    current.refuse_demo()?;
    let repository = visible_repository(&state, &current, id).await?;
    if repository.owner_id.is_none() {
        current.require_admin()?;
    }
    // Removing the repository removes every install from it.
    let unused = blocking(&state, move |c| {
        let digests = c.repository_digests(id)?;
        c.delete_extension_repository(id)?;
        c.unused_digests(&digests)
    })
    .await?;
    for digest in unused {
        crate::installs::remove_file(&state, digest).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Replaces or removes a repository's credentials. The index is fetched
/// with the new ones first, so credentials that don't work are refused.
pub async fn update_repository(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<i64>,
    body: Result<Json<RepositoryChanges>, JsonRejection>,
) -> Result<Json<RepositoryDto>, ApiError> {
    current.refuse_demo()?;
    let Json(body) = body.map_err(|e| ApiError::bad_request(e.body_text()))?;
    let repository = visible_repository(&state, &current, id).await?;
    if repository.owner_id.is_none() {
        current.require_admin()?;
    }
    let credentials = checked(body.credentials)?;
    let index = fetch(
        repository.url,
        credentials.clone(),
        reach(repository.owner_id),
    )
    .await?;
    let stored = serde_json::to_string(&index).map_err(ApiError::internal)?;
    let credentials = stored_credentials(credentials.as_ref())?;
    let (repository, allow_any) = blocking(&state, move |c| {
        Ok((
            c.set_repository_credentials(
                id,
                credentials.as_deref(),
                index.name.as_deref(),
                &stored,
            )?,
            c.allow_any_repository()?,
        ))
    })
    .await?;
    let repository = repository.ok_or_else(|| repository_not_found(id))?;
    Ok(Json(RepositoryDto::new(repository, allow_any)))
}

/// Fetches the repository's index again. A failed fetch is recorded on the
/// repository, which keeps its last good index, rather than failing the
/// request.
pub async fn refresh_repository(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<i64>,
) -> Result<Json<RepositoryDto>, ApiError> {
    // Each call makes the server fetch from another site.
    current.refuse_demo()?;
    let repository = visible_repository(&state, &current, id).await?;
    let repository = refresh(&state, repository)
        .await?
        .ok_or_else(|| repository_not_found(id))?;
    let allow_any = blocking(&state, |c| c.allow_any_repository()).await?;
    Ok(Json(RepositoryDto::new(repository, allow_any)))
}

/// Reads a repository's index again and records the result, or why it
/// failed. None when the repository was removed meanwhile.
pub(crate) async fn refresh(
    state: &AppState,
    repository: ExtensionRepository,
) -> Result<Option<ExtensionRepository>, ApiError> {
    let id = repository.id;
    let credentials = credentials(&repository)?;
    let fetched = match fetch(repository.url, credentials, reach(repository.owner_id)).await {
        Ok(index) => Ok((
            index.name.clone(),
            serde_json::to_string(&index).map_err(ApiError::internal)?,
        )),
        Err(e) => Err(e.message),
    };
    blocking(state, move |c| {
        let fetched = match &fetched {
            Ok((name, index)) => Ok((name.as_deref(), index.as_str())),
            Err(error) => Err(error.as_str()),
        };
        c.record_repository_fetch(id, fetched)
    })
    .await
}

/// How often every repository's index is read again, so new versions show
/// up as updates without anyone refreshing by hand.
pub const REFRESH_EVERY: std::time::Duration = std::time::Duration::from_secs(6 * 60 * 60);

/// Whether the background refresh reads `repository` on this pass. Users'
/// own repositories can't be used while only the allow list is allowed, so
/// they aren't read either. The pass at start reads only repositories never
/// read before: the one a new server starts with comes from a migration,
/// not from someone adding it, so nothing else reads its index, and a new
/// server would offer no extensions until the first interval passed.
fn due(repository: &ExtensionRepository, allow_any: bool, at_start: bool) -> bool {
    (allow_any || repository.owner_id.is_none()) && (!at_start || repository.fetched_at.is_none())
}

/// Reads every repository's index again each `interval`, one at a time,
/// and at start the ones never read. Each pass also fetches installed
/// extensions' files that are missing.
pub fn refresh_repositories_every(state: AppState, interval: std::time::Duration) {
    tokio::spawn(async move {
        let mut ticks = tokio::time::interval(interval);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut at_start = true;
        loop {
            // The first tick is immediate.
            ticks.tick().await;
            let listed = blocking(&state, |c| {
                Ok((c.all_extension_repositories()?, c.allow_any_repository()?))
            })
            .await;
            let repositories = match listed {
                Ok((repositories, allow_any)) => repositories
                    .into_iter()
                    .filter(|r| due(r, allow_any, at_start))
                    .collect::<Vec<_>>(),
                Err(e) => {
                    tracing::error!(error = %e.message, "couldn't list extension repositories to refresh");
                    continue;
                }
            };
            at_start = false;
            for repository in repositories {
                let url = repository.url.clone();
                // A failed read is recorded on the repository, which keeps its
                // last good index; only a failure to record it is logged.
                if let Err(e) = refresh(&state, repository).await {
                    tracing::warn!(%url, error = %e.message, "couldn't refresh an extension repository");
                }
            }
            crate::restore::restore_missing(&state).await;
        }
    });
}

/// Every extension offered by the repositories the user may install from.
pub async fn list_extensions(
    State(state): State<AppState>,
    current: CurrentUser,
) -> Result<Json<ExtensionList>, ApiError> {
    let user_id = current.user.id;
    let (repositories, allow_any, installs, comments_on) = blocking(&state, move |c| {
        Ok((
            c.extension_repositories(user_id)?,
            c.allow_any_repository()?,
            c.extension_installs(user_id)?,
            c.extension_comments()?,
        ))
    })
    .await?;
    let installs = &installs;
    let items = repositories
        .iter()
        .filter(|r| r.owner_id.is_none() || allow_any)
        .filter_map(|r| Some((r.id, r.owner_id.is_none(), parsed_index(r)?)))
        .flat_map(|(repository_id, server_wide, index)| {
            index.extensions.into_iter().map(move |listed| {
                // Shown as the newest build this server runs, or, when it
                // runs none, as the newest build with what it would take.
                let (e, supported, min_server) = match listed.build_for_server() {
                    Some(build) => {
                        let build = build.clone();
                        let min_server = build.min_server.clone();
                        (build, true, min_server)
                    }
                    None => {
                        let min_server = listed.oldest_min_server().map(str::to_owned);
                        (listed, false, min_server)
                    }
                };
                ExtensionDto {
                    min_server,
                    supported,
                    repository_id,
                    comments: e.comments.filter(|_| comments_on && server_wide),
                    installed_version: installs
                        .iter()
                        .find(|i| i.extension_id == e.id && i.repository_id == repository_id)
                        .map(|i| i.version.clone()),
                    id: e.id,
                    name: e.name,
                    version: e.version,
                    sites: e.sites,
                    languages: e.languages,
                    capabilities: e.capabilities,
                    // An index that lists no formats predates them, when every
                    // source read images.
                    formats: if e.formats.is_empty() {
                        vec!["images".to_owned()]
                    } else {
                        e.formats
                    },
                }
            })
        })
        .collect();
    Ok(Json(ExtensionList { items }))
}

pub async fn get_settings(
    State(state): State<AppState>,
    _current: CurrentUser,
) -> Result<Json<SettingsDto>, ApiError> {
    Ok(Json(settings(&state).await?))
}

async fn settings(state: &AppState) -> Result<SettingsDto, ApiError> {
    blocking(state, |c| {
        Ok(SettingsDto {
            allow_any_repository: c.allow_any_repository()?,
            extension_comments: c.extension_comments()?,
        })
    })
    .await
}

pub async fn update_settings(
    State(state): State<AppState>,
    current: CurrentUser,
    body: Result<Json<SettingsChanges>, JsonRejection>,
) -> Result<Json<SettingsDto>, ApiError> {
    current.require_admin()?;
    let Json(body) = body.map_err(|e| ApiError::bad_request(e.body_text()))?;
    blocking(&state, move |c| {
        if let Some(allow) = body.allow_any_repository {
            c.set_allow_any_repository(allow)?;
        }
        if let Some(on) = body.extension_comments {
            c.set_extension_comments(on)?;
        }
        Ok(())
    })
    .await?;
    Ok(Json(settings(&state).await?))
}

/// A repository on the allow list or one the user added; others answer as
/// not found.
pub(crate) async fn visible_repository(
    state: &AppState,
    current: &CurrentUser,
    id: i64,
) -> Result<ExtensionRepository, ApiError> {
    let user_id = current.user.id;
    blocking(state, move |c| c.extension_repository(id))
        .await?
        .filter(|r| r.owner_id.is_none_or(|owner| owner == user_id))
        .ok_or_else(|| repository_not_found(id))
}

/// The repository's stored index. It was checked when fetched, so one that
/// no longer reads is treated as empty.
pub(crate) fn parsed_index(repository: &ExtensionRepository) -> Option<Index> {
    repository::parse_index(repository.index.as_deref()?.as_bytes()).ok()
}

/// The repository's stored credentials.
pub(crate) fn credentials(
    repository: &ExtensionRepository,
) -> Result<Option<Credentials>, ApiError> {
    repository
        .credentials
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .map_err(ApiError::internal)
}

fn checked(credentials: Option<Credentials>) -> Result<Option<Credentials>, ApiError> {
    if let Some(credentials) = &credentials {
        credentials.check().map_err(repository_error)?;
    }
    Ok(credentials)
}

fn stored_credentials(credentials: Option<&Credentials>) -> Result<Option<String>, ApiError> {
    credentials
        .map(serde_json::to_string)
        .transpose()
        .map_err(ApiError::internal)
}

async fn fetch(
    url: String,
    credentials: Option<Credentials>,
    reach: Reach,
) -> Result<Index, ApiError> {
    tokio::task::spawn_blocking(move || repository::fetch_index(&url, credentials.as_ref(), reach))
        .await
        .map_err(ApiError::internal)?
        .map_err(repository_error)
}

/// Server-wide repositories, which only an admin adds, may be on the
/// server's own network. A user's own repository may not.
pub(crate) fn reach(owner_id: Option<i64>) -> Reach {
    if owner_id.is_some() {
        Reach::Public
    } else {
        Reach::Any
    }
}

pub(crate) fn repository_error(error: RepositoryError) -> ApiError {
    let (status, code) = match error {
        // 422 rather than 401, which clients take to mean their own session
        // with Chek ended. The code says what to ask for.
        RepositoryError::Unauthorized { signed: true, .. } => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "repository_credentials_refused",
        ),
        RepositoryError::Unauthorized { challenge, .. } => (
            StatusCode::UNPROCESSABLE_ENTITY,
            match challenge {
                Challenge::Bearer => "repository_needs_token",
                Challenge::Basic => "repository_needs_password",
                Challenge::Other => "repository_needs_credentials",
            },
        ),
        RepositoryError::NotHttps(_) | RepositoryError::Credentials(_) => {
            (StatusCode::BAD_REQUEST, "bad_request")
        }
        RepositoryError::Fetch(_) | RepositoryError::Invalid(_) => {
            (StatusCode::BAD_GATEWAY, "repository_unreadable")
        }
    };
    ApiError {
        status,
        code,
        message: error.to_string(),
    }
}

fn repository_not_found(id: i64) -> ApiError {
    ApiError::not_found(format!("extension repository {id} does not exist"))
}

#[cfg(test)]
mod refresh_tests {
    use super::*;

    fn repository(owner_id: Option<i64>, fetched_at: Option<&str>) -> ExtensionRepository {
        ExtensionRepository {
            id: 1,
            url: "https://chek.page/extensions/index.json".to_owned(),
            owner_id,
            name: None,
            index: None,
            fetched_at: fetched_at.map(str::to_owned),
            fetch_error: None,
            created_at: "2026-01-01T00:00:00Z".to_owned(),
            credentials: None,
        }
    }

    /// The repository a new server starts with was never read, so the
    /// pass at start reads it, and leaves alone what was read before.
    #[test]
    fn the_pass_at_start_reads_only_repositories_never_read() {
        assert!(due(&repository(None, None), false, true));
        assert!(!due(
            &repository(None, Some("2026-01-01T00:00:00Z")),
            false,
            true
        ));
        assert!(due(
            &repository(None, Some("2026-01-01T00:00:00Z")),
            false,
            false
        ));
    }

    /// A user's own repository is read only while the admin allows them.
    #[test]
    fn own_repositories_are_read_only_when_allowed() {
        assert!(!due(&repository(Some(7), None), false, true));
        assert!(!due(&repository(Some(7), None), false, false));
        assert!(due(&repository(Some(7), None), true, true));
    }
}
