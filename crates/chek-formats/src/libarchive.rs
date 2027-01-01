//! CBR and CB7: comics in RAR or 7-Zip archives, read through libarchive.
//! Their entries are compressed, often as one solid stream, so a page can't be
//! read from an offset the way CBZ and CBT pages are. Each page is found by
//! walking the archive to its entry instead, which `solid` keeps from
//! happening for every page.

use std::collections::VecDeque;
use std::fs::File;
use std::io::Cursor;
use std::path::Path;
use std::sync::{LazyLock, Mutex, PoisonError};

use compress_tools::{ArchiveContents, ArchiveEntryInfo, ArchiveIteratorBuilder};

use crate::cbz::is_page;
use crate::epub::MAX_XML_BYTES;
use crate::metadata::{self, Metadata};
use crate::rar;
use crate::solid::FileKey;
use crate::{
    Compression, FormatError, MAX_ARCHIVE_ENTRIES, MAX_ENTRY_BYTES, PageEntry, natural_cmp,
};

pub(crate) fn is_rar(magic: &[u8]) -> bool {
    // RAR 4 continues with 0x00 and RAR 5 with 0x01 0x00.
    magic.starts_with(b"Rar!\x1a\x07")
}

pub(crate) fn is_7z(magic: &[u8]) -> bool {
    magic.starts_with(b"7z\xbc\xaf\x27\x1c")
}

/// Lists the archive's images in reading order and reads its `ComicInfo.xml`.
pub(crate) fn inspect(path: &Path) -> Result<(Vec<PageEntry>, Metadata), FormatError> {
    let key = FileKey::of(path)?;
    let listed = list(path)?;
    remember_names(key);
    if listed.len() > MAX_ARCHIVE_ENTRIES {
        return Err(FormatError::TooManyEntries {
            limit: MAX_ARCHIVE_ENTRIES,
        });
    }
    // Only the first ComicInfo.xml counts. Most comics have none, and then
    // the archive isn't walked again to find out.
    let comic_info = if listed.iter().any(|e| is_comic_info(&e.path, e.size)) {
        Some(read_comic_info(path)?)
    } else {
        None
    };
    let mut pages: Vec<PageEntry> = listed
        .into_iter()
        .filter(|entry| entry.size > 0 && is_page(&entry.path))
        .map(|entry| PageEntry {
            name: entry.path,
            data_offset: 0,
            compressed_size: entry.size,
            size: entry.size,
            compression: Compression::Archive,
        })
        .collect();
    pages.sort_by(|a, b| natural_cmp(&a.name, &b.name));
    let metadata = comic_info
        .map(|xml| metadata::comic_info(&xml))
        .unwrap_or_default();
    Ok((pages, metadata))
}

fn is_comic_info(name: &str, size: u64) -> bool {
    name.eq_ignore_ascii_case("ComicInfo.xml") && size <= MAX_XML_BYTES
}

/// The bytes of the archive's first `ComicInfo.xml`.
fn read_comic_info(path: &Path) -> Result<Vec<u8>, FormatError> {
    let entries = ArchiveIteratorBuilder::new(open(path)?)
        .decoder(lossy)
        .filter(|name, stat| is_comic_info(name, u64::try_from(stat.st_size).unwrap_or(0)))
        .build()?;
    let mut xml = Vec::new();
    for content in entries {
        match content {
            ArchiveContents::DataChunk(chunk) => {
                if xml.len() + chunk.len() <= MAX_XML_BYTES as usize {
                    xml.extend_from_slice(&chunk);
                }
            }
            ArchiveContents::EndOfEntry => break,
            ArchiveContents::Err(e) => return Err(e.into()),
            ArchiveContents::StartOfEntry(..) => {}
        }
    }
    Ok(xml)
}

/// Reads one entry by name, walking the archive up to it.
pub(crate) fn read_entry(path: &Path, page: &PageEntry) -> Result<Vec<u8>, FormatError> {
    // The server may have been restarted in another locale since the file
    // was indexed, so the names are checked on every read.
    check_names_once(&FileKey::of(path)?)?;
    let wanted = page.name.clone();
    let entries = ArchiveIteratorBuilder::new(open(path)?)
        .decoder(lossy)
        .filter(move |name, _| name == wanted)
        .build()?;
    let mut out: Option<Vec<u8>> = None;
    for content in entries {
        match content {
            ArchiveContents::StartOfEntry(..) => {
                out = Some(Vec::with_capacity(page.size.min(MAX_ENTRY_BYTES) as usize));
            }
            ArchiveContents::DataChunk(chunk) => {
                let Some(bytes) = &mut out else { continue };
                // An entry larger than the index says means the file changed.
                if (bytes.len() + chunk.len()) as u64 > page.size {
                    return Err(FormatError::Truncated);
                }
                bytes.extend_from_slice(&chunk);
            }
            ArchiveContents::EndOfEntry => break,
            ArchiveContents::Err(e) => return Err(e.into()),
        }
    }
    match out {
        Some(bytes) if bytes.len() as u64 == page.size => Ok(bytes),
        _ => Err(FormatError::Truncated),
    }
}

/// How many files' names are remembered as readable.
const MAX_REMEMBERED: usize = 1024;

/// Files whose names this process, and so this locale, has read.
static READABLE: Mutex<VecDeque<FileKey>> = Mutex::new(VecDeque::new());

fn remember_names(key: FileKey) {
    let mut readable = READABLE.lock().unwrap_or_else(PoisonError::into_inner);
    if readable.len() >= MAX_REMEMBERED {
        readable.pop_front();
    }
    readable.push_back(key);
}

/// Checks an archive's names, unless this process has already read them.
/// That takes [`list`]ing it, except for a RAR whose headers show that its
/// names can be read, since listing a solid RAR decompresses all of it.
pub(crate) fn check_names_once(key: &FileKey) -> Result<(), FormatError> {
    if READABLE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(key)
    {
        return Ok(());
    }
    let readable = rar::names(key.path())
        .is_some_and(|names| names.iter().all(|name| name.is_ascii()) || reads_unicode_names());
    if !readable {
        list(key.path())?;
    }
    remember_names(key.clone());
    Ok(())
}

/// Whether names with letters outside ASCII can be read in this process's
/// locale, found out by listing an archive of one such name.
fn reads_unicode_names() -> bool {
    static READS: LazyLock<bool> = LazyLock::new(|| {
        errno::set_errno(errno::Errno(0));
        let archive = Cursor::new(include_bytes!("unicode-name.rar"));
        compress_tools::list_archive_entries_with_encoding(archive, lossy).is_ok()
    });
    *READS
}

/// Lists the archive's entries through the wrapper's checked path.
/// libarchive converts entry names through the process's locale; in one that
/// isn't UTF-8, such as the "C" locale of a bare container, it has no name to
/// give for an entry with letters outside ASCII. In any locale it has none
/// for a name that isn't Unicode at all. The iterator used to read the
/// archive would crash the process on that, so the name is caught here first
/// and the file fails with what to do.
fn list(path: &Path) -> Result<Vec<ArchiveEntryInfo>, FormatError> {
    match compress_tools::list_archive_entries_with_encoding(open(path)?, lossy) {
        Ok(entries) => Ok(entries),
        Err(e) if e.to_string().contains("unreadable filename") => {
            Err(FormatError::Invalid(if locale_is_utf8() {
                "an entry's name isn't valid Unicode, so the archive can't be read; pack it again"
            } else {
                "an entry's name can't be read in the server's locale; start the server with LC_ALL=C.UTF-8"
            }))
        }
        Err(e) => Err(e.into()),
    }
}

/// Whether the environment asks for a UTF-8 locale, read the way the C
/// library does: the first of these variables that is set decides.
fn locale_is_utf8() -> bool {
    ["LC_ALL", "LC_CTYPE", "LANG"]
        .into_iter()
        .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
        .is_some_and(|value| {
            let value = value.to_ascii_lowercase();
            value.contains("utf-8") || value.contains("utf8")
        })
}

/// Opens an archive for libarchive to read.
///
/// For a name it can't read, libarchive looks at the thread's last error, and
/// ends the whole process if that was running out of memory. An archive read
/// earlier can have left that behind, so it's cleared first.
pub(crate) fn open(path: &Path) -> std::io::Result<File> {
    let file = File::open(path)?;
    errno::set_errno(errno::Errno(0));
    Ok(file)
}

/// Entry names that aren't UTF-8 are kept readable rather than failing the
/// archive; reading a page decodes names the same way, so lookups still match.
pub(crate) fn lossy(bytes: &[u8]) -> compress_tools::Result<String> {
    Ok(String::from_utf8_lossy(bytes).into_owned())
}
