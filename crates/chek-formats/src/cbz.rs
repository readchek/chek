use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use zip::CompressionMethod;

use crate::epub::{MAX_XML_BYTES, read_entry};
use crate::metadata::{self, Metadata};
use crate::{Compression, FormatError, MAX_ARCHIVE_ENTRIES, PageEntry, natural_cmp};

const IMAGE_EXTENSIONS: [&str; 7] = ["jpg", "jpeg", "png", "webp", "gif", "avif", "jxl"];

/// Lists the archive's images in reading order and reads its `ComicInfo.xml`.
/// Entries the server can't read back directly (encrypted, or compressed with
/// anything but deflate) are left out so every indexed page can be served
/// from its offset.
pub(crate) fn inspect(path: &Path) -> Result<(Vec<PageEntry>, Metadata), FormatError> {
    let file = File::open(path)?;
    let length = file.metadata()?.len();
    let mut archive = zip::ZipArchive::new(BufReader::new(file))?;
    if archive.len() > MAX_ARCHIVE_ENTRIES {
        return Err(FormatError::TooManyEntries {
            limit: MAX_ARCHIVE_ENTRIES,
        });
    }

    let mut pages = Vec::new();
    let mut comic_info = None;
    for i in 0..archive.len() {
        let entry = archive.by_index_raw(i)?;
        // A name that isn't valid text can't be a page we'd want to show.
        let Ok(name) = entry.name() else {
            continue;
        };
        if name.eq_ignore_ascii_case("ComicInfo.xml") {
            comic_info = Some(name.into_owned());
            continue;
        }
        // An empty entry is no image, whatever its name.
        if entry.is_dir() || entry.encrypted() || entry.size() == 0 || !is_page(&name) {
            continue;
        }
        let compression = match entry.compression() {
            CompressionMethod::Stored => Compression::Stored,
            CompressionMethod::Deflated => Compression::Deflated,
            _ => continue,
        };
        let Some(data_offset) = entry.data_start() else {
            continue;
        };
        // A damaged directory can point past the end of the file. Such a
        // page could never be served, so it is left out like the others.
        if data_offset
            .checked_add(entry.compressed_size())
            .is_none_or(|end| end > length)
        {
            continue;
        }
        pages.push(PageEntry {
            name: name.into_owned(),
            data_offset,
            compressed_size: entry.compressed_size(),
            size: entry.size(),
            compression,
        });
    }
    pages.sort_by(|a, b| natural_cmp(&a.name, &b.name));
    // Pages are what make the archive readable, so a ComicInfo.xml that
    // can't be read leaves the metadata empty instead of failing the file.
    let metadata = comic_info
        .and_then(|name| {
            read_entry(&mut archive, &name, MAX_XML_BYTES)
                .ok()
                .flatten()
        })
        .map(|xml| metadata::comic_info(&xml))
        .unwrap_or_default();
    Ok((pages, metadata))
}

pub(crate) fn is_page(name: &str) -> bool {
    // macOS archivers add resource forks that look like images.
    if name.starts_with("__MACOSX/") || name.rsplit('/').next().is_some_and(|f| f.starts_with('.'))
    {
        return false;
    }
    name.rsplit_once('.')
        .is_some_and(|(_, ext)| IMAGE_EXTENSIONS.iter().any(|e| ext.eq_ignore_ascii_case(e)))
}
