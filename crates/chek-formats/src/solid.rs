//! Keeps the solid RAR and 7-Zip comics being read open between pages.
//!
//! Their entries are packed as one stream, where page 150 can only be reached
//! by decompressing the 149 before it. Starting over for every page made the
//! last pages of a 370 MB comic take 20 seconds each. So an archive being
//! read keeps a thread that holds its place: it hands out the page asked
//! for, decompresses a few of the next ones, and waits there for the reader
//! to catch up.
//!
//! This only ever makes reading faster. When an archive can't be read this
//! way [`read`] gives up, and the caller reads the page on its own.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use compress_tools::{ArchiveContents, ArchiveIteratorBuilder};

use crate::cbz::is_page;
use crate::libarchive::{self, check_names_once, lossy};
use crate::sevenz::Index;
use crate::{MAX_ENTRY_BYTES, PageEntry};

/// Archives kept open at once. Opening another closes the one that was read
/// least recently.
const MAX_OPEN: usize = 4;
/// Decompressed pages kept for each open archive.
const MAX_KEPT_BYTES: usize = 16 * 1024 * 1024;
/// Pages decompressed ahead of the last one asked for.
const AHEAD: usize = 8;
/// Pages kept from before one that was asked for after going past it, since
/// someone turning back will want those next.
const BEHIND: usize = 4;
/// How long an archive stays open after its last page was read.
const IDLE: Duration = Duration::from_secs(5 * 60);

/// A file as it was when it was opened, so a replaced file is opened anew.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct FileKey {
    path: PathBuf,
    size: u64,
    modified: SystemTime,
}

impl FileKey {
    pub(crate) fn of(path: &Path) -> std::io::Result<Self> {
        let metadata = std::fs::metadata(path)?;
        Ok(Self {
            path: path.to_owned(),
            size: metadata.len(),
            modified: metadata.modified()?,
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

/// The open archives, the one read last at the end.
static OPEN: Mutex<Vec<Arc<Archive>>> = Mutex::new(Vec::new());

struct Archive {
    key: FileKey,
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    /// Entries being waited for, and by how many.
    wanted: HashMap<String, usize>,
    /// Decompressed entries, oldest first.
    kept: VecDeque<Kept>,
    /// The place in the archive of every entry seen so far. Of entries with
    /// the same name, the first is the page.
    places: HashMap<String, usize>,
    /// How many entries this walk has gone past.
    at: usize,
    /// The furthest place in this walk that was asked for.
    reached: Option<usize>,
    /// Entries that can't be had this way.
    missing: HashSet<String>,
    last_read: Option<Instant>,
    /// Set when the archive can't be read this way at all.
    unreadable: bool,
    /// Set when a newer archive took this one's place. It still answers
    /// whoever is waiting.
    closing: bool,
    /// Set when the thread is gone, so nothing more will be read.
    ended: bool,
}

struct Kept {
    name: String,
    bytes: Arc<Vec<u8>>,
    read: bool,
}

impl State {
    fn kept(&self, name: &str) -> bool {
        self.kept.iter().any(|k| k.name == name)
    }

    fn passed(&self, name: &str) -> bool {
        self.places.get(name).is_some_and(|place| *place < self.at)
    }

    /// Entries waited for that are neither here nor known to be missing.
    fn outstanding(&self) -> impl Iterator<Item = &String> {
        self.wanted
            .keys()
            .filter(|name| !self.kept(name) && !self.missing.contains(*name))
    }

    /// Keeps an entry, dropping others to stay within the limit: those
    /// already read first, then the oldest. One being waited for stays.
    fn keep(&mut self, name: String, bytes: Vec<u8>) {
        self.kept.push_back(Kept {
            name,
            bytes: Arc::new(bytes),
            read: false,
        });
        let mut total: usize = self.kept.iter().map(|k| k.bytes.len()).sum();
        while total > MAX_KEPT_BYTES {
            // The newest stays too, as it is what comes next.
            let older = self.kept.len() - 1;
            let droppable = |k: &Kept| !self.wanted.contains_key(&k.name);
            let found = self
                .kept
                .iter()
                .take(older)
                .position(|k| k.read && droppable(k))
                .or_else(|| self.kept.iter().take(older).position(droppable));
            let Some(dropped) = found.and_then(|index| self.kept.remove(index)) else {
                break;
            };
            total -= dropped.bytes.len();
        }
    }

    fn unread_bytes(&self) -> usize {
        self.kept
            .iter()
            .filter(|k| !k.read)
            .map(|k| k.bytes.len())
            .sum()
    }
}

/// What the thread does after an entry.
#[derive(PartialEq, Eq)]
enum Next {
    GoOn,
    StartOver,
    Close,
}

/// Whether each entry of an archive can be decompressed by itself, as a
/// RAR's header says. Such an archive gains nothing from staying open.
fn entries_stand_alone(path: &Path) -> std::io::Result<bool> {
    let mut start = Vec::with_capacity(64);
    File::open(path)?.take(64).read_to_end(&mut start)?;
    Ok(is_plain_rar(&start).unwrap_or(false))
}

/// `None` when the bytes aren't a RAR's start.
fn is_plain_rar(start: &[u8]) -> Option<bool> {
    if let Some(rest) = start.strip_prefix(b"Rar!\x1a\x07\x01\x00") {
        // RAR 5: a checksum, then numbers of seven bits a byte. The header's
        // size, type (1 for the archive's own) and flags, the size of its
        // extra area when the first flag is set, and the archive's flags.
        let mut bytes = rest.get(4..)?.iter();
        let mut number = || {
            let mut value = 0u64;
            for shift in (0..64).step_by(7) {
                let byte = bytes.next()?;
                value |= u64::from(byte & 0x7f) << shift;
                if byte & 0x80 == 0 {
                    return Some(value);
                }
            }
            None
        };
        let (_size, kind, flags) = (number()?, number()?, number()?);
        if flags & 1 != 0 {
            number()?;
        }
        Some(kind == 1 && number()? & 4 == 0)
    } else {
        // RAR 4: a checksum, type 0x73 for the archive's own, and flags.
        let rest = start.strip_prefix(b"Rar!\x1a\x07\x00")?;
        let flags = u16::from_le_bytes([*rest.get(3)?, *rest.get(4)?]);
        Some(rest[2] == 0x73 && flags & 8 == 0)
    }
}

/// A page from an open archive, opening it first if needed. `None` when it
/// can't be read this way, or reading it alone is as fast.
pub(crate) fn read(path: &Path, page: &PageEntry) -> Option<Vec<u8>> {
    if entries_stand_alone(path).ok()? {
        return None;
    }
    let key = FileKey::of(path).ok()?;
    // An archive can close between being found here and being asked.
    for _ in 0..3 {
        let archive = open(&key)?;
        if let Some(answer) = archive.page(&page.name) {
            return answer
                .filter(|bytes| bytes.len() as u64 == page.size)
                .map(|bytes| bytes.to_vec());
        }
    }
    None
}

fn open(key: &FileKey) -> Option<Arc<Archive>> {
    let mut open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
    open.retain(|a| !a.state().ended);
    if let Some(index) = open.iter().position(|a| a.key == *key) {
        let archive = open.remove(index);
        open.push(Arc::clone(&archive));
        return Some(archive);
    }
    let archive = Arc::new(Archive {
        key: key.clone(),
        state: Mutex::new(State {
            last_read: Some(Instant::now()),
            ..State::default()
        }),
        changed: Condvar::new(),
    });
    let reading = Arc::clone(&archive);
    thread::Builder::new()
        .name("comic-archive".to_owned())
        .spawn(move || {
            // Runs even if the reading panics, so nobody waits forever.
            let _ended = Ended(&reading);
            reading.run();
        })
        .ok()?;
    while open.len() >= MAX_OPEN {
        let oldest = open.remove(0);
        oldest.state().closing = true;
        oldest.changed.notify_all();
    }
    open.push(Arc::clone(&archive));
    Some(archive)
}

struct Ended<'a>(&'a Archive);

impl Drop for Ended<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state();
        state.ended = true;
        // The list of open archives may hold this one until the next read.
        state.kept.clear();
        drop(state);
        self.0.changed.notify_all();
    }
}

impl Archive {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits for an entry. `None` when the archive has closed, `Some(None)`
    /// when the entry can't be read.
    fn page(&self, name: &str) -> Option<Option<Arc<Vec<u8>>>> {
        let mut state = self.state();
        *state.wanted.entry(name.to_owned()).or_default() += 1;
        self.changed.notify_all();
        let answer = loop {
            if let Some(kept) = state.kept.iter_mut().find(|k| k.name == name) {
                kept.read = true;
                let bytes = Arc::clone(&kept.bytes);
                let place = state.places.get(name).copied();
                state.reached = state.reached.max(place);
                break Some(Some(bytes));
            }
            if state.unreadable || state.missing.contains(name) {
                break Some(None);
            }
            if state.ended {
                break None;
            }
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        };
        state.last_read = Some(Instant::now());
        if let Some(waiting) = state.wanted.get_mut(name) {
            *waiting -= 1;
            if *waiting == 0 {
                state.wanted.remove(name);
            }
        }
        drop(state);
        // The thread may have been waiting for this page to be read.
        self.changed.notify_all();
        answer
    }

    fn run(self: &Arc<Self>) {
        // On failure the page is read without this, which says why.
        if check_names_once(&self.key).is_err() {
            self.state().unreadable = true;
            return;
        }
        let mut index = Index::open(&self.key.path);
        loop {
            {
                let mut state = self.state();
                state.at = 0;
                state.reached = None;
                // libarchive decides what an entry is called, and counts them
                // its own way.
                let known = |name: &String| {
                    index
                        .iter()
                        .flat_map(Index::entries)
                        .any(|e| e.name == *name)
                };
                if index.is_some() && !state.outstanding().all(known) {
                    index = None;
                    state.places.clear();
                }
            }
            let walked = match &index {
                Some(index) => self.walk_runs(index),
                None => self.walk(),
            };
            let next = match walked {
                Next::GoOn => self.next(true),
                next => next,
            };
            if next == Next::Close {
                return;
            }
        }
    }

    /// Goes through the archive from its start. Ends with [`Next::GoOn`] at
    /// its end, or where it can't be read any further.
    fn walk(self: &Arc<Self>) -> Next {
        let Ok(file) = libarchive::open(&self.key.path) else {
            return Next::GoOn;
        };
        // libarchive gives the filter each entry's name and size, and skips
        // the ones it turns down.
        let archive = Arc::clone(self);
        let entries = ArchiveIteratorBuilder::new(file)
            .decoder(lossy)
            .filter(move |name, stat| {
                archive.takes(
                    name,
                    u64::try_from(stat.st_size).unwrap_or(u64::MAX),
                    usize::MAX,
                )
            })
            .build();
        let Ok(entries) = entries else {
            return Next::GoOn;
        };
        let mut current: Option<(String, u64, Vec<u8>)> = None;
        for content in entries {
            match content {
                ArchiveContents::StartOfEntry(name, stat) => {
                    let size = u64::try_from(stat.st_size).unwrap_or(0);
                    current = Some((name, size, Vec::with_capacity(size as usize)));
                }
                ArchiveContents::DataChunk(chunk) => {
                    if let Some((_, size, bytes)) = &mut current {
                        // One byte too many is enough to tell a bad entry,
                        // whose bytes aren't worth holding.
                        let room = (*size as usize + 1).saturating_sub(bytes.len());
                        bytes.extend_from_slice(&chunk[..chunk.len().min(room)]);
                    }
                }
                ArchiveContents::EndOfEntry => {
                    if let Some((name, size, bytes)) = current.take() {
                        let mut state = self.state();
                        if bytes.len() as u64 == size {
                            state.keep(name, bytes);
                        } else {
                            state.missing.insert(name);
                        }
                        drop(state);
                        self.changed.notify_all();
                    }
                    match self.next(false) {
                        Next::GoOn => {}
                        next => return next,
                    }
                }
                ArchiveContents::Err(_) => break,
            }
        }
        if let Some((name, ..)) = current {
            self.state().missing.insert(name);
            // Nothing else wakes whoever waits for the entry that failed.
            self.changed.notify_all();
        }
        Next::GoOn
    }

    /// Goes through a 7-Zip archive by its index, decompressing only the runs
    /// that hold an entry to take.
    fn walk_runs(&self, index: &Index) -> Next {
        let entries = index.entries();
        let mut at = 0;
        while at < entries.len() {
            let run = index.run(at);
            at = run.end;
            let mut reader = None;
            for place in run.clone() {
                let entry = &entries[place];
                if !self.takes(&entry.name, entry.size, run.end) {
                    continue;
                }
                let read = match &mut reader {
                    Some(reader) => Ok(reader),
                    None => index
                        .open_run(&self.key.path, place)
                        .map(|opened| reader.insert(opened)),
                }
                .and_then(|reader| reader.read(entry));
                let mut state = self.state();
                let failed = read.is_err();
                match read {
                    Ok(Some(bytes)) => state.keep(entry.name.clone(), bytes),
                    Ok(None) => {
                        state.missing.insert(entry.name.clone());
                    }
                    // Nor can what follows it in this run be read.
                    Err(_) => {
                        for (place, entry) in run
                            .clone()
                            .zip(&entries[run.clone()])
                            .skip(place - run.start)
                        {
                            if *state.places.entry(entry.name.clone()).or_insert(place) == place {
                                state.missing.insert(entry.name.clone());
                            }
                        }
                        state.at = run.end;
                    }
                }
                drop(state);
                self.changed.notify_all();
                match self.next(false) {
                    Next::GoOn => {}
                    next => return next,
                }
                if failed {
                    break;
                }
            }
        }
        Next::GoOn
    }

    /// Whether to decompress an entry: one being waited for, or one of the
    /// pages around it. Pages from before one that's waited for are only worth
    /// having when it's read on from them, so when it comes before `run_end`.
    fn takes(&self, name: &str, size: u64, run_end: usize) -> bool {
        let mut state = self.state();
        let place = state.at;
        state.at += 1;
        if *state.places.entry(name.to_owned()).or_insert(place) != place {
            return false;
        }
        if state.missing.contains(name) {
            return false;
        }
        let wanted = state.wanted.contains_key(name);
        if wanted {
            state.reached = Some(place);
        }
        if state.kept(name) {
            return false;
        }
        if size > MAX_ENTRY_BYTES {
            state.missing.insert(name.to_owned());
            drop(state);
            self.changed.notify_all();
            return false;
        }
        if wanted {
            return true;
        }
        let soon_after = state
            .reached
            .is_some_and(|at| (at..=at + AHEAD).contains(&place));
        let mut nobody_waits = true;
        let mut just_before = false;
        for name in state.outstanding() {
            nobody_waits = false;
            just_before |= state
                .places
                .get(name)
                .is_some_and(|next| (place..=place + BEHIND).contains(next) && *next < run_end);
        }
        // With nobody waiting, a page that is taken brings the walk to a
        // stop after it, where skipping pages would run on to the end.
        (soon_after || just_before || nobody_waits)
            && size <= MAX_KEPT_BYTES as u64
            && is_page(name)
    }

    /// Decides what to do after an entry, waiting while enough pages are
    /// ready. At the end of the archive, what is still waited for and was
    /// never passed isn't there.
    fn next(&self, at_end: bool) -> Next {
        let mut state = self.state();
        loop {
            let (passed, ahead): (Vec<String>, Vec<String>) = state
                .outstanding()
                .cloned()
                .partition(|name| state.passed(name));
            if !ahead.is_empty() {
                if !at_end {
                    return Next::GoOn;
                }
                state.missing.extend(ahead);
                self.changed.notify_all();
                continue;
            }
            if !passed.is_empty() {
                return Next::StartOver;
            }
            if state.closing {
                // Under the lock, so nobody starts to wait in between.
                state.ended = true;
                return Next::Close;
            }
            let ahead = state
                .at
                .saturating_sub(state.reached.map_or(0, |at| at + 1));
            if !at_end && ahead < AHEAD && state.unread_bytes() < MAX_KEPT_BYTES / 2 {
                return Next::GoOn;
            }
            let idle = state.last_read.map_or(Duration::ZERO, |at| at.elapsed());
            let Some(left) = IDLE.checked_sub(idle).filter(|left| !left.is_zero()) else {
                state.closing = true;
                continue;
            };
            state = self
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::is_plain_rar;

    /// Header bytes as RAR 7 writes them, and RAR 4's by its format notes.
    #[test]
    fn tells_solid_rars_from_plain_ones() {
        let solid = include_bytes!("../tests/corpus/solid/30-pages.cbr");
        assert_eq!(is_plain_rar(solid), Some(false));
        let plain = include_bytes!("../tests/corpus/solid/3-pages-not-solid.cbr");
        assert_eq!(is_plain_rar(plain), Some(true));
        assert_eq!(
            is_plain_rar(b"Rar!\x1a\x07\0\xcf\x90\x73\0\0\x0d\0"),
            Some(true)
        );
        assert_eq!(
            is_plain_rar(b"Rar!\x1a\x07\0\xcf\x90\x73\x08\0\x0d\0"),
            Some(false)
        );
        assert_eq!(
            is_plain_rar(include_bytes!("../tests/corpus/solid/30-pages.cb7")),
            None
        );
    }
}
