//! Places a solid 7-Zip comic can be read from besides its start.
//!
//! 7-Zip compresses on several processor cores by starting its LZMA2 stream
//! afresh every so often, at its usual settings every 64 MB. Nothing after
//! such a place refers to what came before it, so a page far into the book
//! can be had by decompressing from the nearest one. libarchive always starts
//! at the beginning.
//!
//! Archives packed any other way have no [`Index`] and are left to libarchive.

use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::Path;

use liblzma::read::XzDecoder;
use liblzma::stream::{Filters, Stream};
use sevenz_rust2::{Archive, Password};

use crate::MAX_ARCHIVE_ENTRIES;
use crate::libarchive::is_7z;

const LZMA2: &[u8] = &[0x21];
/// The largest dictionary read here, 64 MB, as 7-Zip's highest setting uses.
/// Each open archive holds one in memory.
const MAX_DICTIONARY: u8 = 28;
/// What reading an archive's header may use, in KiB.
const HEADER_MEMORY_KB: usize = 64 * 1024;
/// Places closer together than this aren't worth telling apart.
const MIN_APART: u64 = 1024 * 1024;

/// The entries of a 7-Zip archive and the places to read them from.
pub(crate) struct Index {
    entries: Vec<Entry>,
    /// In order, each at a later entry than the one before.
    starts: Vec<Start>,
}

pub(crate) struct Entry {
    pub name: String,
    pub size: u64,
    crc: Option<u32>,
    /// Where its bytes start, in all the blocks' contents end to end.
    at: u64,
}

struct Start {
    /// The first entry that starts here or later.
    entry: usize,
    /// The place in the blocks' contents end to end.
    at: u64,
    /// The place in the file.
    packed: u64,
    /// The size of the dictionary, as LZMA2 writes it.
    dictionary: u8,
}

impl Index {
    /// `None` when the archive holds anything this does not read.
    pub(crate) fn open(path: &Path) -> Option<Self> {
        let mut file = BufReader::new(File::open(path).ok()?);
        let mut magic = [0; 6];
        file.read_exact(&mut magic).ok()?;
        if !is_7z(&magic) {
            return None;
        }
        let archive =
            Archive::read_with_memory_limit(&mut file, &Password::empty(), HEADER_MEMORY_KB)
                .ok()?;
        if archive.files.len() > MAX_ARCHIVE_ENTRIES {
            return None;
        }

        let mut entries = Vec::with_capacity(archive.files.len());
        let mut ends = vec![0u64; archive.blocks.len()];
        let mut at = 0u64;
        let mut last_block = 0;
        for (index, file) in archive.files.iter().enumerate() {
            let size = if file.has_stream { file.size } else { 0 };
            entries.push(Entry {
                name: file.name.clone(),
                size,
                crc: file.has_crc.then_some(file.crc as u32),
                at,
            });
            if file.has_stream {
                let block = (*archive.stream_map.file_block_index.get(index)?)?;
                if block < last_block {
                    return None;
                }
                last_block = block;
                at = at.checked_add(size)?;
                *ends.get_mut(block)? = at;
            }
        }

        let mut starts: Vec<Start> = Vec::new();
        let mut begins = 0u64;
        for (index, block) in archive.blocks.iter().enumerate() {
            let [coder] = block.coders.as_slice() else {
                return None;
            };
            let &[dictionary] = coder.properties() else {
                return None;
            };
            if coder.encoder_method_id() != LZMA2 || dictionary > MAX_DICTIONARY {
                return None;
            }
            if begins.checked_add(block.get_unpack_size()) != Some(ends[index]) {
                return None;
            }
            let stream = *archive
                .stream_map
                .block_first_pack_stream_index()
                .get(index)?;
            let packed = archive
                .pack_pos()
                .checked_add(sevenz_rust2::SIGNATURE_HEADER_SIZE)?
                .checked_add(*archive.stream_map.pack_stream_offsets().get(stream)?)?;
            let packed = packed..packed.checked_add(*archive.pack_sizes().get(stream)?)?;
            for (packed, unpacked) in fresh_starts(&mut file, packed).ok()? {
                let at = begins + unpacked;
                let entry = entries.partition_point(|e| e.at < at);
                // Of two places with the same next entry, the later is nearer.
                if starts.last().is_some_and(|s| s.entry == entry) {
                    starts.pop();
                }
                starts.push(Start {
                    entry,
                    at,
                    packed,
                    dictionary,
                });
            }
            begins = ends[index];
        }
        starts.retain(|s| s.entry < entries.len());
        starts
            .first()
            .is_some_and(|s| s.entry == 0)
            .then_some(Self { entries, starts })
    }

    pub(crate) fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// The entries that are read from the same place as this one.
    pub(crate) fn run(&self, entry: usize) -> Range<usize> {
        let next = self.starts.partition_point(|s| s.entry <= entry);
        let end = self
            .starts
            .get(next)
            .map_or(self.entries.len(), |s| s.entry);
        // The first place is at entry 0, so there is always one before.
        self.starts[next - 1].entry..end
    }

    /// Starts to decompress the run that an entry is in.
    pub(crate) fn open_run(&self, path: &Path, entry: usize) -> io::Result<Run> {
        let next = self.starts.partition_point(|s| s.entry <= entry);
        let start = &self.starts[next - 1];
        let mut filters = Filters::new();
        filters.lzma2_properties(&[start.dictionary])?;
        let stream = Stream::new_raw_decoder(&filters)?;
        let mut file = File::open(path)?;
        file.seek(SeekFrom::Start(start.packed))?;
        Ok(Run {
            content: XzDecoder::new_stream(file, stream),
            at: start.at,
        })
    }
}

/// A run being decompressed.
pub(crate) struct Run {
    content: XzDecoder<File>,
    at: u64,
}

impl Run {
    /// An entry's bytes. Entries are read in order, and ones passed over are
    /// decompressed on the way. `None` when the bytes aren't the ones that
    /// were packed.
    pub(crate) fn read(&mut self, entry: &Entry) -> io::Result<Option<Vec<u8>>> {
        let ahead = entry.at - self.at;
        let passed = io::copy(&mut (&mut self.content).take(ahead), &mut io::sink())?;
        if passed < ahead {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let mut bytes = vec![0; entry.size as usize];
        self.content.read_exact(&mut bytes)?;
        self.at = entry.at + entry.size;
        let whole = entry.crc.is_none_or(|crc| crc32fast::hash(&bytes) == crc);
        Ok(whole.then_some(bytes))
    }
}

/// Where an LZMA2 stream starts afresh, in the file and in its contents. Only
/// the few bytes ahead of each chunk are read: a control byte, then the
/// chunk's sizes less one.
fn fresh_starts(file: &mut BufReader<File>, stream: Range<u64>) -> io::Result<Vec<(u64, u64)>> {
    let mut starts: Vec<(u64, u64)> = Vec::new();
    let (mut packed, mut unpacked) = (stream.start, 0u64);
    file.seek(SeekFrom::Start(packed))?;
    while packed < stream.end {
        let mut head = [0; 6];
        file.read_exact(&mut head[..1])?;
        let control = head[0];
        let (head_len, packed_len, unpacked_len) = match control {
            1 | 2 => {
                file.read_exact(&mut head[1..3])?;
                let len = u64::from(u16::from_be_bytes([head[1], head[2]])) + 1;
                (3, len, len)
            }
            0x80.. => {
                // New properties add a byte.
                let head_len = if control >= 0xc0 { 6 } else { 5 };
                file.read_exact(&mut head[1..head_len])?;
                let high = u64::from(control & 0x1f) << 16;
                let unpacked_len = high + u64::from(u16::from_be_bytes([head[1], head[2]])) + 1;
                let packed_len = u64::from(u16::from_be_bytes([head[3], head[4]])) + 1;
                (head_len as u64, packed_len, unpacked_len)
            }
            // The end, or not LZMA2.
            _ => break,
        };
        let fresh = control == 1 || control >= 0xe0;
        if fresh
            && starts
                .last()
                .is_none_or(|(_, at)| unpacked - at >= MIN_APART)
        {
            starts.push((packed, unpacked));
        }
        file.seek_relative(packed_len as i64)?;
        packed += head_len + packed_len;
        unpacked += unpacked_len;
    }
    Ok(starts)
}
