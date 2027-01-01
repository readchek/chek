//! What syncing a source library from Komga and from Kavita share.

use std::path::Path;

use tracing::warn;

use crate::{ScanError, ScanReport, SourceError, save_cover};

/// The most contributors kept per item, as scans keep from a file.
pub(crate) const MAX_CONTRIBUTORS: usize = 50;

/// Why one item of a source couldn't be recorded.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ItemError {
    #[error(transparent)]
    Source(#[from] SourceError),
    #[error(transparent)]
    Catalog(#[from] chek_catalog::CatalogError),
    #[error("task failed: {0}")]
    Task(#[from] tokio::task::JoinError),
}

/// Counts an item a worker finished. `name` says which one in a failure,
/// such as `Komga book 0A1B`.
pub(crate) fn tally(
    report: &mut ScanReport,
    (name, outcome): (String, Result<(), ItemError>),
) -> Result<(), ScanError> {
    match outcome {
        Ok(()) => report.files_recorded += 1,
        // A catalog failure would fail every later item too.
        Err(ItemError::Catalog(e)) => return Err(e.into()),
        // A crash while handling one item, such as in an image decoder, is
        // that item's failure. Anything else that ends a task ends the sync.
        Err(ItemError::Task(e)) if !e.is_panic() => return Err(e.into()),
        Err(e) => {
            warn!(item = %name, error = %e, "skipping a source's item");
            report.fail(name, e);
        }
    }
    Ok(())
}

/// Makes and saves the cover of the item `name` from the image its source
/// has, as `hash`, and returns the cover's name. A cover that fails is
/// logged and left out; it never fails the item.
pub(crate) async fn save_remote_cover(
    covers_dir: &Path,
    name: &str,
    hash: &str,
    image: Result<Vec<u8>, impl Into<SourceError>>,
) -> Result<Option<String>, tokio::task::JoinError> {
    let image = match image {
        Ok(image) => image,
        Err(e) => {
            warn!(item = name, error = %e.into(), "could not fetch a source's cover");
            return Ok(None);
        }
    };
    let (covers_dir, name, hash) = (covers_dir.to_owned(), name.to_owned(), hash.to_owned());
    tokio::task::spawn_blocking(move || match chek_formats::cover_from_image(&image) {
        Ok(jpeg) => save_cover(&covers_dir, &hash, &jpeg),
        Err(e) => {
            warn!(item = %name, error = %e, "could not make a cover from a source's");
            None
        }
    })
    .await
}

/// Names a version of a source's item: pages are cached against it and its
/// cover is stored under it.
pub(crate) fn item_hash(source: &str, library_id: i64, id: &str, version: &str) -> String {
    blake3::hash(format!("{source}\n{library_id}\n{id}\n{version}").as_bytes()).to_hex()[..32]
        .to_owned()
}

/// Whether a format is read page by page. Books and PDFs are served whole.
pub(crate) fn is_comic(format: &str) -> bool {
    matches!(format, "cbz" | "cbr" | "cb7" | "cbt")
}

/// Trims a field and cuts it to `max` characters; blank is `None`.
pub(crate) fn text(value: &str, max: usize) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.chars().take(max).collect())
}

/// Whether `s` is written as `YYYY-MM-DD`.
pub(crate) fn is_date(s: &str) -> bool {
    s.len() == 10
        && s.bytes().enumerate().all(|(i, c)| {
            if i == 4 || i == 7 {
                c == b'-'
            } else {
                c.is_ascii_digit()
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_crash_on_one_item_is_that_items_failure() {
        let crashed = tokio::task::spawn_blocking(|| panic!("decoder bug"))
            .await
            .unwrap_err();
        let mut report = ScanReport::default();
        tally(
            &mut report,
            ("Komga book b1".to_owned(), Err(ItemError::Task(crashed))),
        )
        .expect("the sync goes on");
        assert_eq!(report.files_recorded, 0);
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.failures[0].path, "Komga book b1");
    }
}
