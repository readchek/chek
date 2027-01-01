//! Folder scanning for Chek libraries.
//!
//! A scan walks a library's folder, skips files whose size and modification
//! time haven't changed, and records the rest in the catalog. Scans run on a
//! few blocking threads, always fewer than the machine's cores, so serving
//! pages stays fast while a scan runs.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::UNIX_EPOCH;

use chek_catalog::{
    Catalog, CatalogError, ContributorRecord, FileStamp, PageRecord, PublicationDetails,
    ScanFailure, ScannedFile,
};
use chek_formats::Format;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tracing::{debug, info, warn};

mod kavita;
mod komga;

pub use chek_kavita::{KavitaConfig, KavitaError};
pub use chek_komga::{Client as HttpClient, KomgaAuth, KomgaConfig, KomgaError, http_client};

/// How a source library reaches its source, stored with the library as JSON.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum SourceConfig {
    Komga(KomgaConfig),
    Kavita(KavitaConfig),
    Extension(ExtensionSource),
}

/// A library of series followed through an installed extension. The server
/// runs extensions, so it syncs these libraries itself rather than through
/// [`scan`].
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionSource {
    pub extension_id: String,
    /// The admin whose install the library runs on.
    pub user_id: i64,
}

impl SourceConfig {
    /// Checks that the source answers with these settings. Extensions are
    /// checked by the server, against the install.
    pub async fn check(&self, http: &HttpClient) -> Result<(), SourceError> {
        match self {
            SourceConfig::Komga(config) => {
                chek_komga::Komga::new(http.clone(), config)?
                    .check()
                    .await?;
            }
            SourceConfig::Kavita(config) => {
                chek_kavita::Kavita::new(http.clone(), config)?
                    .check()
                    .await?;
            }
            SourceConfig::Extension(_) => {}
        }
        Ok(())
    }
}

/// A source server that couldn't be read, with the message its client gives.
#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    #[error("{0}")]
    Komga(#[from] KomgaError),
    #[error("{0}")]
    Kavita(#[from] KavitaError),
}

impl SourceError {
    /// Whether the source says the item is gone, rather than unreachable.
    pub fn is_not_found(&self) -> bool {
        matches!(
            self,
            SourceError::Komga(KomgaError::NotFound(_))
                | SourceError::Kavita(KavitaError::NotFound(_))
        )
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ScanError {
    #[error("library {0} does not exist")]
    UnknownLibrary(i64),
    #[error("library {0} is not a folder library")]
    NotAFolder(i64),
    #[error("library {0} is already being scanned")]
    AlreadyScanning(i64),
    #[error("cannot read the library folder {path}: {source}")]
    Root { path: PathBuf, source: io::Error },
    #[error("cannot create the covers folder {path}: {source}")]
    CoversDir { path: PathBuf, source: io::Error },
    #[error("library {0}'s source settings can't be read")]
    SourceConfig(i64),
    #[error("library {0} runs on an extension, which the server syncs")]
    ExtensionSource(i64),
    #[error("{0}")]
    Source(#[from] SourceError),
    #[error(transparent)]
    Catalog(#[from] CatalogError),
    #[error("scan task failed: {0}")]
    Task(#[from] tokio::task::JoinError),
}

impl From<KomgaError> for ScanError {
    fn from(e: KomgaError) -> Self {
        ScanError::Source(e.into())
    }
}

impl From<KavitaError> for ScanError {
    fn from(e: KavitaError) -> Self {
        ScanError::Source(e.into())
    }
}

/// What a finished scan did.
#[derive(Debug, Default, Clone)]
pub struct ScanReport {
    pub files_seen: usize,
    pub files_recorded: usize,
    pub files_unchanged: usize,
    pub files_failed: usize,
    /// Each file or source item that couldn't be read, and why. The scan
    /// stores these with the library.
    pub failures: Vec<ScanFailure>,
}

impl ScanReport {
    fn fail(&mut self, path: impl Into<String>, reason: impl ToString) {
        self.files_failed += 1;
        self.failures.push(ScanFailure {
            path: path.into(),
            reason: reason.to_string(),
        });
    }
}

/// How many files a scan reads at once: one fewer than the cores, at least one.
pub fn default_scan_workers() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get().saturating_sub(1).max(1))
}

#[derive(Debug, Clone)]
pub struct ScanOptions {
    /// How many files to read at once.
    pub workers: usize,
    /// Where cover thumbnails are written, named by the file's content hash.
    pub covers_dir: PathBuf,
    /// Reaches source libraries' servers.
    pub http: HttpClient,
}

/// The size and modification time of a file on disk, comparable with what a
/// scan recorded.
pub fn file_stamp(path: &Path) -> io::Result<FileStamp> {
    let metadata = fs::metadata(path)?;
    Ok(FileStamp {
        size: metadata.len(),
        modified_at: metadata
            .modified()?
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64),
    })
}

/// Scans a folder library, or syncs a source library, and records what it
/// finds. Files or items that fail to read are logged, skipped and listed
/// with the library as its scan failures; the scan only fails if the folder
/// or source itself can't be read or the catalog can't be written.
pub async fn scan(
    catalog: Arc<Catalog>,
    library_id: i64,
    options: ScanOptions,
) -> Result<ScanReport, ScanError> {
    let library = {
        let catalog = catalog.clone();
        tokio::task::spawn_blocking(move || catalog.library(library_id)).await??
    };
    let library = library.ok_or(ScanError::UnknownLibrary(library_id))?;
    let target = match (library.root_path, library.source_config) {
        (Some(root), _) => Target::Folder(PathBuf::from(root)),
        (None, Some(config)) => {
            match serde_json::from_str(&config).map_err(|_| ScanError::SourceConfig(library_id))? {
                SourceConfig::Komga(config) => {
                    Target::Komga(chek_komga::Komga::new(options.http.clone(), &config)?)
                }
                SourceConfig::Kavita(config) => {
                    Target::Kavita(chek_kavita::Kavita::new(options.http.clone(), &config)?)
                }
                SourceConfig::Extension(_) => return Err(ScanError::ExtensionSource(library_id)),
            }
        }
        (None, None) => return Err(ScanError::NotAFolder(library_id)),
    };

    let began = {
        let catalog = catalog.clone();
        tokio::task::spawn_blocking(move || catalog.begin_scan(library_id)).await??
    };
    if !began {
        return Err(ScanError::AlreadyScanning(library_id));
    }

    let guard = library_lock(library_id).lock_owned().await;
    let result = match target {
        Target::Folder(root) => run(catalog.clone(), library_id, root, options).await,
        Target::Komga(_) | Target::Kavita(_) => {
            sync_source(catalog.clone(), library_id, target, options).await
        }
    };
    // A scan that failed as a whole says nothing about single files, so the
    // last list stands.
    let result = match result {
        Ok(report) => {
            let catalog = catalog.clone();
            let failures = report.failures.clone();
            tokio::task::spawn_blocking(move || catalog.set_scan_failures(library_id, &failures))
                .await?
                .map(|()| report)
                .map_err(ScanError::from)
        }
        Err(e) => Err(e),
    };
    drop(guard);
    let error = result.as_ref().err().map(ToString::to_string);
    let finished = {
        let catalog = catalog.clone();
        tokio::task::spawn_blocking(move || catalog.finish_scan(library_id, error.as_deref()))
            .await?
    };
    let report = result?;
    finished?;
    info!(
        library_id,
        seen = report.files_seen,
        recorded = report.files_recorded,
        unchanged = report.files_unchanged,
        failed = report.files_failed,
        "scan finished"
    );
    Ok(report)
}

enum Target {
    Folder(PathBuf),
    Komga(chek_komga::Komga),
    Kavita(chek_kavita::Kavita),
}

async fn sync_source(
    catalog: Arc<Catalog>,
    library_id: i64,
    target: Target,
    options: ScanOptions,
) -> Result<ScanReport, ScanError> {
    {
        let covers_dir = options.covers_dir.clone();
        tokio::task::spawn_blocking(move || fs::create_dir_all(covers_dir))
            .await?
            .map_err(|source| ScanError::CoversDir {
                path: options.covers_dir.clone(),
                source,
            })?;
    }
    match target {
        Target::Komga(komga) => komga::sync(catalog, library_id, komga, options).await,
        Target::Kavita(kavita) => kavita::sync(catalog, library_id, kavita, options).await,
        Target::Folder(_) => unreachable!("folders are scanned, not synced"),
    }
}

/// Serializes scans and added files per library. A scan marks every file it
/// didn't list at its start as unavailable, so a file recorded while it runs
/// would be hidden until the next scan.
fn library_lock(library_id: i64) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: LazyLock<Mutex<HashMap<i64, Arc<tokio::sync::Mutex<()>>>>> =
        LazyLock::new(Default::default);
    LOCKS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(library_id)
        .or_default()
        .clone()
}

#[derive(Debug, thiserror::Error)]
pub enum AddFileError {
    #[error("library {0} does not exist")]
    UnknownLibrary(i64),
    #[error("library {0} is not a folder library")]
    NotAFolder(i64),
    #[error("{0} is not an EPUB, PDF, CBZ, CBR, CB7 or CBT file")]
    Unsupported(String),
    #[error("cannot create the covers folder {path}: {source}")]
    CoversDir { path: PathBuf, source: io::Error },
    #[error("cannot read {path}: {source}")]
    File { path: String, source: FileError },
    #[error(transparent)]
    Catalog(#[from] CatalogError),
    #[error("task failed: {0}")]
    Task(#[from] tokio::task::JoinError),
}

/// Records one file already in a folder library, such as an upload, and
/// returns its publication id. Waits for a running scan of the library to
/// finish first.
pub async fn add_file(
    catalog: Arc<Catalog>,
    library_id: i64,
    relative_path: String,
    options: ScanOptions,
) -> Result<i64, AddFileError> {
    let _guard = library_lock(library_id).lock_owned().await;
    tokio::task::spawn_blocking(move || {
        let library = catalog
            .library(library_id)?
            .ok_or(AddFileError::UnknownLibrary(library_id))?;
        let root = PathBuf::from(
            library
                .root_path
                .ok_or(AddFileError::NotAFolder(library_id))?,
        );
        let path = root.join(&relative_path);
        let format = chek_formats::detect(&path)
            .map_err(|e| AddFileError::File {
                path: relative_path.clone(),
                source: e.into(),
            })?
            .ok_or_else(|| AddFileError::Unsupported(relative_path.clone()))?;
        fs::create_dir_all(&options.covers_dir).map_err(|source| AddFileError::CoversDir {
            path: options.covers_dir.clone(),
            source,
        })?;
        let outcome = match scan_file_guarded(
            &catalog,
            library_id,
            &root,
            &options.covers_dir,
            &path,
            relative_path.clone(),
            format,
        ) {
            Ok(outcome) => {
                catalog.set_scan_failure(library_id, &relative_path, None)?;
                outcome
            }
            Err(FileError::Catalog(e)) => return Err(e.into()),
            Err(source) => {
                // The file stays in the folder, so it is listed with the
                // files the library's scans couldn't read.
                catalog.set_scan_failure(library_id, &relative_path, Some(&source.to_string()))?;
                return Err(AddFileError::File {
                    path: relative_path,
                    source,
                });
            }
        };
        let publication_id = catalog
            .publication_at(library_id, &relative_path)?
            .ok_or_else(|| AddFileError::Unsupported(relative_path))?;
        // The file is as recorded, but a scan may have missed it since, such
        // as while its drive was away.
        if let FileOutcome::Unchanged = outcome {
            catalog.mark_available(publication_id)?;
        }
        Ok(publication_id)
    })
    .await?
}

async fn run(
    catalog: Arc<Catalog>,
    library_id: i64,
    root: PathBuf,
    options: ScanOptions,
) -> Result<ScanReport, ScanError> {
    {
        let covers_dir = options.covers_dir.clone();
        tokio::task::spawn_blocking(move || fs::create_dir_all(covers_dir))
            .await?
            .map_err(|source| ScanError::CoversDir {
                path: options.covers_dir.clone(),
                source,
            })?;
    }
    let (unchanged, changed, unlisted) = {
        let root = root.clone();
        let catalog = catalog.clone();
        tokio::task::spawn_blocking(move || {
            let stamps = catalog.file_stamps(library_id)?;
            list_candidates(&root, &stamps)
        })
        .await??
    };

    let mut report = ScanReport {
        files_seen: unchanged.len() + unlisted.len(),
        files_unchanged: unchanged.len(),
        ..ScanReport::default()
    };
    for failure in unlisted {
        report.fail(failure.path, failure.reason);
    }
    // Only files that read count as present. A recorded file that can no
    // longer be read is marked unavailable, like a missing one, rather than
    // served from a page index that no longer describes it.
    let mut seen: HashSet<String> = unchanged.into_iter().collect();
    let permits = Arc::new(Semaphore::new(options.workers.max(1)));
    let covers_dir = Arc::new(options.covers_dir);
    let mut tasks = JoinSet::new();

    for (path, relative_path) in changed {
        let permit = permits
            .clone()
            .acquire_owned()
            .await
            .expect("semaphore is never closed");
        let catalog = catalog.clone();
        let root = root.clone();
        let covers_dir = covers_dir.clone();
        tasks.spawn_blocking(move || {
            let _permit = permit;
            let outcome = read_candidate(
                &catalog,
                library_id,
                &root,
                &covers_dir,
                &path,
                relative_path.clone(),
            );
            (relative_path, outcome)
        });
        // Drain finished tasks as we go so results don't pile up.
        while let Some(done) = tasks.try_join_next() {
            tally(&mut report, &mut seen, done?)?;
        }
    }
    while let Some(done) = tasks.join_next().await {
        tally(&mut report, &mut seen, done?)?;
    }

    tokio::task::spawn_blocking(move || catalog.set_availability(library_id, &seen)).await??;
    Ok(report)
}

enum FileOutcome {
    Recorded,
    Unchanged,
}

#[derive(Debug, thiserror::Error)]
pub enum FileError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Format(#[from] chek_formats::FormatError),
    #[error(transparent)]
    Catalog(#[from] CatalogError),
    #[error("{0}")]
    WrongContents(String),
    #[error("reading the file crashed the reader ({0}); please report it with the file")]
    Crashed(String),
}

/// Counts a file a worker finished. `None` is a file that turned out not to
/// be a publication, which the scan doesn't count.
fn tally(
    report: &mut ScanReport,
    seen: &mut HashSet<String>,
    (relative_path, outcome): (String, Option<Result<FileOutcome, FileError>>),
) -> Result<(), ScanError> {
    let Some(outcome) = outcome else {
        return Ok(());
    };
    report.files_seen += 1;
    match outcome {
        Ok(FileOutcome::Recorded) => {
            report.files_recorded += 1;
            seen.insert(relative_path);
        }
        Ok(FileOutcome::Unchanged) => {
            report.files_unchanged += 1;
            seen.insert(relative_path);
        }
        // A catalog failure would fail every later file too, so stop the scan.
        Err(FileError::Catalog(e)) => return Err(e.into()),
        Err(e) => {
            warn!(path = %relative_path, error = %e, "skipping file");
            report.fail(relative_path, e);
        }
    }
    Ok(())
}

/// Checks that a changed file's bytes are what its extension claims and
/// reads it. `None` is a `.zip` that holds no book, which isn't a failure.
/// A panic anywhere in the reading is that file's error, so one file that
/// trips a bug in a parser is skipped like any damaged file instead of
/// ending the scan for every file after it.
fn read_candidate(
    catalog: &Catalog,
    library_id: i64,
    root: &Path,
    covers_dir: &Path,
    path: &Path,
    relative_path: String,
) -> Option<Result<FileOutcome, FileError>> {
    guarded(|| {
        let format = match chek_formats::detect(path) {
            Ok(Some(format)) => format,
            // A `.zip` is only read when it holds a FictionBook, so any
            // other one, whole or damaged, is simply not a book.
            Ok(None) | Err(_) if is_plain_zip(path) => return None,
            Ok(None) => {
                let claimed = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .and_then(Format::from_extension)?;
                return Some(Err(FileError::WrongContents(wrong_contents(claimed))));
            }
            Err(e) => return Some(Err(e.into())),
        };
        Some(scan_file(
            catalog,
            library_id,
            root,
            covers_dir,
            path,
            relative_path,
            format,
        ))
    })
}

/// Runs the reading of one file, with a panic turned into that file's error.
fn guarded(
    read: impl FnOnce() -> Option<Result<FileOutcome, FileError>>,
) -> Option<Result<FileOutcome, FileError>> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(read))
        .unwrap_or_else(|panic| Some(Err(FileError::Crashed(panic_message(panic)))))
}

/// [`scan_file`], with a panic while reading turned into that file's error.
fn scan_file_guarded(
    catalog: &Catalog,
    library_id: i64,
    root: &Path,
    covers_dir: &Path,
    path: &Path,
    relative_path: String,
    format: Format,
) -> Result<FileOutcome, FileError> {
    guarded(|| {
        Some(scan_file(
            catalog,
            library_id,
            root,
            covers_dir,
            path,
            relative_path,
            format,
        ))
    })
    .expect("a file with a format is always read")
}

fn panic_message(panic: Box<dyn std::any::Any + Send>) -> String {
    panic
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic.downcast_ref::<&str>().copied())
        .unwrap_or("no message")
        .to_owned()
}

/// The start of the hidden name an upload is received under, next to its
/// destination.
pub const UPLOAD_PREFIX: &str = ".chek-upload-";

/// Longer than any upload takes, so a file this old was left by a server
/// that stopped mid-upload.
const STALE_UPLOAD: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// Whether a file name is one an upload is received under: the prefix,
/// sixteen lowercase hex digits and a format's name. Nothing else is ever
/// removed.
fn is_upload_name(name: &str) -> bool {
    const FORMATS: [Format; 11] = [
        Format::Epub,
        Format::Pdf,
        Format::Cbz,
        Format::Cbt,
        Format::Cbr,
        Format::Cb7,
        Format::Mobi,
        Format::Azw3,
        Format::Fb2,
        Format::Txt,
        Format::Markdown,
    ];
    name.strip_prefix(UPLOAD_PREFIX)
        .and_then(|rest| rest.split_once('.'))
        .is_some_and(|(id, extension)| {
            id.len() == 16
                && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                && FORMATS.iter().any(|f| f.as_str() == extension)
        })
}

/// Removes an upload's temporary file once it is a day old. An upload
/// removes its own when it ends, unless the server is killed first.
fn remove_stale_upload(path: &Path) {
    let old = fs::symlink_metadata(path)
        .ok()
        .filter(fs::Metadata::is_file)
        .and_then(|m| m.modified().ok())
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age > STALE_UPLOAD);
    if old {
        match fs::remove_file(path) {
            Ok(()) => info!(path = %path.display(), "removed an upload left unfinished"),
            Err(e) => {
                warn!(path = %path.display(), error = %e, "cannot remove an unfinished upload");
            }
        }
    }
}

/// The relative paths of files that are unchanged since they were recorded.
type Unchanged = Vec<String>;
/// Files to read, with their paths relative to the root.
type Changed = Vec<(PathBuf, String)>;

/// Walks the folder and sorts each file with a supported extension into
/// unchanged, when its size and modification time are the ones in `stamps`,
/// or changed. An unchanged file is never opened, so rescanning a library
/// where nothing changed only lists its folders. Paths that can't be listed
/// or named come back as failures. Hidden files and folders are skipped,
/// and symlinks are not followed so a library can't reach outside its
/// folder.
fn list_candidates(
    root: &Path,
    stamps: &HashMap<String, FileStamp>,
) -> Result<(Unchanged, Changed, Vec<ScanFailure>), ScanError> {
    fs::read_dir(root).map_err(|source| ScanError::Root {
        path: root.to_owned(),
        source,
    })?;

    let mut unchanged = Vec::new();
    let mut changed = Vec::new();
    let mut failures = Vec::new();
    let mut fail = |path: String, reason: String| {
        warn!(path = %path, error = %reason, "skipping file");
        failures.push(ScanFailure { path, reason });
    };
    let walker = walkdir::WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            if e.depth() > 0 && is_upload_name(&name) {
                remove_stale_upload(e.path());
            }
            e.depth() == 0 || !name.starts_with('.')
        });
    for entry in walker {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                let path = e
                    .path()
                    .map_or_else(|| root.display().to_string(), |p| lossy_relative(root, p));
                fail(path, format!("cannot be listed: {e}"));
                continue;
            }
        };
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.into_path();
        let supported = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| Format::from_extension(e).is_some());
        if !supported {
            continue;
        }
        let Some(relative_path) = relative(root, &path) else {
            fail(
                lossy_relative(root, &path),
                "its name isn't valid UTF-8; rename the file".to_owned(),
            );
            continue;
        };
        match stamps.get(&relative_path) {
            Some(recorded) if file_stamp(&path).is_ok_and(|stamp| stamp == *recorded) => {
                unchanged.push(relative_path);
            }
            _ => changed.push((path, relative_path)),
        }
    }
    Ok((unchanged, changed, failures))
}

fn is_plain_zip(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
}

/// Why a file named like a book was left out: its bytes aren't that format.
fn wrong_contents(claimed: Format) -> String {
    let kind = match claimed {
        Format::Txt | Format::Markdown => {
            return "the file is not text; it holds binary data or an encoding other than UTF-8"
                .to_owned();
        }
        Format::Fb2 => "a FictionBook, or a ZIP holding one",
        Format::Epub => "an EPUB",
        Format::Pdf => "a PDF",
        Format::Mobi | Format::Azw3 => "a Kindle book",
        Format::Cbz | Format::Cbt | Format::Cbr | Format::Cb7 => {
            "a ZIP, RAR, 7-Zip or tar comic archive"
        }
    };
    format!("the file's contents are not {kind}; it may be damaged, empty or cut short")
}

/// A path under `root` for a message, with bytes that aren't UTF-8 replaced.
fn lossy_relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace(std::path::MAIN_SEPARATOR, "/")
}

fn relative(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let parts: Option<Vec<&str>> = rel.components().map(|c| c.as_os_str().to_str()).collect();
    Some(parts?.join("/"))
}

fn scan_file(
    catalog: &Catalog,
    library_id: i64,
    root: &Path,
    covers_dir: &Path,
    path: &Path,
    relative_path: String,
    format: Format,
) -> Result<FileOutcome, FileError> {
    let stamp = file_stamp(path)?;
    if catalog.file_stamp(library_id, &relative_path)? == Some(stamp) {
        return Ok(FileOutcome::Unchanged);
    }

    debug!(path = %relative_path, "reading file");
    let inspection = chek_formats::inspect(path, format)?;
    let hash = hash_file(path)?;
    // A file with these bytes that has left the library was moved or
    // renamed to here: it stays the same publication, so places in it are
    // kept. A copy whose original is still there is a book of its own.
    catalog.adopt_moved_file(library_id, &hash, &relative_path, |known| {
        !root.join(known).exists()
    })?;
    let cover = make_cover(covers_dir, path, format, &inspection.pages, &hash);
    let metadata = inspection.metadata;
    let (series_key, series_title) = match &metadata.series {
        Some(name) => metadata_series(name),
        None => series_for(root, path, &relative_path),
    };
    let title = metadata.title.unwrap_or_else(|| {
        path.file_stem().map_or_else(
            || relative_path.clone(),
            |s| s.to_string_lossy().into_owned(),
        )
    });
    let sort_number = metadata
        .number
        .as_deref()
        .and_then(chek_formats::leading_number);

    catalog.record_file(
        library_id,
        &ScannedFile {
            relative_path,
            series_key,
            series_sort_title: chek_formats::natural_key(&series_title),
            series_title,
            sort_title: chek_formats::natural_key(&title),
            title,
            format: format.as_str(),
            stamp,
            hash,
            cover,
            number_label: metadata.number,
            sort_number,
            details: PublicationDetails {
                summary: metadata.summary,
                publisher: metadata.publisher,
                language: metadata.language,
                published: metadata.published,
                reading_direction: metadata.reading_direction.map(|d| d.as_str().to_owned()),
                contributors: metadata
                    .contributors
                    .into_iter()
                    .map(|c| ContributorRecord {
                        name: c.name,
                        role: c.role.as_str().to_owned(),
                    })
                    .collect(),
            },
            pages: inspection
                .pages
                .into_iter()
                .map(|p| PageRecord {
                    entry_name: p.name,
                    data_offset: p.data_offset,
                    compressed_size: p.compressed_size,
                    size: p.size,
                    compression: p.compression.as_str(),
                })
                .collect(),
        },
    )?;
    Ok(FileOutcome::Recorded)
}

/// A series named in a file's metadata groups every file with that name in
/// the library, wherever it sits. Names match ignoring case, and the key
/// starts with `/`, which no folder's relative path does.
fn metadata_series(name: &str) -> (String, String) {
    (format!("/series/{}", name.to_lowercase()), name.to_owned())
}

/// Without a series in its metadata, a file's series is the folder it sits in. A file at the library root is a
/// series of its own, keyed by its path, since it has no folder to group by.
fn series_for(root: &Path, path: &Path, relative_path: &str) -> (String, String) {
    match relative_path.rsplit_once('/') {
        Some((folder, _)) => {
            let title = path
                .parent()
                .filter(|p| *p != root)
                .and_then(|p| p.file_name())
                .map_or_else(|| folder.to_owned(), |n| n.to_string_lossy().into_owned());
            (folder.to_owned(), title)
        }
        None => {
            let title = path.file_stem().map_or_else(
                || relative_path.to_owned(),
                |s| s.to_string_lossy().into_owned(),
            );
            (relative_path.to_owned(), title)
        }
    }
}

/// Makes the cover thumbnail unless one already exists for this content, and
/// returns its name. A cover that fails is logged and left out; it never fails
/// the file.
fn make_cover(
    covers_dir: &Path,
    path: &Path,
    format: Format,
    pages: &[chek_formats::PageEntry],
    hash: &str,
) -> Option<String> {
    let target = covers_dir.join(format!("{hash}.jpg"));
    if target.exists() {
        return Some(hash.to_owned());
    }
    match chek_formats::cover_thumbnail(path, format, pages) {
        Ok(Some(jpeg)) => save_cover(covers_dir, hash, &jpeg),
        Ok(None) => None,
        Err(e) => {
            warn!(path = %path.display(), error = %e, "could not make cover");
            None
        }
    }
}

/// Writes a cover thumbnail as `name` and returns the name, or `None` when it
/// can't be saved. Writes then renames, so a reader never sees half a cover.
/// Each writer has a partial file of its own: two files with the same bytes
/// are often read at once, and sharing one left the slower with no cover.
pub fn save_cover(covers_dir: &Path, name: &str, jpeg: &[u8]) -> Option<String> {
    static WRITERS: AtomicU64 = AtomicU64::new(0);
    let writer = WRITERS.fetch_add(1, Ordering::Relaxed);
    let partial = covers_dir.join(format!("{name}.{}-{writer}.partial", std::process::id()));
    let target = covers_dir.join(format!("{name}.jpg"));
    match fs::write(&partial, jpeg).and_then(|()| fs::rename(&partial, &target)) {
        Ok(()) => Some(name.to_owned()),
        Err(e) => {
            // Nothing else would ever clear it.
            let _ = fs::remove_file(&partial);
            warn!(cover = %target.display(), error = %e, "could not save cover");
            None
        }
    }
}

fn hash_file(path: &Path) -> io::Result<String> {
    let mut hasher = blake3::Hasher::new();
    hasher.update_reader(File::open(path)?)?;
    Ok(hasher.finalize().to_hex().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A parser that panics on one file fails that file, even a `.zip`,
    /// which is otherwise passed over when it isn't a book.
    #[test]
    fn a_crash_reading_one_file_is_that_files_failure() {
        let mut report = ScanReport::default();
        let mut seen = HashSet::new();
        let outcome = guarded(|| panic!("parser bug"));
        tally(&mut report, &mut seen, ("notes.zip".to_owned(), outcome)).expect("the scan goes on");
        assert_eq!(report.files_seen, 1);
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.failures[0].path, "notes.zip");
        assert!(report.failures[0].reason.contains("parser bug"));
        // A file that didn't read doesn't count as present.
        assert!(seen.is_empty());
    }

    /// Files with the same bytes share a cover, and a scan reads several at
    /// once. Every writer must come away with the cover.
    #[test]
    fn the_same_cover_saved_at_once_is_saved_for_all() {
        let dir = tempfile::tempdir().unwrap();
        let jpeg = vec![7u8; 4 * 1024 * 1024];
        for round in 0..20 {
            let name = format!("cover{round}");
            let saved: Vec<Option<String>> = std::thread::scope(|scope| {
                let writers: Vec<_> = (0..8)
                    .map(|_| scope.spawn(|| save_cover(dir.path(), &name, &jpeg)))
                    .collect();
                writers.into_iter().map(|w| w.join().unwrap()).collect()
            });
            assert!(saved.iter().all(|s| s.as_deref() == Some(name.as_str())));
            assert_eq!(
                fs::read(dir.path().join(format!("{name}.jpg"))).unwrap(),
                jpeg
            );
        }
        // No partial file is left behind.
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 20);
    }

    #[test]
    fn only_an_uploads_own_name_is_cleared() {
        assert!(is_upload_name(".chek-upload-0011223344556677.cbz"));
        assert!(is_upload_name(".chek-upload-8899aabbccddeeff.markdown"));
        for name in [
            ".chek-upload-notes-of-mine.txt",
            ".chek-upload-0011223344556677.CBZ",
            ".chek-upload-00112233445566FF.cbz",
            ".chek-upload-0011223344556677.md",
            ".chek-upload-001122334455667.cbz",
            ".chek-upload-0011223344556677",
            "chek-upload-0011223344556677.cbz",
        ] {
            assert!(!is_upload_name(name), "{name}");
        }
    }
}
