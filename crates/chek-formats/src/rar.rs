//! The entry names of a RAR 5 archive, read from its headers.
//!
//! libarchive decompresses the whole of a solid RAR to list it. The headers
//! aren't compressed, and each says how far it is to the next. This tells
//! nothing about what the archive's contents are like, so importing a comic
//! still lists it through libarchive, which finds many damaged ones.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use crate::MAX_ARCHIVE_ENTRIES;

const SIGNATURE: &[u8; 8] = b"Rar!\x1a\x07\x01\x00";
/// RAR itself allows no longer headers.
const MAX_HEADER_BYTES: u64 = 2 * 1024 * 1024;

const ARCHIVE: u64 = 1;
const FILE: u64 = 2;
const SERVICE: u64 = 3;
const END: u64 = 5;

/// Every file's name, or `None` for anything but a whole, undamaged and
/// unencrypted RAR 5 archive with readable names.
pub(crate) fn names(path: &Path) -> Option<Vec<String>> {
    let mut file = BufReader::new(File::open(path).ok()?);
    let mut signature = [0; 8];
    file.read_exact(&mut signature).ok()?;
    if &signature != SIGNATURE {
        return None;
    }
    let mut names = Vec::new();
    // Comments and the like have headers too, so there are more than files.
    for _ in 0..MAX_ARCHIVE_ENTRIES * 2 {
        let mut checksum = [0; 4];
        file.read_exact(&mut checksum).ok()?;
        let mut sized = Vec::new();
        let size = loop {
            let mut byte = [0];
            file.read_exact(&mut byte).ok()?;
            sized.push(byte[0]);
            if sized.len() > 9 {
                return None;
            }
            if byte[0] & 0x80 == 0 {
                break number(&mut sized.as_slice())?;
            }
        };
        if size > MAX_HEADER_BYTES {
            return None;
        }
        let sized_len = sized.len();
        sized.resize(sized_len + size as usize, 0);
        file.read_exact(&mut sized[sized_len..]).ok()?;
        if crc32fast::hash(&sized) != u32::from_le_bytes(checksum) {
            return None;
        }

        let mut header = &sized[sized_len..];
        let kind = number(&mut header)?;
        let flags = number(&mut header)?;
        if flags & 1 != 0 {
            // The size of extra fields at the header's end.
            number(&mut header)?;
        }
        let data = if flags & 2 != 0 {
            number(&mut header)?
        } else {
            0
        };
        match kind {
            ARCHIVE | SERVICE => {}
            FILE => names.push(name(&mut header)?),
            END => return Some(names),
            _ => return None,
        }
        file.seek_relative(i64::try_from(data).ok()?).ok()?;
    }
    None
}

/// The name in a file's header, after the fields all headers share.
fn name(header: &mut &[u8]) -> Option<String> {
    let flags = number(header)?;
    // The size and attributes.
    number(header)?;
    number(header)?;
    // A time and a checksum, four bytes each.
    for flag in [2, 4] {
        if flags & flag != 0 {
            header.split_off(..4)?;
        }
    }
    // How it's compressed, and on what system.
    number(header)?;
    number(header)?;
    let len = usize::try_from(number(header)?).ok()?;
    let name = header.split_off(..len)?;
    let name = std::str::from_utf8(name).ok()?;
    (!name.is_empty() && !name.contains('\0')).then(|| name.to_owned())
}

/// A number of seven bits a byte, lowest first, each but the last marked.
pub(crate) fn number(bytes: &mut &[u8]) -> Option<u64> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = bytes.split_off_first()?;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}
