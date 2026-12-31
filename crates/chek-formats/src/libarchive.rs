//! CBR and CB7: comics in RAR or 7-Zip archives, read through libarchive.
//! Their entries are compressed, often as one solid stream, so a page can't be
//! read from an offset the way CBZ and CBT pages are. Each page is found by
//! walking the archive's headers to its entry instead.

use std::cell::RefCell;
use std::fs::File;
use std::path::Path;
use std::rc::Rc;

use compress_tools::{ArchiveContents, ArchiveIteratorBuilder};

use crate::cbz::is_page;
use crate::epub::MAX_XML_BYTES;
use crate::metadata::{self, Metadata};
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
    check_names(path)?;
    // libarchive reports each header to the filter, which keeps the names and
    // lets only `ComicInfo.xml` through to be decompressed.
    let listed = Rc::new(RefCell::new(Vec::new()));
    let seen = Rc::clone(&listed);
    let entries = ArchiveIteratorBuilder::new(File::open(path)?)
        .decoder(lossy)
        .filter(move |name, stat| {
            let size = u64::try_from(stat.st_size).unwrap_or(0);
            let mut seen = seen.borrow_mut();
            if seen.len() <= MAX_ARCHIVE_ENTRIES {
                seen.push((name.to_owned(), size));
            }
            name.eq_ignore_ascii_case("ComicInfo.xml") && size <= MAX_XML_BYTES
        })
        .build()?;

    // Only the first ComicInfo.xml counts. A second one's bytes must not run
    // on from the first's.
    let mut comic_info: Option<Vec<u8>> = None;
    let mut matches = 0usize;
    for content in entries {
        match content {
            ArchiveContents::StartOfEntry(..) => {
                matches += 1;
                if matches == 1 {
                    comic_info = Some(Vec::new());
                }
            }
            ArchiveContents::DataChunk(chunk) if matches == 1 => {
                if let Some(xml) = &mut comic_info
                    && xml.len() + chunk.len() <= MAX_XML_BYTES as usize
                {
                    xml.extend_from_slice(&chunk);
                }
            }
            ArchiveContents::Err(e) => return Err(e.into()),
            _ => {}
        }
    }

    let listed = listed.take();
    if listed.len() > MAX_ARCHIVE_ENTRIES {
        return Err(FormatError::TooManyEntries {
            limit: MAX_ARCHIVE_ENTRIES,
        });
    }
    let mut pages: Vec<PageEntry> = listed
        .into_iter()
        .filter(|(name, size)| *size > 0 && is_page(name))
        .map(|(name, size)| PageEntry {
            name,
            data_offset: 0,
            compressed_size: size,
            size,
            compression: Compression::Archive,
        })
        .collect();
    pages.sort_by(|a, b| natural_cmp(&a.name, &b.name));
    let metadata = comic_info
        .map(|xml| metadata::comic_info(&xml))
        .unwrap_or_default();
    Ok((pages, metadata))
}

/// Reads one entry by name, walking the archive up to it.
pub(crate) fn read_entry(path: &Path, page: &PageEntry) -> Result<Vec<u8>, FormatError> {
    // The server may have been restarted in another locale since the file
    // was indexed, so the names are checked on every read.
    check_names(path)?;
    let wanted = page.name.clone();
    let entries = ArchiveIteratorBuilder::new(File::open(path)?)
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

/// Walks the archive's headers once through the wrapper's checked path.
/// libarchive converts entry names through the process's locale; in one that
/// isn't UTF-8, such as the "C" locale of a bare container, it has no name to
/// give for an entry with letters outside ASCII. In any locale it has none
/// for a name that isn't Unicode at all. The iterator used to read the
/// archive would crash the process on that, so the name is caught here first
/// and the file fails with what to do.
fn check_names(path: &Path) -> Result<(), FormatError> {
    match compress_tools::list_archive_files_with_encoding(File::open(path)?, lossy) {
        Ok(_) => Ok(()),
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

/// Entry names that aren't UTF-8 are kept readable rather than failing the
/// archive; reading a page decodes names the same way, so lookups still match.
fn lossy(bytes: &[u8]) -> compress_tools::Result<String> {
    Ok(String::from_utf8_lossy(bytes).into_owned())
}
