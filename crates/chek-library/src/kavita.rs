//! Syncing a Kavita source library: Kavita's series, volumes and chapters
//! are recorded in the catalog, one publication per chapter, and pages and
//! files stay on Kavita, served through it.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use chek_catalog::{
    Catalog, ContributorRecord, PageRecord, PublicationDetails, RemoteItem, SourcePlace,
};
use chek_formats::{MAX_FIELD_CHARS, MAX_SUMMARY_CHARS, Role};
use chek_kavita::{
    Chapter, Format, Kavita, LOOSE_LEAF_VOLUME, NO_CHAPTER, People, SPECIAL_VOLUME, Series,
    SeriesMetadata, Volume,
};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tracing::{debug, warn};

use crate::remote::{self, ItemError, MAX_CONTRIBUTORS, is_date, tally, text};
use crate::{ScanError, ScanOptions, ScanReport};

/// The device a place taken from Kavita is saved as.
const SOURCE: &str = "Kavita";

pub(crate) async fn sync(
    catalog: Arc<Catalog>,
    library_id: i64,
    kavita: Kavita,
    reader: Option<i64>,
    options: ScanOptions,
) -> Result<ScanReport, ScanError> {
    let series = kavita.series().await?;
    let recorded = {
        let catalog = catalog.clone();
        tokio::task::spawn_blocking(move || catalog.remote_versions(library_id)).await??
    };

    let mut report = ScanReport::default();
    let mut seen = HashSet::new();
    let permits = Arc::new(Semaphore::new(options.workers.max(1)));
    let covers_dir = Arc::new(options.covers_dir);
    let mut places = Vec::new();
    let mut tasks = JoinSet::new();
    for series in series {
        let volumes = kavita.volumes(series.id).await?;
        // Fetched once per series, and only when a chapter in it changed.
        let mut metadata: Option<Arc<SeriesMetadata>> = None;
        let mixed = mixes_volumes_and_chapters(&volumes);
        let series = Arc::new(series);
        for mut volume in volumes {
            let chapters = std::mem::take(&mut volume.chapters);
            for chapter in chapters {
                let Some(format) = format_of(&chapter) else {
                    debug!(
                        chapter = chapter.id,
                        "skipping Kavita chapter in a format Chek doesn't serve"
                    );
                    continue;
                };
                report.files_seen += 1;
                let remote_id = chapter.id.to_string();
                seen.insert(remote_id.clone());
                places.extend(place_of(&remote_id, format, &chapter));
                let naming = naming(&series.name, &volume, &chapter, mixed);
                let version = version_of(&series, &chapter, &naming);
                if recorded.get(&remote_id) == Some(&version) {
                    report.files_unchanged += 1;
                    continue;
                }
                let metadata = match &metadata {
                    Some(metadata) => metadata.clone(),
                    None => {
                        let fetched = match kavita.series_metadata(series.id).await {
                            Ok(metadata) => metadata,
                            Err(e) => {
                                warn!(series = series.id, error = %e, "couldn't read Kavita series metadata");
                                SeriesMetadata::default()
                            }
                        };
                        metadata.insert(Arc::new(fetched)).clone()
                    }
                };
                let permit = permits
                    .clone()
                    .acquire_owned()
                    .await
                    .expect("semaphore is never closed");
                let catalog = catalog.clone();
                let kavita = kavita.clone();
                let covers_dir = covers_dir.clone();
                let series = series.clone();
                tasks.spawn(async move {
                    let _permit = permit;
                    let name = format!("Kavita chapter {}", chapter.id);
                    let outcome = record_chapter(
                        &catalog,
                        library_id,
                        &kavita,
                        &covers_dir,
                        &name,
                        Placed {
                            series,
                            metadata,
                            naming,
                            chapter,
                        },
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
        remote::take_places(&catalog, library_id, reader, SOURCE, places).await?;
    }
    Ok(report)
}

/// Where the Kavita account is in a chapter. `None` when it's unread, and for
/// a book that isn't finished: Kavita's place in one is a point in its own
/// layout.
fn place_of(remote_id: &str, format: &str, chapter: &Chapter) -> Option<SourcePlace> {
    if chapter.pages_read == 0 {
        return None;
    }
    let finished = chapter.pages_read >= chapter.pages;
    let locator = remote::page_locator(format, chapter.pages_read + 1, chapter.pages, finished)?;
    Some(SourcePlace {
        remote_id: remote_id.to_owned(),
        locator: locator.to_string(),
        read_at: remote::read_at(&chapter.last_reading_progress_utc)?,
    })
}

/// A chapter with everything around it that its record needs.
struct Placed {
    series: Arc<Series>,
    metadata: Arc<SeriesMetadata>,
    naming: Naming,
    chapter: Chapter,
}

#[allow(clippy::too_many_arguments)]
async fn record_chapter(
    catalog: &Arc<Catalog>,
    library_id: i64,
    kavita: &Kavita,
    covers_dir: &Path,
    name: &str,
    placed: Placed,
    format: &'static str,
    version: String,
) -> Result<(), ItemError> {
    let chapter_id = placed.chapter.id;
    // Kavita doesn't list page names, so pages are numbered and the media
    // type comes with each page.
    let pages = if remote::is_comic(format) {
        (0..placed.chapter.pages)
            .map(|index| PageRecord {
                entry_name: index.to_string(),
                data_offset: 0,
                compressed_size: 0,
                size: 0,
                compression: "remote",
            })
            .collect()
    } else {
        Vec::new()
    };

    let hash = remote::item_hash("kavita", library_id, &chapter_id.to_string(), &version);
    let image = kavita.cover(chapter_id).await;
    let cover = remote::save_remote_cover(covers_dir, name, &hash, image).await?;
    let item = item_for(placed, format, version, hash, pages, cover);
    let catalog = catalog.clone();
    tokio::task::spawn_blocking(move || catalog.record_remote(library_id, &item)).await??;
    Ok(())
}

fn item_for(
    placed: Placed,
    format: &'static str,
    version: String,
    hash: String,
    pages: Vec<PageRecord>,
    cover: Option<String>,
) -> RemoteItem {
    let Placed {
        series,
        metadata,
        naming,
        chapter,
    } = placed;
    let series_title =
        text(&series.name, MAX_FIELD_CHARS).unwrap_or_else(|| format!("Series {}", series.id));
    let series_sort =
        text(&series.sort_name, MAX_FIELD_CHARS).unwrap_or_else(|| series_title.clone());
    let people = if chapter.people.is_empty() {
        &metadata.people
    } else {
        &chapter.people
    };
    let details = PublicationDetails {
        summary: text(&chapter.summary, MAX_SUMMARY_CHARS)
            .or_else(|| text(&metadata.summary, MAX_SUMMARY_CHARS)),
        publisher: metadata
            .publishers
            .first()
            .and_then(|p| text(&p.name, MAX_FIELD_CHARS)),
        language: text(&chapter.language, MAX_FIELD_CHARS)
            .or_else(|| text(&metadata.language, MAX_FIELD_CHARS)),
        published: date_of(&chapter.release_date)
            .or_else(|| (metadata.release_year > 1).then(|| metadata.release_year.to_string())),
        reading_direction: None,
        contributors: contributors(people),
    };
    RemoteItem {
        remote_id: chapter.id.to_string(),
        version,
        hash,
        series_remote_id: series.id.to_string(),
        series_sort_title: chek_formats::natural_key(&series_sort),
        series_title,
        series_reading_direction: None,
        sort_title: chek_formats::natural_key(&naming.title),
        title: naming.title,
        format,
        size: chapter.files.iter().map(|f| f.bytes).sum(),
        pages,
        cover,
        number_label: naming.label,
        sort_number: naming.sort,
        details,
    }
}

/// What a chapter is called, its number as shown, and where it sorts in its
/// series.
#[derive(Debug, PartialEq)]
struct Naming {
    title: String,
    label: Option<String>,
    sort: Option<f64>,
}

/// Where chapters in no volume sort in a series that also has volumes: after
/// every volume and before the specials.
const LOOSE_LEAF_SORT: f64 = 50_000.0;

/// Whether a volume is a real one, rather than one of those Kavita puts loose
/// chapters and specials in.
fn is_real(volume: &Volume) -> bool {
    volume.min_number > LOOSE_LEAF_VOLUME && volume.min_number < SPECIAL_VOLUME
}

/// Whether a chapter is its whole volume's file. Kavita gives such a chapter
/// the number of no chapter, -100000, and older versions gave it 0.
fn is_whole(volume: &Volume, chapter: &Chapter) -> bool {
    is_real(volume) && matches!(chapter.number.trim(), "0" | NO_CHAPTER)
}

/// Whether a series has chapters that their own numbers don't put in order,
/// such as volumes followed by the chapters that came out after them.
fn mixes_volumes_and_chapters(volumes: &[Volume]) -> bool {
    let chapters = || {
        volumes
            .iter()
            .filter(|v| v.min_number < SPECIAL_VOLUME)
            .flat_map(|v| v.chapters.iter().map(move |c| (v, c)))
    };
    chapters().any(|(v, _)| is_real(v)) && chapters().any(|(v, c)| !is_whole(v, c))
}

/// What to call a chapter, and its place in its series. In a series that is
/// `mixed`, the volumes come first, each with its chapters, then the chapters
/// in no volume, as Kavita reads them.
fn naming(series_name: &str, volume: &Volume, chapter: &Chapter, mixed: bool) -> Naming {
    let series_title = || text(series_name, MAX_FIELD_CHARS);
    let own_title = text(&chapter.title_name, MAX_FIELD_CHARS);
    let number = |value: &str| text(value, MAX_FIELD_CHARS).filter(|n| n != NO_CHAPTER);
    let special = volume.min_number >= SPECIAL_VOLUME;
    if chapter.is_special || special {
        let title = own_title
            .or_else(|| number(&chapter.title))
            .or_else(|| number(&chapter.range))
            .or_else(series_title)
            .unwrap_or_else(|| format!("Chapter {}", chapter.id));
        return Naming {
            title,
            label: None,
            sort: special.then_some(SPECIAL_VOLUME + chapter.sort_order),
        };
    }
    let (kind, label, sort) = if is_whole(volume, chapter) {
        let label = text(&volume.name, MAX_FIELD_CHARS).filter(|n| n != "0");
        ("Volume", label, Some(volume.min_number))
    } else {
        let label = number(&chapter.range);
        let order = if chapter.sort_order != 0.0 {
            chapter.sort_order
        } else {
            chapter.min_number
        };
        let sort = match (mixed, is_real(volume)) {
            (false, _) => order,
            (true, true) => volume.min_number + order / SPECIAL_VOLUME,
            (true, false) => LOOSE_LEAF_SORT + order,
        };
        ("Chapter", label.clone(), label.map(|_| sort))
    };
    let title = own_title
        .or_else(|| label.as_ref().map(|label| format!("{kind} {label}")))
        .or_else(series_title)
        .unwrap_or_else(|| format!("{kind} {}", chapter.id));
    Naming { title, label, sort }
}

fn contributors(people: &People) -> Vec<ContributorRecord> {
    let roles = [
        (&people.writers, Role::Author),
        (&people.pencillers, Role::Penciler),
        (&people.inkers, Role::Inker),
        (&people.colorists, Role::Colorist),
        (&people.letterers, Role::Letterer),
        (&people.cover_artists, Role::CoverArtist),
        (&people.editors, Role::Editor),
        (&people.translators, Role::Translator),
    ];
    roles
        .into_iter()
        .flat_map(|(people, role)| {
            people.iter().filter_map(move |p| {
                Some(ContributorRecord {
                    name: text(&p.name, MAX_FIELD_CHARS)?,
                    role: role.as_str().to_owned(),
                })
            })
        })
        .take(MAX_CONTRIBUTORS)
        .collect()
}

/// Changes when the chapter, its files or its series' name change in
/// Kavita, or its place in the series does, which is when Chek reads the
/// chapter again.
fn version_of(series: &Series, chapter: &Chapter, naming: &Naming) -> String {
    format!(
        "{}|{}|{}|{}|{}|{}",
        chapter.last_modified_utc,
        chapter.files.iter().map(|f| f.bytes).sum::<u64>(),
        chapter.pages,
        series.name,
        series.sort_name,
        naming.sort.unwrap_or_default(),
    )
}

/// The Chek format of a chapter, from what Kavita found its file to be.
fn format_of(chapter: &Chapter) -> Option<&'static str> {
    let format = match chapter.format {
        Format::Unknown => chapter.files.first().map_or(Format::Unknown, |f| f.format),
        format => format,
    };
    Some(match format {
        // A folder of images is served page by page, and downloads as the
        // ZIP Kavita makes of it.
        Format::Image => "cbz",
        Format::Archive => {
            let path = chapter.files.first().map_or("", |f| f.file_path.as_str());
            match path
                .rsplit_once('.')
                .map(|(_, ext)| ext.to_ascii_lowercase())
            {
                Some(ext) if ext == "cbr" || ext == "rar" => "cbr",
                Some(ext) if ext == "cb7" || ext == "7z" => "cb7",
                Some(ext) if ext == "cbt" || ext == "tar" => "cbt",
                _ => "cbz",
            }
        }
        Format::Epub => "epub",
        Format::Pdf => "pdf",
        Format::Unknown => return None,
    })
}

/// The date of a Kavita date-time, which is year 1 when there is none.
fn date_of(value: &str) -> Option<String> {
    let date = value.get(..10).filter(|date| is_date(date))?;
    (!date.starts_with("0001")).then(|| date.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chapter(number: &str, range: &str) -> Chapter {
        serde_json::from_value(serde_json::json!({
            "id": 1, "number": number, "range": range, "minNumber": number.parse::<f64>().unwrap_or(0.0),
        }))
        .expect("a chapter")
    }

    fn volume(name: &str, min_number: f64) -> Volume {
        serde_json::from_value(
            serde_json::json!({ "id": 1, "name": name, "minNumber": min_number }),
        )
        .expect("a volume")
    }

    fn named(title: &str, label: Option<&str>, sort: Option<f64>) -> Naming {
        Naming {
            title: title.to_owned(),
            label: label.map(str::to_owned),
            sort,
        }
    }

    #[test]
    fn names_volumes_chapters_and_specials_as_kavita_shows_them() {
        let none = chapter(NO_CHAPTER, NO_CHAPTER);
        let whole = naming("Blue Flag", &volume("3", 3.0), &none, false);
        assert_eq!(whole, named("Volume 3", Some("3"), Some(3.0)));
        let older = naming("Blue Flag", &volume("3", 3.0), &chapter("0", "0"), false);
        assert_eq!(older, whole);

        let loose_leaf = volume(NO_CHAPTER, LOOSE_LEAF_VOLUME);
        let loose = naming("Blue Flag", &loose_leaf, &chapter("12", "12"), false);
        assert_eq!(loose, named("Chapter 12", Some("12"), Some(12.0)));

        // A file Kavita found no number in.
        let unnumbered = naming("Blue Flag", &loose_leaf, &none, false);
        assert_eq!(unnumbered, named("Blue Flag", None, None));

        let mut special = chapter(NO_CHAPTER, "Omake");
        special.is_special = true;
        special.title = "Omake".to_owned();
        let special = naming(
            "Blue Flag",
            &volume("100000", SPECIAL_VOLUME),
            &special,
            false,
        );
        assert_eq!(special, named("Omake", None, Some(SPECIAL_VOLUME)));

        // A book is one series with one unnumbered volume and chapter.
        let book = naming("The Hobbit", &volume("0", 0.0), &chapter("0", "0"), false);
        assert_eq!(book, named("The Hobbit", None, Some(0.0)));
    }

    #[test]
    fn volumes_come_before_the_chapters_after_them() {
        let with = |mut volume: Volume, chapters: &[&str]| {
            volume.chapters = chapters.iter().map(|n| chapter(n, n)).collect();
            volume
        };
        let volumes = [
            with(volume(NO_CHAPTER, LOOSE_LEAF_VOLUME), &["7", "8"]),
            with(volume("1", 1.0), &["1", "2"]),
            with(volume("2", 2.0), &["3"]),
            with(volume("3", 3.0), &[NO_CHAPTER]),
        ];
        assert!(mixes_volumes_and_chapters(&volumes));
        assert!(!mixes_volumes_and_chapters(&volumes[..1]));
        assert!(!mixes_volumes_and_chapters(&volumes[3..]));
        let mut placed: Vec<Naming> = volumes
            .iter()
            .flat_map(|v| v.chapters.iter().map(|c| naming("Hana", v, c, true)))
            .collect();
        placed.sort_by(|a, b| a.sort.partial_cmp(&b.sort).expect("a number"));
        let titles: Vec<&str> = placed.iter().map(|n| n.title.as_str()).collect();
        assert_eq!(
            titles,
            [
                "Chapter 1",
                "Chapter 2",
                "Chapter 3",
                "Volume 3",
                "Chapter 7",
                "Chapter 8"
            ]
        );
    }
}
