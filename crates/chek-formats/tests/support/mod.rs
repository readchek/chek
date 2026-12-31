//! Seed files, the damage done to them and the checks every read must pass.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use chek_formats::Format;

/// Longer than any read of a file this small takes, short enough that a
/// parser stuck in a loop fails the run instead of stalling it.
const CASE_TIMEOUT: Duration = Duration::from_secs(60);

pub const PNG: &[u8] = include_bytes!("../corpus/seeds/page.png");
pub const JPEG: &[u8] = include_bytes!("../corpus/seeds/page.jpg");

const COMIC_INFO: &str = "<?xml version=\"1.0\"?><ComicInfo><Title>Seed &amp; Co</Title>\
<Series>Fuzz</Series><Number>1.5</Number><Writer>A, B</Writer><Summary>Short</Summary>\
<Year>2020</Year><Month>2</Month><LanguageISO>en</LanguageISO>\
<Manga>YesAndRightToLeft</Manga><Pages><Page Image=\"0\"/></Pages></ComicInfo>";

pub struct Seed {
    pub name: &'static str,
    pub extension: &'static str,
    pub bytes: Vec<u8>,
    pub has_title: bool,
    pub has_cover: bool,
}

pub fn seeds() -> Vec<Seed> {
    let seed = |name, extension, bytes, has_title, has_cover| Seed {
        name,
        extension,
        bytes,
        has_title,
        has_cover,
    };
    vec![
        seed("cbz", "cbz", cbz(), true, true),
        seed("cbt-ustar", "cbt", cbt(TarNames::Ustar), true, true),
        seed("cbt-gnu", "cbt", cbt(TarNames::GnuLong), true, true),
        seed("cbt-pax", "cbt", cbt(TarNames::Pax), true, true),
        seed(
            "cbr",
            "cbr",
            include_bytes!("../corpus/seeds/seed.cbr").to_vec(),
            true,
            true,
        ),
        seed(
            "cb7-copy",
            "cb7",
            include_bytes!("../corpus/seeds/seed-copy.cb7").to_vec(),
            true,
            true,
        ),
        seed(
            "cb7-lzma",
            "cb7",
            include_bytes!("../corpus/seeds/seed-lzma.cb7").to_vec(),
            true,
            true,
        ),
        seed("epub3", "epub", epub(true), true, true),
        seed("epub2", "epub", epub(false), true, true),
        seed("pdf", "pdf", pdf(), true, true),
        seed("mobi", "mobi", mobi(6), true, true),
        seed("azw3", "mobi", mobi(8), true, true),
        seed("fb2", "fb2", fb2("utf-8"), true, true),
        seed("fb2-1251", "fb2", fb2("windows-1251"), true, true),
        seed("fbz", "fbz", fbz(), true, true),
        seed("txt", "txt", txt(), true, false),
        seed("markdown", "md", markdown(), true, false),
    ]
}

pub fn zip_of(entries: &[(&str, &[u8], bool)]) -> Vec<u8> {
    use zip::write::SimpleFileOptions;
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, bytes, deflate) in entries {
        let method = if *deflate {
            zip::CompressionMethod::Deflated
        } else {
            zip::CompressionMethod::Stored
        };
        writer
            .start_file(
                *name,
                SimpleFileOptions::default().compression_method(method),
            )
            .unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn cbz() -> Vec<u8> {
    zip_of(&[
        ("ComicInfo.xml", COMIC_INFO.as_bytes(), true),
        ("pages/001.png", PNG, false),
        ("pages/002.jpg", JPEG, true),
        ("__MACOSX/._001.png", b"junk", false),
    ])
}

#[derive(Clone, Copy)]
enum TarNames {
    Ustar,
    GnuLong,
    Pax,
}

fn tar_header(name: &str, size: usize, kind: u8) -> [u8; 512] {
    let mut header = [0u8; 512];
    header[..name.len()].copy_from_slice(name.as_bytes());
    header[100..108].copy_from_slice(b"0000644\0");
    header[108..116].copy_from_slice(b"0000000\0");
    header[116..124].copy_from_slice(b"0000000\0");
    header[124..136].copy_from_slice(format!("{size:011o}\0").as_bytes());
    header[136..148].copy_from_slice(b"00000000000\0");
    header[148..156].copy_from_slice(b"        ");
    header[156] = kind;
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");
    let sum: u32 = header.iter().map(|&b| u32::from(b)).sum();
    header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    header
}

fn tar_entry(out: &mut Vec<u8>, name: &str, bytes: &[u8], kind: u8) {
    out.extend_from_slice(&tar_header(name, bytes.len(), kind));
    out.extend_from_slice(bytes);
    out.resize(out.len().div_ceil(512) * 512, 0);
}

/// A tar archive of plain files.
pub fn tar_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, bytes) in entries {
        tar_entry(&mut out, name, bytes, b'0');
    }
    out.resize(out.len() + 1024, 0);
    out
}

fn cbt(names: TarNames) -> Vec<u8> {
    let mut out = Vec::new();
    tar_entry(&mut out, "ComicInfo.xml", COMIC_INFO.as_bytes(), b'0');
    for (name, bytes) in [("pages/001.png", PNG), ("pages/002.jpg", JPEG)] {
        match names {
            TarNames::Ustar => tar_entry(&mut out, name, bytes, b'0'),
            TarNames::GnuLong => {
                tar_entry(
                    &mut out,
                    "././@LongLink",
                    format!("{name}\0").as_bytes(),
                    b'L',
                );
                tar_entry(&mut out, "short", bytes, b'0');
            }
            TarNames::Pax => {
                let record = format!("path={name}\n");
                // The length counts itself, its space and the record.
                let length = record.len() + 3;
                tar_entry(
                    &mut out,
                    "PaxHeader",
                    format!("{length} {record}").as_bytes(),
                    b'x',
                );
                tar_entry(&mut out, "short", bytes, b'0');
            }
        }
    }
    out.resize(out.len() + 1024, 0);
    out
}

fn epub(version3: bool) -> Vec<u8> {
    let container = "<?xml version=\"1.0\"?><container version=\"1.0\" \
xmlns=\"urn:oasis:names:tc:opendocument:xmlns:container\"><rootfiles>\
<rootfile full-path=\"OEBPS/content.opf\" media-type=\"application/oebps-package+xml\"/>\
</rootfiles></container>";
    let (cover_meta, cover_properties) = if version3 {
        ("", " properties=\"cover-image\"")
    } else {
        ("<meta name=\"cover\" content=\"img\"/>", "")
    };
    let package = format!(
        "<?xml version=\"1.0\"?><package xmlns=\"http://www.idpf.org/2007/opf\" version=\"3.0\">\
<metadata xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:opf=\"http://www.idpf.org/2007/opf\">\
<dc:title>Seed &amp; Book</dc:title><dc:creator id=\"c1\" opf:role=\"aut\">An Author</dc:creator>\
<meta refines=\"#c1\" property=\"role\" scheme=\"marc:relators\">aut</meta>\
<dc:language>en</dc:language><dc:publisher>Pub</dc:publisher><dc:date>2020-02-03T00:00:00Z</dc:date>\
<dc:description>&lt;p&gt;About&lt;/p&gt;</dc:description>\
<meta property=\"belongs-to-collection\" id=\"s\">Series</meta>\
<meta refines=\"#s\" property=\"group-position\">2</meta>\
<meta name=\"calibre:series\" content=\"Series\"/><meta name=\"calibre:series_index\" content=\"2\"/>\
{cover_meta}</metadata><manifest>\
<item id=\"img\" href=\"images/c%6Fver.png\" media-type=\"image/png\"{cover_properties}/>\
<item id=\"ch\" href=\"ch.xhtml\" media-type=\"application/xhtml+xml\"/></manifest>\
<spine page-progression-direction=\"rtl\"><itemref idref=\"ch\"/></spine></package>"
    );
    zip_of(&[
        ("mimetype", b"application/epub+zip", false),
        ("META-INF/container.xml", container.as_bytes(), true),
        ("OEBPS/content.opf", package.as_bytes(), true),
        ("OEBPS/images/cover.png", PNG, false),
        (
            "OEBPS/ch.xhtml",
            b"<html><body><p>Text</p></body></html>",
            true,
        ),
    ])
}

fn pdf() -> Vec<u8> {
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 60 90] /Contents 4 0 R >>",
        "<< /Length 21 >>\nstream\n0 0 1 rg 0 0 60 90 re f\nendstream",
        "<< /Title (Seed Document) /Author (A; B) /Subject (About) >>",
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R /Info 5 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

fn mobi(version: u32) -> Vec<u8> {
    let name = b"Seed Kindle Book";
    let exth_records: [(u32, &[u8]); 6] = [
        (100, b"An Author"),
        (101, b"Pub"),
        (103, b"<p>About &amp; more</p>"),
        (106, b"2020-02-03"),
        (201, &0u32.to_be_bytes()),
        (524, b"en"),
    ];
    let mut exth_body = Vec::new();
    for (kind, data) in exth_records {
        exth_body.extend_from_slice(&kind.to_be_bytes());
        exth_body.extend_from_slice(&(data.len() as u32 + 8).to_be_bytes());
        exth_body.extend_from_slice(data);
    }
    let header_len: u32 = 232;
    let mut record0 = vec![0u8; 16 + header_len as usize];
    record0[16..20].copy_from_slice(b"MOBI");
    record0[20..24].copy_from_slice(&header_len.to_be_bytes());
    record0[28..32].copy_from_slice(&65001u32.to_be_bytes());
    record0[36..40].copy_from_slice(&version.to_be_bytes());
    record0[108..112].copy_from_slice(&1u32.to_be_bytes());
    record0[128..132].copy_from_slice(&0x40u32.to_be_bytes());
    record0.extend_from_slice(b"EXTH");
    record0.extend_from_slice(&(exth_body.len() as u32 + 12).to_be_bytes());
    record0.extend_from_slice(&(exth_records.len() as u32).to_be_bytes());
    record0.extend_from_slice(&exth_body);
    let name_at = record0.len() as u32;
    record0.extend_from_slice(name);
    record0[84..88].copy_from_slice(&name_at.to_be_bytes());
    record0[88..92].copy_from_slice(&(name.len() as u32).to_be_bytes());

    let mut out = vec![0u8; 78];
    out[..4].copy_from_slice(b"Seed");
    out[60..68].copy_from_slice(b"BOOKMOBI");
    out[76..78].copy_from_slice(&2u16.to_be_bytes());
    let first = 78 + 2 * 8;
    for (i, offset) in [first, first + record0.len()].into_iter().enumerate() {
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&(i as u32 * 2).to_be_bytes());
    }
    out.extend_from_slice(&record0);
    out.extend_from_slice(PNG);
    out
}

fn fb2(encoding: &str) -> Vec<u8> {
    use base64::Engine;
    let image = base64::engine::general_purpose::STANDARD.encode(PNG);
    let title = if encoding == "utf-8" {
        "Seed &amp; книга"
    } else {
        "Seed &amp; kniga"
    };
    let mut bytes = format!(
        "<?xml version=\"1.0\" encoding=\"{encoding}\"?>\n<FictionBook \
xmlns=\"http://www.gribuser.ru/xml/fictionbook/2.0\" xmlns:l=\"http://www.w3.org/1999/xlink\">\
<description><title-info><genre>prose</genre><author><first-name>An</first-name>\
<last-name>Author</last-name></author><book-title>{title}</book-title>\
<annotation><p>About</p></annotation><date value=\"2020-02-03\">2020</date>\
<coverpage><image l:href=\"#cover.png\"/></coverpage><lang>ru</lang>\
<translator><nickname>tr</nickname></translator><sequence name=\"Series\" number=\"2\"/>\
</title-info><publish-info><publisher>Pub</publisher><year>2021</year></publish-info>\
</description><binary id=\"other\" content-type=\"image/png\">AAAA</binary>\
<binary id=\"cover.png\" content-type=\"image/png\">{image}</binary>\
<body><section><p>Text</p></section></body></FictionBook>"
    )
    .into_bytes();
    if encoding != "utf-8" {
        // A few Cyrillic letters in the legacy encoding, after the title.
        let at = bytes.windows(5).position(|w| w == b"kniga").unwrap() + 5;
        bytes.splice(at..at, [b' ', 0xea, 0xed, 0xe8, 0xe3, 0xe0]);
    }
    bytes
}

fn fbz() -> Vec<u8> {
    zip_of(&[
        ("cover.jpg", JPEG, false),
        ("book.fb2", &fb2("utf-8"), true),
    ])
}

fn txt() -> Vec<u8> {
    b"\xef\xbb\xbfThe Project Gutenberg eBook of Seed\r\n\r\nTitle: Seed Text\r\n\
Author: An Author and B. Other\r\nTranslator: T\r\nLanguage: English\r\n\r\n\
*** START OF THE PROJECT GUTENBERG EBOOK SEED ***\r\n\r\nText caf\xc3\xa9.\r\n"
        .to_vec()
}

fn markdown() -> Vec<u8> {
    "---\ntitle: \"Seed Markdown\"\nauthors:\n  - An Author\n  - 'B'\nseries: S\n\
description: About\nlang: en\ndate: 2020-02-03\n---\n\n# Heading #\n\nText.\n"
        .as_bytes()
        .to_vec()
}

/// A small deterministic generator, so a failing case can be made again from
/// its seed without a dependency.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed | 1)
    }

    pub fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    /// A number below `bound`, or 0 when `bound` is 0.
    pub fn below(&mut self, bound: u64) -> u64 {
        if bound == 0 { 0 } else { self.next() % bound }
    }
}

pub fn hash(bytes: &[u8]) -> u64 {
    // FNV-1a
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// Values that sit at the edges of size, count and offset fields.
const EDGES: [u64; 12] = [
    0,
    1,
    0x7f,
    0x80,
    0xff,
    0x7fff,
    0xffff,
    0x7fff_ffff,
    0x8000_0000,
    0xffff_ffff,
    0x7fff_ffff_ffff_ffff,
    0xffff_ffff_ffff_ffff,
];

/// Text that parsers of names, numbers and markup tend to trip on.
const TOKENS: [&[u8]; 14] = [
    b"<",
    b">",
    b"&",
    b"&#x110000;",
    b"&#0;",
    b"<![CDATA[",
    b"<!--",
    b"\"",
    b"../",
    b"%00",
    b"\0",
    b"\xff\xfe",
    b"\xef\xbb\xbf",
    b"77777777777\0",
];

/// Returns `seed` with one to four kinds of damage.
pub fn mutate(seed: &[u8], others: &[Vec<u8>], rng: &mut Rng) -> Vec<u8> {
    let mut bytes = seed.to_vec();
    for _ in 0..=rng.below(4) {
        let len = bytes.len() as u64;
        let at = rng.below(len) as usize;
        match rng.below(12) {
            // One bit.
            0 if len > 0 => bytes[at] ^= 1 << rng.below(8),
            // One byte.
            1 if len > 0 => bytes[at] = rng.next() as u8,
            // A field set to an edge value, in either byte order.
            2 | 3 if len > 0 => {
                let width = [1, 2, 4, 8][rng.below(4) as usize];
                let value = EDGES[rng.below(EDGES.len() as u64) as usize];
                let field = if rng.below(2) == 0 {
                    value.to_le_bytes()[..width].to_vec()
                } else {
                    value.to_be_bytes()[8 - width..].to_vec()
                };
                for (i, b) in field.into_iter().enumerate() {
                    if let Some(slot) = bytes.get_mut(at + i) {
                        *slot = b;
                    }
                }
            }
            // An octal field, as tar writes sizes.
            4 if len > 0 => {
                let text = [
                    "77777777777\0",
                    "00000000000\0",
                    "37777777777\0",
                    "\u{0}\u{0}\u{0}",
                    "9",
                ][rng.below(5) as usize];
                for (i, b) in text.bytes().enumerate() {
                    if let Some(slot) = bytes.get_mut(at + i) {
                        *slot = b;
                    }
                }
            }
            // Cut short, as an interrupted copy or download leaves a file.
            5 => bytes.truncate(at),
            // A run removed.
            6 if len > 0 => {
                let end = (at + 1 + rng.below(64) as usize).min(bytes.len());
                bytes.drain(at..end);
            }
            // A run repeated.
            7 if len > 0 => {
                let end = (at + 1 + rng.below(64) as usize).min(bytes.len());
                let run = bytes[at..end].to_vec();
                let times = 1 + rng.below(4) as usize;
                bytes.splice(at..at, run.repeat(times));
            }
            // A token put in.
            8 => {
                let token = TOKENS[rng.below(TOKENS.len() as u64) as usize];
                bytes.splice(at..at, token.iter().copied());
            }
            // A run overwritten with one byte.
            9 if len > 0 => {
                let end = (at + 1 + rng.below(32) as usize).min(bytes.len());
                let fill = [0, 0xff, b' ', b'A'][rng.below(4) as usize];
                bytes[at..end].fill(fill);
            }
            // Part of another file put in, as a bad sector or a mixed-up
            // copy does.
            10 if !others.is_empty() => {
                let other = &others[rng.below(others.len() as u64) as usize];
                let from = rng.below(other.len() as u64) as usize;
                let to = (from + 1 + rng.below(256) as usize).min(other.len());
                bytes.splice(at..at, other[from..to].iter().copied());
            }
            // Zeros appended, or the file doubled.
            _ => {
                if rng.below(2) == 0 {
                    bytes.resize(bytes.len() + rng.below(2048) as usize, 0);
                } else {
                    bytes.extend_from_within(..);
                }
            }
        }
    }
    bytes
}

/// What reading one file gave, for `one_file`'s printout.
#[derive(Debug)]
#[allow(dead_code)]
pub struct Outcome {
    pub detected: String,
    pub inspected: String,
    pub cover: String,
    pub pages_read: usize,
}

/// Reads a file the way a scan and then a reader do, and checks what comes
/// back. Errors are fine; the checks are on what a success claims.
pub fn exercise(path: &Path) -> Outcome {
    let mut outcome = Outcome {
        detected: String::new(),
        inspected: String::new(),
        cover: String::new(),
        pages_read: 0,
    };
    let format = match chek_formats::detect(path) {
        Ok(Some(format)) => format,
        Ok(None) => {
            outcome.detected = "not a supported file".to_owned();
            return outcome;
        }
        Err(e) => {
            outcome.detected = format!("error: {e}");
            return outcome;
        }
    };
    outcome.detected = format.as_str().to_owned();
    let length = std::fs::metadata(path).map_or(0, |m| m.len());
    let inspection = match chek_formats::inspect(path, format) {
        Ok(inspection) => inspection,
        Err(e) => {
            outcome.inspected = format!("error: {e}");
            return outcome;
        }
    };
    outcome.inspected = format!(
        "{} pages, title {:?}",
        inspection.pages.len(),
        inspection.metadata.title
    );
    check_metadata(&inspection.metadata);
    assert!(
        inspection.pages.len() <= chek_formats::MAX_ARCHIVE_ENTRIES,
        "more pages than the entry limit"
    );
    for page in &inspection.pages {
        assert!(
            !matches!(format, Format::Cbz | Format::Cbt)
                || page
                    .data_offset
                    .checked_add(page.compressed_size)
                    .is_some_and(|end| end <= length),
            "page {:?} lies outside the {length}-byte file: offset {} size {}",
            page.name,
            page.data_offset,
            page.compressed_size
        );
    }
    for page in inspection.pages.iter().take(3) {
        if let Ok(bytes) = chek_formats::read_page(path, page) {
            assert_eq!(bytes.len() as u64, page.size, "page {:?}", page.name);
            outcome.pages_read += 1;
        }
    }
    outcome.cover = match chek_formats::cover_thumbnail(path, format, &inspection.pages) {
        Ok(Some(jpeg)) => {
            assert!(jpeg.starts_with(&[0xff, 0xd8]), "the cover is not a JPEG");
            format!("{} bytes", jpeg.len())
        }
        Ok(None) => "none".to_owned(),
        Err(e) => format!("error: {e}"),
    };
    outcome
}

/// The catalog relies on these limits, whatever the file held.
fn check_metadata(metadata: &chek_formats::Metadata) {
    let fields = [
        &metadata.title,
        &metadata.series,
        &metadata.number,
        &metadata.publisher,
        &metadata.language,
    ];
    for field in fields.into_iter().flatten() {
        assert!(
            field.chars().count() <= chek_formats::MAX_FIELD_CHARS,
            "a field is longer than the limit"
        );
        assert!(!field.trim().is_empty(), "a field is blank: {field:?}");
    }
    if let Some(summary) = &metadata.summary {
        assert!(summary.chars().count() <= chek_formats::MAX_SUMMARY_CHARS);
    }
    if let Some(published) = &metadata.published {
        assert!(
            matches!(published.len(), 4 | 7 | 10) && published.is_ascii(),
            "published is not a date: {published:?}"
        );
    }
    for contributor in &metadata.contributors {
        assert!(contributor.name.chars().count() <= chek_formats::MAX_FIELD_CHARS);
        assert!(!contributor.name.trim().is_empty());
    }
}

/// Where failing inputs are kept for a look afterwards.
fn failures_dir() -> PathBuf {
    // Cargo names a folder under `target` for tests; the cargo-fuzz target,
    // which shares this file, has none.
    let base = option_env!("CARGO_TARGET_TMPDIR").map_or_else(std::env::temp_dir, PathBuf::from);
    let dir = base.join("fuzz-failures");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Reads every case on a worker thread and fails with the saved input when
/// one panics or takes longer than [`CASE_TIMEOUT`].
pub fn run_cases(cases: impl Iterator<Item = (String, &'static str, Vec<u8>)> + Send + 'static) {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().to_owned();
    let (started, progress) = mpsc::channel::<Progress>();
    let worker = std::thread::spawn(move || {
        for (name, extension, bytes) in cases {
            let path = work.join(format!("{name}.{extension}"));
            std::fs::write(&path, &bytes).unwrap();
            started.send(Progress::Started(path.clone())).unwrap();
            let result = std::panic::catch_unwind(|| {
                exercise(&path);
            });
            if let Err(panic) = result {
                let message = panic
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| panic.downcast_ref::<&str>().map(|s| (*s).to_owned()))
                    .unwrap_or_default();
                started.send(Progress::Failed(path, message)).unwrap();
                return;
            }
            std::fs::remove_file(&path).unwrap();
        }
        started.send(Progress::Done).unwrap();
    });

    let mut current: Option<PathBuf> = None;
    let mut count = 0u64;
    loop {
        match progress.recv_timeout(CASE_TIMEOUT) {
            Ok(Progress::Started(path)) => {
                current = Some(path);
                count += 1;
            }
            Ok(Progress::Failed(path, message)) => {
                let kept = keep(&path);
                panic!(
                    "case {count} failed: {message}\nthe file is kept at {}",
                    kept.display()
                );
            }
            Ok(Progress::Done) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let kept = current.as_deref().map(keep);
                panic!(
                    "case {count} took longer than {CASE_TIMEOUT:?}; the file is kept at {kept:?}"
                );
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                panic!("the worker stopped at case {count}: {current:?}")
            }
        }
    }
    worker.join().unwrap();
}

enum Progress {
    Started(PathBuf),
    Failed(PathBuf, String),
    Done,
}

fn keep(path: &Path) -> PathBuf {
    let kept = failures_dir().join(path.file_name().unwrap());
    std::fs::copy(path, &kept).unwrap();
    kept
}
