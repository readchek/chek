//! Publications from a source library, such as a Komga server. Each item is
//! keyed by the source's own id and served through the source, so Chek keeps
//! no file for it.

use std::collections::{HashMap, HashSet};

use rusqlite::params;

use crate::{
    Catalog, ContentRecord, PageRecord, PublicationDetails, Recorded, Result, record_content,
};

/// Everything a sync records about one item.
#[derive(Debug, Clone)]
pub struct RemoteItem {
    /// The item's id in its source.
    pub remote_id: String,
    /// Changes whenever the item or its metadata changes in the source, so
    /// unchanged items can be skipped.
    pub version: String,
    /// Names this version of the item; pages are cached against it and its
    /// cover is stored under it.
    pub hash: String,
    pub series_remote_id: String,
    pub series_title: String,
    pub series_sort_title: String,
    /// How the source says its series reads: `ltr`, `rtl`, or `ttb` for a
    /// vertical strip. A publication can't say `ttb` itself, so it reads
    /// its series' when it has no direction of its own.
    pub series_reading_direction: Option<&'static str>,
    pub title: String,
    pub sort_title: String,
    pub format: &'static str,
    pub size: u64,
    pub pages: Vec<PageRecord>,
    pub cover: Option<String>,
    pub number_label: Option<String>,
    pub sort_number: Option<f64>,
    pub details: PublicationDetails,
}

/// A source item behind a publication, for serving it.
#[derive(Debug, Clone)]
pub struct RemoteContent {
    pub publication_id: i64,
    pub library_id: i64,
    pub remote_id: String,
    pub hash: String,
    pub format: String,
    pub title: String,
    pub available: bool,
    pub source_config: String,
    /// Pages of a comic; `None` for books and PDFs.
    pub page_count: Option<i64>,
}

impl Catalog {
    /// The recorded version of each item in a source library, by remote id.
    pub fn remote_versions(&self, library_id: i64) -> Result<HashMap<String, String>> {
        self.rows(
            "SELECT remote_id, remote_version FROM content
             WHERE library_id = ?1 AND kind = 'remote' AND remote_version IS NOT NULL",
            [library_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
    }

    /// Records a new or changed item. An existing item keeps its publication
    /// id, so progress survives changes in the source.
    pub fn record_remote(&self, library_id: i64, item: &RemoteItem) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let series_id: i64 = tx.query_row(
            "INSERT INTO series (library_id, title, sort_title, remote_id, reading_direction)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (library_id, remote_id) DO UPDATE SET title = excluded.title,
                 sort_title = excluded.sort_title, reading_direction = excluded.reading_direction
             RETURNING id",
            params![
                library_id,
                item.series_title,
                item.series_sort_title,
                item.series_remote_id,
                item.series_reading_direction
            ],
            |row| row.get(0),
        )?;
        crate::edits::keep_series_edit(&tx, series_id)?;
        record_content(
            &tx,
            library_id,
            series_id,
            &ContentRecord {
                kind: "remote",
                key_column: "remote_id",
                key: &item.remote_id,
                title: &item.title,
                format: item.format,
                size: item.size,
                hash: &item.hash,
                cover: item.cover.as_deref(),
                modified_at: None,
                remote_version: Some(&item.version),
            },
            &Recorded {
                sort_title: &item.sort_title,
                number_label: item.number_label.as_deref(),
                sort_number: item.sort_number,
                details: &item.details,
                pages: &item.pages,
            },
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Marks each item in a source library available if the sync saw it and
    /// unavailable otherwise, and removes series left empty. Like missing
    /// files, items gone from the source are kept so progress survives.
    pub fn set_remote_availability(&self, library_id: i64, seen: &HashSet<String>) -> Result<()> {
        self.set_seen(library_id, "remote", "remote_id", seen)
    }

    /// The source item behind a publication. `None` when the publication
    /// doesn't exist or isn't from a source.
    pub fn publication_remote(&self, publication_id: i64) -> Result<Option<RemoteContent>> {
        self.row(
            "SELECT p.id, l.id, c.remote_id, c.hash, p.format, p.title, p.available,
                    l.source_config, p.page_count
             FROM publication p
             JOIN content c ON c.publication_id = p.id
             JOIN library l ON l.id = c.library_id
             WHERE p.id = ?1 AND c.kind = 'remote' AND l.source_config IS NOT NULL",
            [publication_id],
            |row| {
                Ok(RemoteContent {
                    publication_id: row.get(0)?,
                    library_id: row.get(1)?,
                    remote_id: row.get(2)?,
                    hash: row.get::<_, Option<String>>(3)?.unwrap_or_default(),
                    format: row.get(4)?,
                    title: row.get(5)?,
                    available: row.get(6)?,
                    source_config: row.get(7)?,
                    page_count: row.get(8)?,
                })
            },
        )
    }

    /// A publication's cover name. `None` when the publication doesn't
    /// exist; `Some(None)` when it has no cover.
    pub fn publication_cover(&self, publication_id: i64) -> Result<Option<Option<String>>> {
        self.row(
            "SELECT cover FROM publication WHERE id = ?1",
            [publication_id],
            |row| row.get(0),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Role, SourcePlace};

    fn item(remote_id: &str, series: Option<&'static str>, own: Option<&str>) -> RemoteItem {
        RemoteItem {
            remote_id: remote_id.to_owned(),
            version: "1".to_owned(),
            hash: remote_id.to_owned(),
            series_remote_id: "s".to_owned(),
            series_title: "Tower".to_owned(),
            series_sort_title: "tower".to_owned(),
            series_reading_direction: series,
            title: remote_id.to_owned(),
            sort_title: remote_id.to_owned(),
            format: "cbz",
            size: 1,
            pages: Vec::new(),
            cover: None,
            number_label: None,
            sort_number: None,
            details: PublicationDetails {
                reading_direction: own.map(str::to_owned),
                ..PublicationDetails::default()
            },
        }
    }

    fn direction(catalog: &Catalog, library: i64, remote_id: &str) -> Option<String> {
        let publication: i64 = catalog
            .conn()
            .query_row(
                "SELECT publication_id FROM content WHERE library_id = ?1 AND remote_id = ?2",
                params![library, remote_id],
                |row| row.get(0),
            )
            .expect("the item's publication");
        catalog
            .publication_details(publication)
            .expect("a query")
            .expect("the publication")
            .reading_direction
    }

    #[test]
    fn a_strip_series_publications_read_top_to_bottom() {
        let catalog = Catalog::open_in_memory().expect("a catalog");
        let library = catalog
            .add_source_library("Komga", "{}")
            .expect("a library")
            .id;

        catalog
            .record_remote(library, &item("a", Some("ttb"), None))
            .expect("recorded");
        assert_eq!(direction(&catalog, library, "a").as_deref(), Some("ttb"));

        // The source changes its mind, and the series follows.
        catalog
            .record_remote(library, &item("a", Some("rtl"), Some("rtl")))
            .expect("recorded");
        assert_eq!(direction(&catalog, library, "a").as_deref(), Some("rtl"));

        catalog
            .record_remote(library, &item("a", None, None))
            .expect("recorded");
        assert_eq!(direction(&catalog, library, "a"), None);
    }

    #[test]
    fn a_place_follows_the_source_until_the_user_has_one_in_chek() {
        let catalog = Catalog::open_in_memory().expect("a catalog");
        let library = catalog
            .add_source_library("Komga", "{}")
            .expect("a library")
            .id;
        let user = catalog
            .create_user(
                &crate::NewUser {
                    name: "arya",
                    password_hash: "hash",
                    role: Role::Admin,
                    library_ids: &[],
                },
                true,
            )
            .expect("a query")
            .expect("the first user")
            .id;
        catalog
            .record_remote(library, &item("a", None, None))
            .expect("recorded");
        let publication: i64 = catalog
            .conn()
            .query_row("SELECT id FROM publication", [], |row| row.get(0))
            .expect("the item's publication");
        let take = |locator: &str, read_at: &str| {
            let place = SourcePlace {
                remote_id: "a".to_owned(),
                locator: locator.to_owned(),
                read_at: read_at.to_owned(),
            };
            catalog
                .take_source_places(library, user, "Komga", &[place])
                .expect("taken")
        };

        assert_eq!(take("{\"page\":2}", "2026-01-01T00:00:00Z"), 1);
        assert_eq!(take("{\"page\":1}", "2025-01-01T00:00:00Z"), 0, "older");
        assert_eq!(take("{\"page\":5}", "2026-01-02T00:00:00Z"), 1);
        let place = catalog.progress(user, publication).expect("a place");
        assert_eq!(place.revision, 2);
        assert_eq!(place.updated_at.as_deref(), Some("2026-01-02T00:00:00Z"));

        catalog
            .clear_progress(
                user,
                crate::MarkScope::Publication(publication),
                Some("iPhone"),
            )
            .expect("cleared");
        assert_eq!(take("{\"page\":9}", "2026-01-03T00:00:00Z"), 0);
        let following = catalog
            .following_source(library, user, "Komga")
            .expect("a query");
        assert!(following.is_empty());
    }
}
