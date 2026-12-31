//! Puts back installed extensions' files that are missing from the data
//! folder, such as after restoring a backup of only the database.
//!
//! The install names its component by digest, so the same build is fetched
//! again from the repository it came from, with the checks of a normal
//! install. A newer version is never swapped in, since it may reach other
//! sites; installing the extension again does that. Files are looked for at
//! start, with each refresh of the repositories, and when one is needed.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use chek_catalog::{ExtensionInstall, ExtensionRepository};
use chek_sources::Source;
use chek_sources::repository::IndexEntry;

use crate::api::{ApiError, AppState, blocking};
use crate::browse::load_error;
use crate::extensions::{parsed_index, refresh};
use crate::installs::{download, remove_file};

/// How long a failed download is answered from memory, so a page of covers
/// doesn't ask a repository that's down once for each.
const RETRY_AFTER: Duration = Duration::from_secs(30);

/// The files being fetched again, by digest and repository. The repository
/// counts because another one may still have the file, and because why one
/// failed is only for its own users.
#[derive(Default)]
pub struct Restores(Mutex<HashMap<(String, i64), Arc<Attempt>>>);

/// Held while fetching, so requests that need the same file share one
/// download, and keeps why the last one failed.
type Attempt = tokio::sync::Mutex<Option<(Instant, String)>>;

/// Loads an installed extension, first fetching its file again if it's
/// missing. The caller has checked that the repository may be used.
pub(crate) async fn load(
    state: &AppState,
    install: &ExtensionInstall,
    repository: ExtensionRepository,
) -> Result<Arc<Source>, ApiError> {
    match source(state, install).await? {
        Err(chek_sources::Error::Missing) => {
            restore(state, install, repository).await?;
            match source(state, install).await? {
                // Uninstalled while it was being fetched.
                Err(chek_sources::Error::Missing) => {
                    Err(missing(install, "it was uninstalled meanwhile"))
                }
                loaded => loaded.map_err(load_error),
            }
        }
        loaded => loaded.map_err(load_error),
    }
}

async fn source(
    state: &AppState,
    install: &ExtensionInstall,
) -> Result<Result<Arc<Source>, chek_sources::Error>, ApiError> {
    let extensions = Arc::clone(&state.extensions);
    let digest = install.sha256.clone();
    let user_id = install.user_id;
    tokio::task::spawn_blocking(move || extensions.source(&digest, user_id))
        .await
        .map_err(ApiError::internal)
}

/// Fetches every missing file whose repository may be used. Failures are
/// logged, and tried again when the extension is used.
pub(crate) async fn restore_missing(state: &AppState) {
    let extensions = Arc::clone(&state.extensions);
    let missing = blocking(state, move |c| {
        let allow_any = c.allow_any_repository()?;
        let mut seen = HashSet::new();
        let mut missing = Vec::new();
        for install in c.all_extension_installs()? {
            if !seen.insert((install.sha256.clone(), install.repository_id))
                || extensions.is_whole(&install.sha256)
            {
                continue;
            }
            if let Some(repository) = c.extension_repository(install.repository_id)?
                && (repository.owner_id.is_none() || allow_any)
            {
                missing.push((install, repository));
            }
        }
        Ok(missing)
    })
    .await;
    match missing {
        Ok(missing) => {
            for (install, repository) in missing {
                // Logged where it fails.
                let _ = restore(state, &install, repository).await;
            }
        }
        Err(e) => {
            tracing::error!(error = %e.message, "couldn't look for missing extension files");
        }
    }
}

async fn restore(
    state: &AppState,
    install: &ExtensionInstall,
    repository: ExtensionRepository,
) -> Result<(), ApiError> {
    let key = (install.sha256.clone(), repository.id);
    let attempt = Arc::clone(
        state
            .restores
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(key)
            .or_default(),
    );
    let mut failed = attempt.lock().await;
    let extensions = Arc::clone(&state.extensions);
    let digest = install.sha256.clone();
    if tokio::task::spawn_blocking(move || extensions.is_whole(&digest))
        .await
        .map_err(ApiError::internal)?
    {
        return Ok(());
    }
    if let Some((at, reason)) = failed.as_ref()
        && at.elapsed() < RETRY_AFTER
    {
        return Err(missing(install, reason));
    }
    match fetch_again(state, install, repository).await {
        Ok(()) => {
            tracing::info!(
                extension = install.extension_id,
                version = install.version,
                "downloaded an extension's missing file again"
            );
            *failed = None;
            // It may have been uninstalled during the download, and nothing
            // else would delete the file then.
            let digest = install.sha256.clone();
            for unused in blocking(state, move |c| c.unused_digests(&[digest])).await? {
                remove_file(state, unused).await;
            }
            Ok(())
        }
        Err(reason) => {
            tracing::warn!(
                extension = install.extension_id,
                version = install.version,
                error = %reason,
                "an extension's file is missing and couldn't be downloaded again"
            );
            let error = missing(install, &reason);
            *failed = Some((Instant::now(), reason));
            Err(error)
        }
    }
}

/// Fails with why the file couldn't be fetched.
async fn fetch_again(
    state: &AppState,
    install: &ExtensionInstall,
    repository: ExtensionRepository,
) -> Result<(), String> {
    // The stored index may be as old as the backup, so it's read again. A
    // build the repository has since dropped from its index may still be
    // where the old one said, and its digest says it's the same.
    let before = listed(&repository, &install.sha256);
    let repository = refresh(state, repository)
        .await
        .map_err(|e| e.message)?
        .ok_or("its repository was removed")?;
    let now = listed(&repository, &install.sha256);
    let dropped = now.is_none() && repository.fetch_error.is_none();
    let fetched = match now.or(before) {
        Some(entry) => download(state, &repository, entry)
            .await
            .map(|_| ())
            .map_err(|e| e.message),
        None => Err(repository.fetch_error.unwrap_or_default()),
    };
    fetched.map_err(|reason| {
        if dropped {
            "its repository no longer lists this version".to_owned()
        } else {
            reason
        }
    })
}

/// The build with this digest in the repository's stored index.
fn listed(repository: &ExtensionRepository, digest: &str) -> Option<IndexEntry> {
    parsed_index(repository)?
        .extensions
        .into_iter()
        .flat_map(|mut entry| {
            let previous = std::mem::take(&mut entry.previous);
            std::iter::once(entry).chain(previous)
        })
        .find(|build| build.sha256 == digest)
}

fn missing(install: &ExtensionInstall, reason: &str) -> ApiError {
    ApiError {
        status: StatusCode::BAD_GATEWAY,
        code: "extension_missing",
        message: format!(
            "the file of {} {} is missing from this server and couldn't be downloaded again: {reason}; install the extension again to put it back",
            install.name, install.version
        ),
    }
}
