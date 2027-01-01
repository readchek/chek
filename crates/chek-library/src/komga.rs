//! Syncing a Komga source library: Komga's series and books are recorded in
//! the catalog, and pages and files stay on Komga, served through it.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use chek_catalog::{
    Catalog, ContributorRecord, PageRecord, PublicationDetails, RemoteItem, SourcePlace,
};
use chek_formats::{MAX_FIELD_CHARS, MAX_SUMMARY_CHARS, Role};
use chek_komga::{Book, Komga, ReadProgress, Series};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tracing::debug;

use crate::remote::{self, ItemError, MAX_CONTRIBUTORS, is_date, tally, text};
use crate::{ScanError, ScanOptions, ScanReport, SourceError};

/// The device a place taken from Komga is saved as.
const SOURCE: &str = "Komga";
const MAX_HREF_BYTES: usize = 4096;

pub(crate) async fn sync(
    catalog: Arc<Catalog>,
    library_id: i64,
    komga: Komga,
    reader: Option<i64>,
    options: ScanOptions,
) -> Result<ScanReport, ScanError> {
    let series: HashMap<String, Series> = komga
        .series()
        .await?
        .into_iter()
        .map(|s| (s.id.clone(), s))
        .collect();
    let books = komga.books().await?;
    let recorded = {
        let catalog = catalog.clone();
        tokio::task::spawn_blocking(move || catalog.remote_versions(library_id)).await??
    };

    let mut report = ScanReport::default();
    let mut seen = HashSet::with_capacity(books.len());
    let permits = Arc::new(Semaphore::new(options.workers.max(1)));
    let covers_dir = Arc::new(options.covers_dir);
    let mut read = Vec::new();
    let mut tasks = JoinSet::new();
    for book in books {
        let Some(format) = format_of(&book.media.media_type) else {
            debug!(book = %book.id, media_type = %book.media.media_type, "skipping Komga book in a format Chek doesn't serve");
            continue;
        };
        report.files_seen += 1;
        seen.insert(book.id.clone());
        if let Some(progress) = &book.read_progress {
            read.push((
                book.id.clone(),
                format,
                book.media.pages_count,
                progress.clone(),
            ));
        }
        let series = series.get(&book.series_id);
        let version = version_of(&book, series);
        if recorded.get(&book.id) == Some(&version) {
            report.files_unchanged += 1;
            continue;
        }
        let permit = permits
            .clone()
            .acquire_owned()
            .await
            .expect("semaphore is never closed");
        let series = series.cloned();
        let catalog = catalog.clone();
        let komga = komga.clone();
        let covers_dir = covers_dir.clone();
        tasks.spawn(async move {
            let _permit = permit;
            let name = format!("Komga book {}", book.id);
            let outcome = record_book(
                &catalog,
                library_id,
                &komga,
                &covers_dir,
                &name,
                book,
                series,
                format,
                version,
            )
            .await;
            (name, outcome)
        });
        while let Some(done) = tasks.try_join_next() {
            tally(&mut report, done?)?;
        }
    }
    while let Some(done) = tasks.join_next().await {
        tally(&mut report, done?)?;
    }

    {
        let catalog = catalog.clone();
        tokio::task::spawn_blocking(move || catalog.set_remote_availability(library_id, &seen))
            .await??;
    }
    if let Some(reader) = reader {
        take_places(&catalog, library_id, reader, &komga, read).await?;
    }
    Ok(report)
}

/// Saves where the Komga account is in the books `reader` has read only
/// there, so a book begun or finished in Komga isn't unread in Chek.
async fn take_places(
    catalog: &Arc<Catalog>,
    library_id: i64,
    reader: i64,
    komga: &Komga,
    read: Vec<(String, &'static str, u32, ReadProgress)>,
) -> Result<(), ScanError> {
    let following = {
        let catalog = catalog.clone();
        tokio::task::spawn_blocking(move || catalog.following_source(library_id, reader, SOURCE))
            .await??
    };
    let mut places = Vec::new();
    for (remote_id, format, pages, progress) in read {
        let (Some(taken), Some(read_at)) = (
            following.get(&remote_id),
            remote::read_at(&progress.read_date),
        ) else {
            continue;
        };
        if taken.as_ref().is_some_and(|taken| *taken >= read_at) {
            continue;
        }
        let locator = if format == "epub" && !progress.completed {
            match komga.progression(&remote_id).await {
                Ok(locator) => locator.as_ref().and_then(book_locator),
                Err(e) => {
                    debug!(book = %remote_id, error = %e, "couldn't read a place from Komga");
                    None
                }
            }
        } else {
            remote::page_locator(format, progress.page, pages, progress.completed)
        };
        if let Some(locator) = locator {
            places.push(SourcePlace {
                remote_id,
                locator: locator.to_string(),
                read_at,
            });
        }
    }
    remote::take_places(catalog, library_id, reader, SOURCE, places).await?;
    Ok(())
}

/// The parts of Komga's locator that name a place in an EPUB. `None` when it
/// names none, as when Komga's own reader marked the book.
fn book_locator(komga: &Value) -> Option<Value> {
    let href = komga["href"].as_str().filter(|href| !href.is_empty())?;
    let media_type = komga["type"].as_str().unwrap_or("application/xhtml+xml");
    let mut locations = serde_json::Map::new();
    for name in ["progression", "totalProgression"] {
        if let Some(along) = komga["locations"][name].as_f64()
            && (0.0..=1.0).contains(&along)
        {
            locations.insert(name.to_owned(), along.into());
        }
    }
    (href.len() <= MAX_HREF_BYTES)
        .then(|| json!({ "href": href, "type": media_type, "locations": locations }))
}

#[allow(clippy::too_many_arguments)]
async fn record_book(
    catalog: &Arc<Catalog>,
    library_id: i64,
    komga: &Komga,
    covers_dir: &Path,
    name: &str,
    book: Book,
    series: Option<Series>,
    format: &'static str,
    version: String,
) -> Result<(), ItemError> {
    let pages = if remote::is_comic(format) {
        komga
            .pages(&book.id)
            .await
            .map_err(SourceError::from)?
            .into_iter()
            .map(|page| PageRecord {
                entry_name: page.file_name,
                data_offset: 0,
                compressed_size: 0,
                size: page.size_bytes.unwrap_or(0),
                compression: "remote",
            })
            .collect()
    } else {
        Vec::new()
    };

    let hash = remote::item_hash("komga", library_id, &book.id, &version);
    let thumbnail = komga.thumbnail(&book.id).await;
    let cover = remote::save_remote_cover(covers_dir, name, &hash, thumbnail).await?;
    let item = item_for(book, series, format, version, hash, pages, cover);
    let catalog = catalog.clone();
    tokio::task::spawn_blocking(move || catalog.record_remote(library_id, &item)).await??;
    Ok(())
}

fn item_for(
    book: Book,
    series: Option<Series>,
    format: &'static str,
    version: String,
    hash: String,
    pages: Vec<PageRecord>,
    cover: Option<String>,
) -> RemoteItem {
    let metadata = book.metadata;
    let series_title = series
        .as_ref()
        .and_then(|s| text(&s.metadata.title, MAX_FIELD_CHARS))
        .unwrap_or_else(|| book.series_title.clone());
    let series_sort = series
        .as_ref()
        .and_then(|s| text(&s.metadata.title_sort, MAX_FIELD_CHARS))
        .unwrap_or_else(|| series_title.clone());
    let title = text(&metadata.title, MAX_FIELD_CHARS).unwrap_or_else(|| book.name.clone());
    let number_label = text(&metadata.number, MAX_FIELD_CHARS);
    let sort_number = metadata.number_sort.filter(|n| n.is_finite()).or_else(|| {
        number_label
            .as_deref()
            .and_then(chek_formats::leading_number)
    });
    let series_metadata = series.map(|s| s.metadata);
    let series_reading_direction = series_metadata
        .as_ref()
        .and_then(|m| direction_of(&m.reading_direction));
    let details = PublicationDetails {
        summary: text(&metadata.summary, MAX_SUMMARY_CHARS),
        publisher: series_metadata
            .as_ref()
            .and_then(|m| text(&m.publisher, MAX_FIELD_CHARS)),
        language: series_metadata
            .as_ref()
            .and_then(|m| text(&m.language, MAX_FIELD_CHARS)),
        published: metadata.release_date.filter(|d| is_date(d)),
        // A publication says only ltr or rtl. A strip is kept on its series.
        reading_direction: series_reading_direction
            .filter(|d| *d != "ttb")
            .map(str::to_owned),
        contributors: metadata
            .authors
            .iter()
            .filter_map(|a| {
                Some(ContributorRecord {
                    name: text(&a.name, MAX_FIELD_CHARS)?,
                    role: role_of(&a.role).as_str().to_owned(),
                })
            })
            .take(MAX_CONTRIBUTORS)
            .collect(),
    };
    RemoteItem {
        remote_id: book.id,
        version,
        hash,
        series_remote_id: book.series_id,
        series_sort_title: chek_formats::natural_key(&series_sort),
        series_title,
        series_reading_direction,
        sort_title: chek_formats::natural_key(&title),
        title,
        format,
        size: book.size_bytes,
        pages,
        cover,
        number_label,
        sort_number,
        details,
    }
}

/// Changes when the book, its file or its series' metadata changes in
/// Komga, which is when Chek reads the book again.
fn version_of(book: &Book, series: Option<&Series>) -> String {
    let version = format!(
        "{}|{}|{}",
        book.last_modified,
        book.size_bytes,
        series.map_or("", |s| s.last_modified.as_str())
    );
    // Strips were once recorded without their direction. Marking them
    // reads each one again, once, and leaves every other book alone.
    match series.and_then(|s| direction_of(&s.metadata.reading_direction)) {
        Some("ttb") => format!("{version}|ttb"),
        _ => version,
    }
}

/// Chek's reading direction for Komga's. Komga's `VERTICAL` turns pages
/// downward and `WEBTOON` scrolls them as one strip; Chek reads both top
/// to bottom.
fn direction_of(komga: &str) -> Option<&'static str> {
    match komga {
        "LEFT_TO_RIGHT" => Some("ltr"),
        "RIGHT_TO_LEFT" => Some("rtl"),
        "VERTICAL" | "WEBTOON" => Some("ttb"),
        _ => None,
    }
}

/// The Chek format for a media type Komga detected.
fn format_of(media_type: &str) -> Option<&'static str> {
    let base = media_type.split(';').next().unwrap_or("").trim();
    Some(match base {
        "application/zip" | "application/vnd.comicbook+zip" => "cbz",
        "application/x-rar-compressed"
        | "application/vnd.rar"
        | "application/vnd.comicbook-rar" => "cbr",
        "application/x-7z-compressed" => "cb7",
        "application/x-tar" => "cbt",
        "application/epub+zip" => "epub",
        "application/pdf" => "pdf",
        _ => return None,
    })
}

/// Komga's author roles, which follow ComicInfo's credits.
fn role_of(role: &str) -> Role {
    match role.to_ascii_lowercase().as_str() {
        "writer" | "author" => Role::Author,
        "penciller" | "penciler" => Role::Penciler,
        "inker" => Role::Inker,
        "colorist" => Role::Colorist,
        "letterer" => Role::Letterer,
        "cover" => Role::CoverArtist,
        "editor" => Role::Editor,
        "translator" => Role::Translator,
        "illustrator" => Role::Illustrator,
        _ => Role::Contributor,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_komgas_vertical_and_webtoon_series_top_to_bottom() {
        assert_eq!(direction_of("LEFT_TO_RIGHT"), Some("ltr"));
        assert_eq!(direction_of("RIGHT_TO_LEFT"), Some("rtl"));
        assert_eq!(direction_of("WEBTOON"), Some("ttb"));
        assert_eq!(direction_of("VERTICAL"), Some("ttb"));
        assert_eq!(direction_of(""), None);
    }
}
