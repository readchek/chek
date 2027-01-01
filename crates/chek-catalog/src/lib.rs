//! Chek's data model, SQLite migrations and queries.
//!
//! [`Catalog`] wraps one SQLite connection. Every method blocks, so callers on
//! an async runtime run them on a blocking thread.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use rusqlite::backup::Backup;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Params, Row, Transaction, params};

mod annotations;
mod edits;
mod extensions;
mod identities;
mod progress;
mod remote;
mod series_lists;
mod sources;
mod users;

pub use annotations::{Annotation, AnnotationChanges, AnnotationKind, NewAnnotation};
pub use edits::{FileLocation, PublicationEdit};
pub use extensions::{ExtensionInstall, ExtensionRepository};
pub use identities::{Identity, LinkOutcome, UnlinkOutcome};
pub use progress::{MarkScope, Progress, ProgressSave, ReadingCursor, SourcePlace};
pub use remote::{RemoteContent, RemoteItem};
pub use series_lists::{RecentBy, RecentSeriesCursor};
pub use sources::{RemoteChapter, RemoteSeries};
pub use users::{
    NewUser, Role, Session, SessionUser, User, UserChanges, UserUpdate, UserWithPassword,
};

/// Migrations in order. A database records how many it has applied in
/// `PRAGMA user_version`, so each one runs exactly once.
const MIGRATIONS: &[&str] = &[
    include_str!("../migrations/0001_catalog.sql"),
    include_str!("../migrations/0002_covers.sql"),
    include_str!("../migrations/0003_users.sql"),
    include_str!("../migrations/0004_progress.sql"),
    include_str!("../migrations/0005_metadata.sql"),
    include_str!("../migrations/0006_session_ids.sql"),
    include_str!("../migrations/0007_sort_titles.sql"),
    include_str!("../migrations/0008_metadata_series.sql"),
    include_str!("../migrations/0009_pdf_metadata.sql"),
    include_str!("../migrations/0010_search.sql"),
    include_str!("../migrations/0011_annotations.sql"),
    include_str!("../migrations/0012_publication_edits.sql"),
    include_str!("../migrations/0013_remote_content.sql"),
    include_str!("../migrations/0014_extension_repositories.sql"),
    include_str!("../migrations/0015_extension_installs.sql"),
    include_str!("../migrations/0016_identities.sql"),
    include_str!("../migrations/0017_repository_credentials.sql"),
    include_str!("../migrations/0018_series_edits.sql"),
    include_str!("../migrations/0019_release_groups.sql"),
    include_str!("../migrations/0020_content_ratings.sql"),
    include_str!("../migrations/0021_extension_formats.sql"),
    include_str!("../migrations/0022_extension_comments.sql"),
    include_str!("../migrations/0023_public_extension_catalog.sql"),
    include_str!("../migrations/0024_list_order.sql"),
    include_str!("../migrations/0025_scan_failures.sql"),
];

#[derive(Debug, thiserror::Error)]
pub enum CatalogError {
    #[error("database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("a user named {0:?} already exists")]
    NameTaken(String),
    #[error("the repository {0} has already been added")]
    RepositoryExists(String),
    #[error(
        "the database was last opened by a newer Chek server, and this older one can't read it \
         (schema {found}, this server knows {known}); run that version or a newer one"
    )]
    NewerSchema { found: usize, known: usize },
}

pub type Result<T> = std::result::Result<T, CatalogError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryKind {
    Folder,
    Source,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanStatus {
    Idle,
    Scanning,
    Failed,
}

impl ScanStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            ScanStatus::Idle => "idle",
            ScanStatus::Scanning => "scanning",
            ScanStatus::Failed => "failed",
        }
    }
}

/// Fields to change on a library; `None` leaves a field as it is.
#[derive(Default)]
pub struct LibraryChanges<'a> {
    pub name: Option<&'a str>,
    /// Only for a folder library.
    pub root_path: Option<&'a str>,
    /// Only for a source library.
    pub source_config: Option<&'a str>,
}

/// What became of [`Catalog::update_library`].
#[derive(Debug)]
pub enum LibraryUpdate {
    Updated(Library),
    NotFound,
    /// A scan is running, so the folder or source can't change yet.
    Scanning,
}

/// What [`Catalog::delete_library`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryDeletion {
    Deleted,
    NotFound,
    Scanning,
}

#[derive(Debug, Clone)]
pub struct Library {
    pub id: i64,
    pub name: String,
    pub kind: LibraryKind,
    pub root_path: Option<String>,
    /// How a source library reaches its source, as JSON. It can hold
    /// credentials, so it never leaves the server.
    pub source_config: Option<String>,
    pub scan_status: ScanStatus,
    pub scan_error: Option<String>,
    pub scanned_at: Option<String>,
    /// How many files or source items the last scan couldn't read.
    pub scan_failures: u64,
    pub created_at: String,
}

/// A file or source item a scan couldn't read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanFailure {
    /// The file's path relative to the library folder, or a source item's
    /// name.
    pub path: String,
    pub reason: String,
}

/// Reasons longer than this are cut; they are for reading, not for parsing.
const MAX_FAILURE_REASON_CHARS: usize = 500;

/// A publication as listed in a library.
#[derive(Debug, Clone)]
pub struct PublicationSummary {
    pub id: i64,
    pub series_id: i64,
    pub series_title: String,
    pub title: String,
    pub number_label: Option<String>,
    pub format: String,
    pub page_count: Option<i64>,
    pub available: bool,
    pub has_cover: bool,
}

/// A series as listed in a library.
#[derive(Debug, Clone)]
pub struct SeriesSummary {
    pub id: i64,
    pub library_id: i64,
    pub title: String,
    pub publication_count: i64,
    /// The first publication in reading order that has a cover, to show as
    /// the series' cover.
    pub cover_publication_id: Option<i64>,
    /// Whether an admin set the title by hand.
    pub title_edited: bool,
}

/// Where a publication's file is and what the last scan recorded about it.
#[derive(Debug, Clone)]
pub struct PublicationFile {
    pub publication_id: i64,
    pub library_id: i64,
    pub root_path: String,
    pub relative_path: String,
    pub format: String,
    /// `None` until the next scan reads the file again.
    pub stamp: Option<FileStamp>,
    pub hash: String,
    pub available: bool,
    /// The cover thumbnail's name in the covers folder.
    pub cover: Option<String>,
}

/// The size and modification time recorded for a file, which a scan compares
/// against the disk to skip files that haven't changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStamp {
    pub size: u64,
    pub modified_at: i64,
}

/// Everything a scan records about one file.
#[derive(Debug, Clone)]
pub struct ScannedFile {
    pub relative_path: String,
    pub series_key: String,
    pub series_title: String,
    /// Sorts series in a library; see `chek_formats::natural_key`.
    pub series_sort_title: String,
    pub title: String,
    /// Sorts publications that share a number, or have none, in a series.
    pub sort_title: String,
    pub format: &'static str,
    pub stamp: FileStamp,
    pub hash: String,
    pub pages: Vec<PageRecord>,
    /// The cover thumbnail's name in the covers folder, if one was made.
    pub cover: Option<String>,
    /// The publication's number in its series, as the file writes it.
    pub number_label: Option<String>,
    /// The number for sorting, when the label starts with one.
    pub sort_number: Option<f64>,
    pub details: PublicationDetails,
}

/// Metadata shown when a publication is opened rather than listed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PublicationDetails {
    pub summary: Option<String>,
    pub publisher: Option<String>,
    pub language: Option<String>,
    /// `YYYY`, `YYYY-MM` or `YYYY-MM-DD`.
    pub published: Option<String>,
    /// `ltr` or `rtl` as recorded. Read back, it is `ttb` when the
    /// publication has none of its own and its series is a vertical strip.
    pub reading_direction: Option<String>,
    pub contributors: Vec<ContributorRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContributorRecord {
    pub name: String,
    pub role: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageRecord {
    pub entry_name: String,
    pub data_offset: u64,
    pub compressed_size: u64,
    pub size: u64,
    pub compression: &'static str,
}

pub struct Catalog {
    conn: Mutex<Connection>,
}

/// The order publications are listed in, over `publication p` joined with
/// `series s`. Unnumbered publications follow numbered ones; the trailing id
/// makes every key unique.
const ORDER_KEY: &str =
    "s.sort_title, s.id, p.sort_number IS NULL, coalesce(p.sort_number, 0), p.sort_title, p.id";

/// [`ORDER_KEY`] as an `ORDER BY` that runs backwards. Keep the two in step.
const ORDER_KEY_REVERSED: &str = "s.sort_title DESC, s.id DESC, p.sort_number IS NULL DESC, \
     coalesce(p.sort_number, 0) DESC, p.sort_title DESC, p.id DESC";

/// A series with its publication count and the first publication, in
/// reading order, that has a cover.
const SERIES_SELECT: &str = "SELECT s.id, s.library_id, s.title,
        (SELECT count(*) FROM publication p WHERE p.series_id = s.id),
        (SELECT p.id FROM publication p WHERE p.series_id = s.id AND p.cover IS NOT NULL
         ORDER BY p.sort_number IS NULL, coalesce(p.sort_number, 0), p.sort_title, p.id LIMIT 1),
        EXISTS (SELECT 1 FROM series_edit e WHERE e.series_id = s.id)
     FROM series s";

/// The columns [`summary_from_row`] reads, over `publication p` joined with
/// `series s`.
const SUMMARY_COLUMNS: &str = "p.id, s.id, s.title, p.title, p.number_label, p.format, p.page_count, p.available, \
     p.cover IS NOT NULL";

impl Catalog {
    /// Opens or creates the database at `path` and applies pending migrations.
    pub fn open(path: &Path) -> Result<Self> {
        Self::init(Connection::open(path)?)
    }

    /// Copies the database at `database` to `copy`, whole, even while a
    /// server is writing to it. Neither is upgraded.
    pub fn back_up(database: &Path, copy: &Path) -> Result<()> {
        let from = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let mut to = Connection::open(copy)?;
        // All in one step: readers don't hold up writers in WAL mode.
        Backup::new(&from, &mut to)?.run_to_completion(
            i32::MAX,
            Duration::from_millis(50),
            None,
        )?;
        Ok(())
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "journal_mode", "wal")?;
        conn.pragma_update(None, "synchronous", "normal")?;
        conn.pragma_update(None, "foreign_keys", "on")?;
        migrate(&mut conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        // A panic while holding the lock leaves SQLite itself consistent, since
        // every write runs in a transaction, so a poisoned lock is still usable.
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Every row `sql` answers, read with `from_row`.
    fn rows<T, C: FromIterator<T>>(
        &self,
        sql: &str,
        params: impl Params,
        from_row: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
    ) -> Result<C> {
        let conn = self.conn();
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map(params, from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The first row `sql` answers, read with `from_row`.
    fn row<T>(
        &self,
        sql: &str,
        params: impl Params,
        from_row: impl FnOnce(&Row<'_>) -> rusqlite::Result<T>,
    ) -> Result<Option<T>> {
        Ok(self.conn().query_row(sql, params, from_row).optional()?)
    }

    pub fn add_folder_library(&self, name: &str, root_path: &str) -> Result<Library> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO library (name, kind, root_path) VALUES (?1, 'folder', ?2)",
            params![name, root_path],
        )?;
        let id = conn.last_insert_rowid();
        Ok(library_by_id(&conn, id)?.expect("library was just inserted"))
    }

    pub fn add_source_library(&self, name: &str, source_config: &str) -> Result<Library> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO library (name, kind, source_config) VALUES (?1, 'source', ?2)",
            params![name, source_config],
        )?;
        let id = conn.last_insert_rowid();
        Ok(library_by_id(&conn, id)?.expect("library was just inserted"))
    }

    pub fn libraries(&self) -> Result<Vec<Library>> {
        self.rows(
            &format!("{LIBRARY_SELECT} ORDER BY id"),
            [],
            library_from_row,
        )
    }

    pub fn library(&self, id: i64) -> Result<Option<Library>> {
        library_by_id(&self.conn(), id)
    }

    /// Changes a library's name, folder or source settings. Its series and
    /// publications stay, and the next scan matches them to what the new
    /// folder or source holds. Only the name can change during a scan, which
    /// reads the folder or source it started with.
    pub fn update_library(&self, id: i64, changes: &LibraryChanges<'_>) -> Result<LibraryUpdate> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let Some(library) = library_by_id(&tx, id)? else {
            return Ok(LibraryUpdate::NotFound);
        };
        let moves = changes.root_path.is_some() || changes.source_config.is_some();
        if moves && library.scan_status == ScanStatus::Scanning {
            return Ok(LibraryUpdate::Scanning);
        }
        tx.execute(
            "UPDATE library SET name = coalesce(?2, name), root_path = coalesce(?3, root_path),
                 source_config = coalesce(?4, source_config)
             WHERE id = ?1",
            params![id, changes.name, changes.root_path, changes.source_config],
        )?;
        let library = library_by_id(&tx, id)?.expect("the library was just read");
        tx.commit()?;
        Ok(LibraryUpdate::Updated(library))
    }

    /// Deletes a library with its series, publications, progress, edits and
    /// grants. Files on disk and in the source are left alone. Refuses a
    /// library being scanned, since the scan would go on writing to it.
    pub fn delete_library(&self, id: i64) -> Result<LibraryDeletion> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let status: Option<String> = tx
            .query_row(
                "SELECT scan_status FROM library WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .optional()?;
        match status.as_deref() {
            None => return Ok(LibraryDeletion::NotFound),
            Some("scanning") => return Ok(LibraryDeletion::Scanning),
            Some(_) => {}
        }
        // The search index is a virtual table, which foreign keys don't reach.
        tx.execute(
            "DELETE FROM publication_search WHERE rowid IN
                 (SELECT p.id FROM publication p JOIN series s ON s.id = p.series_id
                  WHERE s.library_id = ?1)",
            [id],
        )?;
        tx.execute("DELETE FROM library WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(LibraryDeletion::Deleted)
    }

    /// Marks a library as scanning. Returns false when a scan is already
    /// running, so two scans of one library never overlap.
    pub fn begin_scan(&self, library_id: i64) -> Result<bool> {
        let changed = self.conn().execute(
            "UPDATE library SET scan_status = 'scanning', scan_error = NULL
             WHERE id = ?1 AND scan_status != 'scanning'",
            [library_id],
        )?;
        Ok(changed == 1)
    }

    pub fn finish_scan(&self, library_id: i64, error: Option<&str>) -> Result<()> {
        let status = if error.is_some() {
            ScanStatus::Failed
        } else {
            ScanStatus::Idle
        };
        self.conn().execute(
            "UPDATE library SET scan_status = ?2, scan_error = ?3,
                 scanned_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
             WHERE id = ?1",
            params![library_id, status.as_str(), error],
        )?;
        Ok(())
    }

    /// Replaces the list of what a library's last scan couldn't read.
    pub fn set_scan_failures(&self, library_id: i64, failures: &[ScanFailure]) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM scan_failure WHERE library_id = ?1",
            [library_id],
        )?;
        for failure in failures {
            put_scan_failure(&tx, library_id, failure)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Notes one file that couldn't be read outside a scan, such as an
    /// upload, or with `None`, that it now reads.
    pub fn set_scan_failure(
        &self,
        library_id: i64,
        path: &str,
        reason: Option<&str>,
    ) -> Result<()> {
        let conn = self.conn();
        match reason {
            Some(reason) => put_scan_failure(
                &conn,
                library_id,
                &ScanFailure {
                    path: path.to_owned(),
                    reason: reason.to_owned(),
                },
            )?,
            None => {
                conn.execute(
                    "DELETE FROM scan_failure WHERE library_id = ?1 AND path = ?2",
                    params![library_id, path],
                )?;
            }
        }
        Ok(())
    }

    /// What a library's last scan couldn't read, by path, starting after
    /// `after`.
    pub fn scan_failures(
        &self,
        library_id: i64,
        after: Option<&str>,
        limit: u32,
    ) -> Result<Vec<ScanFailure>> {
        self.rows(
            "SELECT path, reason FROM scan_failure
             WHERE library_id = ?1 AND (?2 IS NULL OR path > ?2)
             ORDER BY path LIMIT ?3",
            params![library_id, after, limit],
            |row| {
                Ok(ScanFailure {
                    path: row.get(0)?,
                    reason: row.get(1)?,
                })
            },
        )
    }

    /// Libraries left in `scanning` by a server that stopped mid-scan.
    pub fn reset_interrupted_scans(&self) -> Result<usize> {
        Ok(self.conn().execute(
            "UPDATE library SET scan_status = 'failed', scan_error = 'The server stopped during the scan.'
             WHERE scan_status = 'scanning'",
            [],
        )?)
    }

    /// The publication for a file in a library, by its path relative to the
    /// library's folder.
    pub fn publication_at(&self, library_id: i64, relative_path: &str) -> Result<Option<i64>> {
        self.row(
            "SELECT publication_id FROM content WHERE library_id = ?1 AND relative_path = ?2",
            params![library_id, relative_path],
            |row| row.get(0),
        )
    }

    pub fn file_stamp(&self, library_id: i64, relative_path: &str) -> Result<Option<FileStamp>> {
        let stamp = self.row(
            "SELECT size, modified_at FROM content
             WHERE library_id = ?1 AND relative_path = ?2",
            params![library_id, relative_path],
            |row| stamp_from_row(row, 0),
        )?;
        Ok(stamp.flatten())
    }

    /// The stamp recorded for every file in a library, by relative path, so a
    /// scan can tell which files changed without a query for each.
    pub fn file_stamps(&self, library_id: i64) -> Result<HashMap<String, FileStamp>> {
        self.rows("SELECT relative_path, size, modified_at FROM content
             WHERE library_id = ?1 AND kind = 'file' AND size IS NOT NULL AND modified_at IS NOT NULL", [library_id], |row| {
                Ok((
                    row.get(0)?,
                    FileStamp {
                        size: row.get::<_, i64>(1)? as u64,
                        modified_at: row.get(2)?,
                    },
                ))
            })
    }

    /// Records a new or changed file. An existing file keeps its publication
    /// id, so progress survives edits to the file.
    pub fn record_file(&self, library_id: i64, file: &ScannedFile) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        record_file(&tx, library_id, file)?;
        tx.commit()?;
        Ok(())
    }

    /// Gives `new_path` the publication of a file with the same bytes that
    /// has gone from the library, so a moved or renamed file keeps its
    /// publication id, and with it everyone's progress, notes and edits.
    /// `is_gone` says whether the file at a path of this library is gone.
    /// Returns whether a publication was taken over; recording the file
    /// afterwards updates it like any changed file.
    pub fn adopt_moved_file(
        &self,
        library_id: i64,
        hash: &str,
        new_path: &str,
        is_gone: impl Fn(&str) -> bool,
    ) -> Result<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let known: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM content WHERE library_id = ?1 AND relative_path = ?2)",
            params![library_id, new_path],
            |row| row.get(0),
        )?;
        if known {
            return Ok(false);
        }
        let candidates: Vec<(i64, String)> = tx
            .prepare(
                "SELECT id, relative_path FROM content
                 WHERE library_id = ?1 AND kind = 'file' AND hash = ?2
                 ORDER BY id",
            )?
            .query_map(params![library_id, hash], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let Some((content_id, _)) = candidates.into_iter().find(|(_, path)| is_gone(path)) else {
            return Ok(false);
        };
        // The stamp goes too, so if the server stops before the file is
        // recorded at its new path, the next scan reads it again instead of
        // taking it for unchanged.
        tx.execute(
            "UPDATE content SET relative_path = ?2, size = NULL, modified_at = NULL WHERE id = ?1",
            params![content_id, new_path],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Marks one publication available, once its file is known to be there.
    pub fn mark_available(&self, publication_id: i64) -> Result<()> {
        self.conn().execute(
            "UPDATE publication SET available = 1 WHERE id = ?1 AND NOT available",
            [publication_id],
        )?;
        Ok(())
    }

    /// Marks each file publication in the library available if its path was
    /// seen by the scan and unavailable otherwise, and removes series with no
    /// publications left. Missing files are kept, not deleted, so a
    /// disconnected drive doesn't erase anyone's progress.
    pub fn set_availability(&self, library_id: i64, seen: &HashSet<String>) -> Result<()> {
        self.set_seen(library_id, "file", "relative_path", seen)
    }

    /// Marks each publication of a library whose content is of `kind`
    /// available if `seen` has its content's `key` column, and removes
    /// series left empty.
    fn set_seen(
        &self,
        library_id: i64,
        kind: &'static str,
        key: &'static str,
        seen: &HashSet<String>,
    ) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        {
            let mut select = tx.prepare(&format!(
                "SELECT c.{key}, c.publication_id, p.available
                 FROM content c JOIN publication p ON p.id = c.publication_id
                 WHERE c.library_id = ?1 AND c.kind = '{kind}'"
            ))?;
            let mut update = tx.prepare("UPDATE publication SET available = ?2 WHERE id = ?1")?;
            let rows = select.query_map([library_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, bool>(2)?,
                ))
            })?;
            for row in rows {
                let (key, publication_id, available) = row?;
                let present = seen.contains(&key);
                if present != available {
                    update.execute(params![publication_id, present])?;
                }
            }
        }
        // A series is left empty when its files' metadata moves them to
        // another one.
        tx.execute(
            "DELETE FROM series WHERE library_id = ?1
             AND NOT EXISTS (SELECT 1 FROM publication p WHERE p.series_id = series.id)",
            [library_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Lists a library's publications in reading order, starting after the
    /// publication id `after`. Series sort by title; within a series,
    /// numbered publications come first by number, then the rest by title.
    pub fn publications(
        &self,
        library_id: i64,
        after: Option<i64>,
        limit: u32,
    ) -> Result<Vec<PublicationSummary>> {
        self.list_publications("s.library_id", library_id, after, limit, false)
    }

    /// Lists a series' publications in reading order, starting after the
    /// publication id `after`. With `reversed` the order runs backwards, so
    /// the first publication after `after` is the one read before it.
    pub fn series_publications(
        &self,
        series_id: i64,
        after: Option<i64>,
        limit: u32,
        reversed: bool,
    ) -> Result<Vec<PublicationSummary>> {
        self.list_publications("s.id", series_id, after, limit, reversed)
    }

    /// Publications whose `scope` column equals `scope_id`, in [`ORDER_KEY`]
    /// order.
    fn list_publications(
        &self,
        scope: &'static str,
        scope_id: i64,
        after: Option<i64>,
        limit: u32,
        reversed: bool,
    ) -> Result<Vec<PublicationSummary>> {
        let (past, past_or_same, order) = if reversed {
            ("<", "<=", ORDER_KEY_REVERSED)
        } else {
            (">", ">=", ORDER_KEY)
        };
        // The cursor is the last publication's id; comparing whole sort keys
        // against that row's keeps pages stable and complete as long as the
        // row exists, and publications are never deleted, only marked
        // unavailable. A cursor from outside the scope names no row here, so
        // it lists nothing, the same as an id that doesn't exist. The series comparison says nothing the whole key
        // doesn't, but it is the part SQLite can seek the `series_order`
        // index with, so a page deep in a library starts at its series
        // rather than walking there from the first one.
        let cursor = if after.is_some() {
            format!(
                "AND (s.sort_title, s.id) {past_or_same} (
                     SELECT s.sort_title, s.id FROM publication p JOIN series s ON s.id = p.series_id
                     WHERE p.id = ?2 AND {scope} = ?1)
                 AND ({ORDER_KEY}) {past} (
                     SELECT {ORDER_KEY} FROM publication p JOIN series s ON s.id = p.series_id
                     WHERE p.id = ?2 AND {scope} = ?1)"
            )
        } else {
            String::new()
        };
        let sql = format!(
            "SELECT {SUMMARY_COLUMNS}
             FROM publication p JOIN series s ON s.id = p.series_id
             WHERE {scope} = ?1 {cursor}
             ORDER BY {order}
             LIMIT ?3"
        );
        self.rows(&sql, params![scope_id, after, limit], summary_from_row)
    }

    /// Lists a library's series by title, starting after the series id
    /// `after`. With `from`, a sort key, titles before it are left out.
    pub fn series_list(
        &self,
        library_id: i64,
        from: Option<&str>,
        after: Option<i64>,
        limit: u32,
    ) -> Result<Vec<SeriesSummary>> {
        // Without a cursor the comparison is left out rather than switched
        // off inside the statement, so SQLite can seek the index with it.
        let cursor = if after.is_some() {
            "AND (s.sort_title, s.id) > (
                 SELECT sort_title, id FROM series WHERE id = ?2 AND library_id = ?1)"
        } else {
            ""
        };
        let start = if from.is_some() {
            "AND s.sort_title >= ?4"
        } else {
            ""
        };
        let sql = format!(
            "{SERIES_SELECT}
             WHERE s.library_id = ?1 {cursor} {start}
             ORDER BY s.sort_title, s.id
             LIMIT ?3"
        );
        // A statement without `from` has only three parameters to bind.
        match from {
            Some(from) => self.rows(
                &sql,
                params![library_id, after, limit, from],
                series_from_row,
            ),
            None => self.rows(&sql, params![library_id, after, limit], series_from_row),
        }
    }

    /// Publications matching every word of `query` in their title, series,
    /// contributors or publisher, best match first. Each word also matches
    /// as the start of a longer word, so results appear while typing. Only
    /// libraries `user` can read are searched, and only `library_id` when
    /// given. Pages are by position, since relevance has no stable key.
    pub fn search(
        &self,
        user: &User,
        library_id: Option<i64>,
        query: &str,
        offset: u32,
        limit: u32,
    ) -> Result<Vec<PublicationSummary>> {
        let Some(expression) = match_expression(query) else {
            return Ok(Vec::new());
        };
        // bm25 weights favour a title match over a series, contributor or
        // publisher match. Equal matches, such as every issue of a series,
        // stay in reading order.
        let sql = format!(
            "SELECT {SUMMARY_COLUMNS}
             FROM publication_search f
             JOIN publication p ON p.id = f.rowid
             JOIN series s ON s.id = p.series_id
             WHERE publication_search MATCH ?1
               AND (?2 OR s.library_id IN (SELECT library_id FROM library_grant WHERE user_id = ?3))
               AND (?4 IS NULL OR s.library_id = ?4)
             ORDER BY bm25(publication_search, 10.0, 5.0, 2.0, 1.0), {ORDER_KEY}
             LIMIT ?5 OFFSET ?6"
        );
        self.rows(
            &sql,
            params![
                expression,
                user.role == Role::Admin,
                user.id,
                library_id,
                limit,
                offset
            ],
            summary_from_row,
        )
    }

    /// Available publications in libraries `user` can read, newest first,
    /// starting after the publication id `after`. Ids grow as scans find
    /// files, so the newest id is the most recently added; a file changed in
    /// place keeps its id and its place.
    pub fn recently_added(
        &self,
        user: &User,
        library_id: Option<i64>,
        after: Option<i64>,
        limit: u32,
    ) -> Result<Vec<PublicationSummary>> {
        self.rows(
            &format!(
                "SELECT {SUMMARY_COLUMNS}
                 FROM publication p JOIN series s ON s.id = p.series_id
                 WHERE p.available
                   AND (?1 OR s.library_id IN (SELECT library_id FROM library_grant WHERE user_id = ?2))
                   AND (?3 IS NULL OR s.library_id = ?3)
                   AND (?4 IS NULL OR p.id < ?4)
                 ORDER BY p.id DESC
                 LIMIT ?5"
            ),
            params![user.role == Role::Admin, user.id, library_id, after, limit],
            summary_from_row,
        )
    }

    pub fn series(&self, id: i64) -> Result<Option<SeriesSummary>> {
        self.row(
            &format!("{SERIES_SELECT} WHERE s.id = ?1"),
            [id],
            series_from_row,
        )
    }

    pub fn publication(&self, id: i64) -> Result<Option<PublicationSummary>> {
        self.row(
            &format!(
                "SELECT {SUMMARY_COLUMNS}
                 FROM publication p JOIN series s ON s.id = p.series_id
                 WHERE p.id = ?1"
            ),
            [id],
            summary_from_row,
        )
    }

    /// A publication's metadata. `None` when the publication doesn't exist.
    pub fn publication_details(&self, id: i64) -> Result<Option<PublicationDetails>> {
        let conn = self.conn();
        let details = conn
            .query_row(
                // A publication's own direction is only ltr or rtl. A strip
                // is known by its series, so its chapters read as one too.
                "SELECT p.summary, p.publisher, p.language, p.published,
                        COALESCE(p.reading_direction,
                                 CASE WHEN s.reading_direction = 'ttb' THEN 'ttb' END)
                 FROM publication p JOIN series s ON s.id = p.series_id WHERE p.id = ?1",
                [id],
                |row| {
                    Ok(PublicationDetails {
                        summary: row.get(0)?,
                        publisher: row.get(1)?,
                        language: row.get(2)?,
                        published: row.get(3)?,
                        reading_direction: row.get(4)?,
                        contributors: Vec::new(),
                    })
                },
            )
            .optional()?;
        let Some(mut details) = details else {
            return Ok(None);
        };
        let mut stmt = conn.prepare(
            "SELECT name, role FROM contributor WHERE publication_id = ?1 ORDER BY position",
        )?;
        details.contributors = stmt
            .query_map([id], |row| {
                Ok(ContributorRecord {
                    name: row.get(0)?,
                    role: row.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Some(details))
    }

    /// The file behind a publication. `None` when the publication doesn't
    /// exist or isn't backed by a local file.
    pub fn publication_file(&self, publication_id: i64) -> Result<Option<PublicationFile>> {
        self.row(
            "SELECT p.id, l.id, l.root_path, c.relative_path, p.format, c.size, c.modified_at,
                    c.hash, p.available, p.cover
             FROM publication p
             JOIN content c ON c.publication_id = p.id
             JOIN library l ON l.id = c.library_id
             WHERE p.id = ?1 AND c.kind = 'file' AND l.root_path IS NOT NULL",
            [publication_id],
            |row| {
                Ok(PublicationFile {
                    publication_id: row.get(0)?,
                    library_id: row.get(1)?,
                    root_path: row.get(2)?,
                    relative_path: row.get(3)?,
                    format: row.get(4)?,
                    stamp: stamp_from_row(row, 5)?,
                    hash: row.get::<_, Option<String>>(7)?.unwrap_or_default(),
                    available: row.get(8)?,
                    cover: row.get(9)?,
                })
            },
        )
    }

    /// The library a publication belongs to.
    pub fn publication_library(&self, publication_id: i64) -> Result<Option<i64>> {
        self.row(
            "SELECT s.library_id FROM publication p JOIN series s ON s.id = p.series_id
             WHERE p.id = ?1",
            [publication_id],
            |row| row.get(0),
        )
    }

    /// A publication's page index in reading order.
    pub fn pages(&self, publication_id: i64) -> Result<Vec<PageRecord>> {
        self.rows(
            "SELECT pg.entry_name, pg.data_offset, pg.compressed_size, pg.size, pg.compression
             FROM page pg JOIN content c ON c.id = pg.content_id
             WHERE c.publication_id = ?1 AND pg.entry_name IS NOT NULL
             ORDER BY pg.page_index",
            [publication_id],
            page_from_row,
        )
    }

    /// One page of a publication, by its zero-based index.
    pub fn page(&self, publication_id: i64, index: u32) -> Result<Option<PageRecord>> {
        self.row(
            "SELECT pg.entry_name, pg.data_offset, pg.compressed_size, pg.size, pg.compression
             FROM page pg JOIN content c ON c.id = pg.content_id
             WHERE c.publication_id = ?1 AND pg.page_index = ?2 AND pg.entry_name IS NOT NULL",
            params![publication_id, index],
            page_from_row,
        )
    }
}

fn migrate(conn: &mut Connection) -> Result<()> {
    let applied: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let applied = usize::try_from(applied).unwrap_or(usize::MAX);
    if applied > MIGRATIONS.len() {
        return Err(CatalogError::NewerSchema {
            found: applied,
            known: MIGRATIONS.len(),
        });
    }
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(applied) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", (i + 1) as i64)?;
        tx.commit()?;
    }
    Ok(())
}

const LIBRARY_SELECT: &str = "SELECT id, name, kind, root_path, scan_status, scan_error, scanned_at, created_at, source_config, (SELECT COUNT(*) FROM scan_failure f WHERE f.library_id = library.id) FROM library";

fn put_scan_failure(conn: &Connection, library_id: i64, failure: &ScanFailure) -> Result<()> {
    let reason: String = failure
        .reason
        .chars()
        .take(MAX_FAILURE_REASON_CHARS)
        .collect();
    conn.execute(
        "INSERT INTO scan_failure (library_id, path, reason) VALUES (?1, ?2, ?3)
         ON CONFLICT (library_id, path) DO UPDATE SET reason = excluded.reason",
        params![library_id, failure.path, reason],
    )?;
    Ok(())
}

fn library_by_id(conn: &Connection, id: i64) -> Result<Option<Library>> {
    Ok(conn
        .query_row(
            &format!("{LIBRARY_SELECT} WHERE id = ?1"),
            [id],
            library_from_row,
        )
        .optional()?)
}

fn library_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Library> {
    let kind = match row.get_ref(2)?.as_str()? {
        "source" => LibraryKind::Source,
        _ => LibraryKind::Folder,
    };
    let scan_status = match row.get_ref(4)?.as_str()? {
        "scanning" => ScanStatus::Scanning,
        "failed" => ScanStatus::Failed,
        _ => ScanStatus::Idle,
    };
    Ok(Library {
        id: row.get(0)?,
        name: row.get(1)?,
        kind,
        root_path: row.get(3)?,
        scan_status,
        scan_error: row.get(5)?,
        scanned_at: row.get(6)?,
        created_at: row.get(7)?,
        source_config: row.get(8)?,
        scan_failures: row.get::<_, i64>(9)? as u64,
    })
}

/// The stamp in a row's size and time columns, which start at `column`.
fn stamp_from_row(row: &Row<'_>, column: usize) -> rusqlite::Result<Option<FileStamp>> {
    let size: Option<i64> = row.get(column)?;
    let modified_at: Option<i64> = row.get(column + 1)?;
    Ok(size.zip(modified_at).map(|(size, modified_at)| FileStamp {
        size: size as u64,
        modified_at,
    }))
}

/// Turns what a person typed into an FTS5 query: each word quoted, so
/// characters FTS5 treats as syntax are searched as text, and marked as a
/// prefix. `None` when nothing searchable is left.
fn match_expression(query: &str) -> Option<String> {
    let terms: Vec<String> = query
        .split_whitespace()
        .filter(|word| word.chars().any(char::is_alphanumeric))
        .map(|word| format!("\"{}\"*", word.replace('"', "\"\"")))
        .collect();
    (!terms.is_empty()).then(|| terms.join(" "))
}

fn series_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SeriesSummary> {
    Ok(SeriesSummary {
        id: row.get(0)?,
        library_id: row.get(1)?,
        title: row.get(2)?,
        publication_count: row.get(3)?,
        cover_publication_id: row.get(4)?,
        title_edited: row.get(5)?,
    })
}

fn summary_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<PublicationSummary> {
    Ok(PublicationSummary {
        id: row.get(0)?,
        series_id: row.get(1)?,
        series_title: row.get(2)?,
        title: row.get(3)?,
        number_label: row.get(4)?,
        format: row.get(5)?,
        page_count: row.get(6)?,
        available: row.get(7)?,
        has_cover: row.get(8)?,
    })
}

fn page_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<PageRecord> {
    let compression = match row.get_ref(4)?.as_str_or_null()? {
        Some("deflated") => "deflated",
        Some("archive") => "archive",
        Some("remote") => "remote",
        _ => "stored",
    };
    Ok(PageRecord {
        entry_name: row.get(0)?,
        data_offset: row.get::<_, i64>(1)? as u64,
        compressed_size: row.get::<_, i64>(2)? as u64,
        size: row.get::<_, i64>(3)? as u64,
        compression,
    })
}

/// Rewrites a publication's search index row from what's stored now.
fn index_for_search(conn: &Connection, publication_id: i64) -> Result<()> {
    conn.execute(
        "DELETE FROM publication_search WHERE rowid = ?1",
        [publication_id],
    )?;
    conn.execute(
        "INSERT INTO publication_search (rowid, title, series, contributors, publisher)
         SELECT p.id, p.title, s.title,
                (SELECT group_concat(c.name, ' ') FROM contributor c WHERE c.publication_id = p.id),
                p.publisher
         FROM publication p JOIN series s ON s.id = p.series_id
         WHERE p.id = ?1",
        [publication_id],
    )?;
    Ok(())
}

fn record_file(tx: &Transaction<'_>, library_id: i64, file: &ScannedFile) -> Result<()> {
    let series_id: i64 = tx.query_row(
        "INSERT INTO series (library_id, title, sort_title, path_key) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (library_id, path_key) DO UPDATE SET title = excluded.title, sort_title = excluded.sort_title
         RETURNING id",
        params![library_id, file.series_title, file.series_sort_title, file.series_key],
        |row| row.get(0),
    )?;
    edits::keep_series_edit(tx, series_id)?;
    record_content(
        tx,
        library_id,
        series_id,
        &ContentRecord {
            kind: "file",
            key_column: "relative_path",
            key: &file.relative_path,
            title: &file.title,
            format: file.format,
            size: file.stamp.size,
            hash: &file.hash,
            cover: file.cover.as_deref(),
            modified_at: Some(file.stamp.modified_at),
            remote_version: None,
        },
        &Recorded {
            sort_title: &file.sort_title,
            number_label: file.number_label.as_deref(),
            sort_number: file.sort_number,
            details: &file.details,
            pages: &file.pages,
        },
    )
}

/// A scanned file's or a source item's content, for [`record_content`].
pub(crate) struct ContentRecord<'a> {
    /// `file` or `remote`.
    pub kind: &'static str,
    /// The column that names the content within its library.
    pub key_column: &'static str,
    pub key: &'a str,
    pub title: &'a str,
    pub format: &'static str,
    pub size: u64,
    pub hash: &'a str,
    pub cover: Option<&'a str>,
    /// Only a file has one.
    pub modified_at: Option<i64>,
    /// Only a source's item has one.
    pub remote_version: Option<&'a str>,
}

/// Records new or changed content and its publication. Content known by the
/// same key keeps its publication id.
pub(crate) fn record_content(
    tx: &Transaction<'_>,
    library_id: i64,
    series_id: i64,
    content: &ContentRecord<'_>,
    recorded: &Recorded<'_>,
) -> Result<()> {
    let ContentRecord {
        kind, key_column, ..
    } = content;
    let page_count = (!recorded.pages.is_empty()).then_some(recorded.pages.len() as i64);
    let existing: Option<(i64, i64)> = tx
        .query_row(
            &format!(
                "SELECT id, publication_id FROM content
                 WHERE library_id = ?1 AND {key_column} = ?2 AND kind = '{kind}'"
            ),
            params![library_id, content.key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;

    let (content_id, publication_id) = match existing {
        Some((content_id, publication_id)) => {
            tx.execute(
                "UPDATE publication SET series_id = ?2, title = ?3, format = ?4, page_count = ?5, available = 1, cover = ?6
                 WHERE id = ?1",
                params![publication_id, series_id, content.title, content.format, page_count, content.cover],
            )?;
            tx.execute(
                "UPDATE content SET size = ?2, hash = ?3, modified_at = ?4, remote_version = ?5
                 WHERE id = ?1",
                params![
                    content_id,
                    content.size as i64,
                    content.hash,
                    content.modified_at,
                    content.remote_version
                ],
            )?;
            tx.execute("DELETE FROM page WHERE content_id = ?1", [content_id])?;
            (content_id, publication_id)
        }
        None => {
            tx.execute(
                "INSERT INTO publication (series_id, title, format, page_count, cover) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![series_id, content.title, content.format, page_count, content.cover],
            )?;
            let publication_id = tx.last_insert_rowid();
            tx.execute(
                &format!(
                    "INSERT INTO content (publication_id, library_id, kind, {key_column}, size, hash, modified_at, remote_version)
                     VALUES (?1, ?2, '{kind}', ?3, ?4, ?5, ?6, ?7)"
                ),
                params![
                    publication_id,
                    library_id,
                    content.key,
                    content.size as i64,
                    content.hash,
                    content.modified_at,
                    content.remote_version
                ],
            )?;
            (tx.last_insert_rowid(), publication_id)
        }
    };

    record_details(tx, publication_id, content_id, recorded)
}

/// What [`record_details`] writes, from a scanned file or a source's item.
pub(crate) struct Recorded<'a> {
    pub sort_title: &'a str,
    pub number_label: Option<&'a str>,
    pub sort_number: Option<f64>,
    pub details: &'a PublicationDetails,
    pub pages: &'a [PageRecord],
}

/// Writes a recorded publication's metadata, contributors and page index,
/// then applies its edits and refreshes its search entry.
pub(crate) fn record_details(
    tx: &Transaction<'_>,
    publication_id: i64,
    content_id: i64,
    recorded: &Recorded<'_>,
) -> Result<()> {
    let details = recorded.details;
    tx.execute(
        "UPDATE publication SET number_label = ?2, sort_number = ?3, summary = ?4, publisher = ?5,
             language = ?6, published = ?7, reading_direction = ?8, sort_title = ?9
         WHERE id = ?1",
        params![
            publication_id,
            recorded.number_label,
            recorded.sort_number,
            details.summary,
            details.publisher,
            details.language,
            details.published,
            details.reading_direction,
            recorded.sort_title
        ],
    )?;
    tx.execute(
        "DELETE FROM contributor WHERE publication_id = ?1",
        [publication_id],
    )?;
    let mut insert_contributor = tx.prepare(
        "INSERT INTO contributor (publication_id, position, name, role) VALUES (?1, ?2, ?3, ?4)",
    )?;
    for (position, c) in details.contributors.iter().enumerate() {
        insert_contributor.execute(params![publication_id, position as i64, c.name, c.role])?;
    }

    edits::apply(tx, publication_id)?;
    index_for_search(tx, publication_id)?;

    let mut insert = tx.prepare(
        "INSERT INTO page (content_id, page_index, entry_name, data_offset, compressed_size, size, compression)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?;
    for (index, page) in recorded.pages.iter().enumerate() {
        insert.execute(params![
            content_id,
            index as i64,
            page.entry_name,
            page.data_offset as i64,
            page.compressed_size as i64,
            page.size as i64,
            page.compression
        ])?;
    }
    Ok(())
}

#[cfg(test)]
mod public_catalog_migration_tests {
    use super::*;

    const OLD: &str = "https://chek.page/extensions/index.json";
    const NEW: &str = "https://extensions.chek.page/index.json";

    /// A database as a server before the public catalog left it, changed by
    /// `before`, then brought up to date.
    fn upgraded(before: &str) -> Vec<(String, Option<String>)> {
        let conn = Connection::open_in_memory().expect("a database");
        let moved = MIGRATIONS
            .iter()
            .position(|sql| sql.contains(NEW))
            .expect("the migration that lists the public catalog");
        for sql in &MIGRATIONS[..moved] {
            conn.execute_batch(sql).expect("an earlier migration");
        }
        conn.execute_batch(before)
            .expect("the server's own changes");
        conn.execute_batch(MIGRATIONS[moved])
            .expect("the migration");
        let mut rows = conn
            .prepare("SELECT url, fetched_at FROM extension_repository WHERE owner_id IS NULL ORDER BY id")
            .expect("a query");
        rows.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("rows")
            .collect::<std::result::Result<_, _>>()
            .expect("repositories")
    }

    /// The old address lists nothing, so a server still on it would offer
    /// no sites. It moves to the public catalog, unread, so the server
    /// reads the new address at its next start.
    #[test]
    fn a_server_on_the_old_address_lists_the_public_catalog() {
        let read = r#"UPDATE extension_repository SET "index" = '{}', fetched_at = '2026-01-01T00:00:00Z'"#;
        assert_eq!(upgraded(read), [(NEW.to_owned(), None)]);
    }

    #[test]
    fn a_server_whose_admin_removed_the_repository_stays_without_one() {
        assert_eq!(upgraded("DELETE FROM extension_repository"), []);
    }

    #[test]
    fn a_server_that_already_lists_the_public_catalog_is_left_alone() {
        let added = format!(
            "INSERT INTO extension_repository (url, fetched_at) VALUES ('{NEW}', '2026-01-01T00:00:00Z')"
        );
        assert_eq!(
            upgraded(&added),
            [
                (OLD.to_owned(), None),
                (NEW.to_owned(), Some("2026-01-01T00:00:00Z".to_owned())),
            ]
        );
    }
}
