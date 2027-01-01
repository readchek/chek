//! What syncing a source library from Komga and from Kavita share.

use std::path::Path;
use std::sync::Arc;

use chek_catalog::{Catalog, SourcePlace};
use serde_json::{Value, json};
use tracing::{info, warn};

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

/// Saves the places the source's account is at for `reader`, in the items they
/// have only read there. A place that can't be saved never fails the sync.
pub(crate) async fn take_places(
    catalog: &Arc<Catalog>,
    library_id: i64,
    reader: i64,
    source: &'static str,
    places: Vec<SourcePlace>,
) -> Result<(), tokio::task::JoinError> {
    let catalog = catalog.clone();
    let taken = tokio::task::spawn_blocking(move || {
        catalog.take_source_places(library_id, reader, source, &places)
    })
    .await?;
    match taken {
        Ok(0) => {}
        Ok(places) => info!(library_id, places, source, "took reading places"),
        Err(e) => warn!(library_id, error = %e, source, "couldn't take reading places"),
    }
    Ok(())
}

/// The locator Chek's readers save for a page of a comic or PDF, or for the
/// end of any book. `page` counts from one. `None` for a page in a book that
/// has no pages of its own.
pub(crate) fn page_locator(format: &str, page: u32, pages: u32, finished: bool) -> Option<Value> {
    let paged = is_comic(format) || format == "pdf";
    if finished {
        let mut locations = json!({ "totalProgression": 1 });
        if paged && pages > 0 {
            locations["position"] = pages.into();
        }
        return Some(json!({ "href": "end", "type": "text/plain", "locations": locations }));
    }
    if !paged || page == 0 || page > pages {
        return None;
    }
    let along = f64::from(page - 1) / f64::from(pages);
    Some(if format == "pdf" {
        json!({
            "href": "publication.pdf",
            "type": "application/pdf",
            "locations": {
                "fragments": [format!("page={page}")],
                "position": page,
                "progression": along,
                "totalProgression": along,
            },
        })
    } else {
        json!({
            "href": format!("pages/{page}"),
            "type": "image/jpeg",
            "locations": { "position": page, "progression": 0, "totalProgression": along },
        })
    })
}

/// A source's UTC time to the second, as the catalog writes times.
pub(crate) fn read_at(time: &str) -> Option<String> {
    let (date, rest) = time.split_once('T')?;
    let clock = rest.get(..8)?;
    let is_clock = clock.bytes().enumerate().all(|(i, c)| {
        if i == 2 || i == 5 {
            c == b':'
        } else {
            c.is_ascii_digit()
        }
    });
    (is_date(date) && is_clock && !date.starts_with("0001")).then(|| format!("{date}T{clock}Z"))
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
