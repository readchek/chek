//! Damaged-file tests for every format the server reads.
//!
//! Each test starts from small valid files, damages them in seeded random
//! ways, and reads every result the way a scan does: detect the format, read
//! the metadata and page index, make the cover, read the first pages. A read
//! may fail, since most damaged files are unreadable, but it must return: no
//! panic, no hang, and no page larger than its index says.
//!
//! The runs are deterministic. `CHEK_FUZZ_ITERATIONS` sets how many damaged
//! files each seed produces (default 300) and `CHEK_FUZZ_SEED` picks another
//! sequence. A file that breaks a rule is saved to the folder the failure
//! names; add it to `tests/corpus/regressions` with the fix, and
//! `regressions_stay_fixed` reads it on every run from then on.

mod support;

use std::path::Path;

use chek_formats::{Format, FormatError};
use support::{Rng, exercise, mutate, run_cases, seeds};

fn iterations() -> u64 {
    std::env::var("CHEK_FUZZ_ITERATIONS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300)
}

fn base_seed() -> u64 {
    std::env::var("CHEK_FUZZ_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0x00c4_e6b0_0c5e_ed01)
}

/// Damages every seed of one extension `iterations()` times.
fn fuzz(extension: &'static str) {
    let seeds: Vec<_> = seeds()
        .into_iter()
        .filter(|s| s.extension == extension)
        .collect();
    assert!(!seeds.is_empty(), "no seed files for .{extension}");
    let others: Vec<Vec<u8>> = support::seeds().into_iter().map(|s| s.bytes).collect();
    let count = iterations();
    let base = base_seed();
    let cases = seeds.into_iter().flat_map(move |seed| {
        let others = others.clone();
        // Each seed gets its own sequence, so adding a seed leaves the
        // others' cases as they were.
        let mut rng = Rng::new(base ^ support::hash(seed.name.as_bytes()));
        (0..count).map(move |i| {
            let bytes = mutate(&seed.bytes, &others, &mut rng);
            (format!("{}-{i}", seed.name), seed.extension, bytes)
        })
    });
    run_cases(cases);
}

#[test]
fn seeds_read_cleanly() {
    // A seed that didn't read would leave its format's parser untested
    // beyond the first check.
    for seed in seeds() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(format!("seed.{}", seed.extension));
        std::fs::write(&path, &seed.bytes).unwrap();
        let format = chek_formats::detect(&path)
            .unwrap_or_else(|e| panic!("{}: {e}", seed.name))
            .unwrap_or_else(|| panic!("{}: not detected", seed.name));
        let inspection =
            chek_formats::inspect(&path, format).unwrap_or_else(|e| panic!("{}: {e}", seed.name));
        if format.is_comic() {
            assert_eq!(inspection.pages.len(), 2, "{}: pages", seed.name);
            for page in &inspection.pages {
                let bytes = chek_formats::read_page(&path, page)
                    .unwrap_or_else(|e| panic!("{}: {}: {e}", seed.name, page.name));
                assert_eq!(bytes.len() as u64, page.size, "{}", seed.name);
            }
        }
        if seed.has_title {
            assert!(
                inspection.metadata.title.is_some(),
                "{}: its title was not read",
                seed.name
            );
        }
        let cover = chek_formats::cover_thumbnail(&path, format, &inspection.pages)
            .unwrap_or_else(|e| panic!("{}: cover: {e}", seed.name));
        assert_eq!(
            cover.is_some(),
            seed.has_cover,
            "{}: cover presence",
            seed.name
        );
    }
}

#[test]
fn damaged_cbz() {
    fuzz("cbz");
}

#[test]
fn damaged_cbt() {
    fuzz("cbt");
}

#[test]
fn damaged_cbr() {
    fuzz("cbr");
}

#[test]
fn damaged_cb7() {
    fuzz("cb7");
}

#[test]
fn damaged_epub() {
    fuzz("epub");
}

#[test]
fn damaged_pdf() {
    fuzz("pdf");
}

#[test]
fn damaged_mobi() {
    fuzz("mobi");
}

#[test]
fn damaged_fb2() {
    fuzz("fb2");
}

#[test]
fn damaged_fbz() {
    fuzz("fbz");
}

#[test]
fn damaged_txt() {
    fuzz("txt");
}

#[test]
fn damaged_markdown() {
    fuzz("md");
}

/// A file's bytes decide what it is, so every seed is also read under every
/// other extension, as a renamed file would be.
#[test]
fn renamed_files() {
    const EXTENSIONS: [&str; 14] = [
        "epub", "pdf", "cbz", "cbt", "cbr", "cb7", "mobi", "azw3", "fb2", "fbz", "zip", "txt",
        "md", "prc",
    ];
    let cases = seeds().into_iter().flat_map(|seed| {
        EXTENSIONS
            .into_iter()
            .map(move |ext| (format!("{}-as-{ext}", seed.name), ext, seed.bytes.clone()))
    });
    run_cases(cases);
}

/// The page index is stored at scan time and the file can change afterwards,
/// so reading a page must hold up against an index that no longer matches.
#[test]
fn stale_page_indexes() {
    use chek_formats::{Compression, PageEntry};

    let dir = tempfile::tempdir().unwrap();
    let mut rng = Rng::new(base_seed() ^ 0x0057_411e);
    for seed in seeds()
        .into_iter()
        .filter(|s| Format::from_extension(s.extension).is_some_and(Format::is_comic))
    {
        let path = dir.path().join(format!("stale.{}", seed.extension));
        std::fs::write(&path, &seed.bytes).unwrap();
        let length = seed.bytes.len() as u64;
        for _ in 0..iterations() {
            let interesting = [0, 1, length / 2, length, length + 1, u64::MAX / 2, u64::MAX];
            let pick = |rng: &mut Rng| {
                if rng.below(3) == 0 {
                    rng.below(length + 2)
                } else {
                    interesting[rng.below(interesting.len() as u64) as usize]
                }
            };
            let page = PageEntry {
                name: ["page.png", "001.png", "", "../x"][rng.below(4) as usize].to_owned(),
                data_offset: pick(&mut rng),
                compressed_size: pick(&mut rng),
                size: pick(&mut rng),
                compression: [
                    Compression::Stored,
                    Compression::Deflated,
                    Compression::Archive,
                ][rng.below(3) as usize],
            };
            if let Ok(bytes) = chek_formats::read_page(&path, &page) {
                assert_eq!(
                    bytes.len() as u64,
                    page.size,
                    "{}: {page:?} returned {} bytes",
                    seed.name,
                    bytes.len()
                );
            }
        }
    }
}

#[test]
fn regressions_stay_fixed() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/corpus/regressions");
    let mut cases = Vec::new();
    for entry in std::fs::read_dir(&folder).unwrap() {
        let path = entry.unwrap().path();
        let Some(extension) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if Format::from_extension(extension).is_none() {
            continue;
        }
        // The extension outlives the iterator, and the list is short.
        let extension: &'static str = Box::leak(extension.to_owned().into_boxed_str());
        let name = path.file_stem().unwrap().to_string_lossy().into_owned();
        cases.push((name, extension, std::fs::read(&path).unwrap()));
    }
    run_cases(cases.into_iter());
}

/// One damaged file read by hand, for looking at a saved failure:
/// `CHEK_FUZZ_FILE=/path/to/file cargo test -p chek-formats --test fuzz one_file -- --nocapture`.
#[test]
fn one_file() {
    let Ok(file) = std::env::var("CHEK_FUZZ_FILE") else {
        return;
    };
    assert!(Path::new(&file).is_file(), "{file} is not a file");
    println!("{:#?}", exercise(Path::new(&file)));
}

/// Writes the seeds as a starting corpus for the cargo-fuzz target in
/// `fuzz/`, whose inputs start with a byte that picks the extension:
/// `CHEK_FUZZ_CORPUS=fuzz/corpus/read_file cargo test -p chek-formats --test fuzz write_corpus`.
#[test]
fn write_corpus() {
    const EXTENSIONS: [&str; 12] = [
        "cbz", "cbt", "cbr", "cb7", "epub", "pdf", "mobi", "fb2", "fbz", "txt", "md", "azw3",
    ];
    let Ok(folder) = std::env::var("CHEK_FUZZ_CORPUS") else {
        return;
    };
    std::fs::create_dir_all(&folder).unwrap();
    for seed in seeds() {
        let kind = EXTENSIONS
            .iter()
            .position(|e| *e == seed.extension)
            .unwrap() as u8;
        let mut bytes = vec![kind];
        bytes.extend_from_slice(&seed.bytes);
        std::fs::write(Path::new(&folder).join(seed.name), bytes).unwrap();
    }
}

/// Reads `bytes` as a file with `extension` on a thread of its own, and
/// fails if that takes longer than `limit` seconds. The reader isn't waited
/// for past the limit, so a parser that never ends fails the test instead
/// of hanging it.
fn read_within_seconds(name: &str, extension: &str, bytes: &[u8], limit: u64) -> support::Outcome {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("{name}.{extension}"));
    std::fs::write(&path, bytes).unwrap();
    let (done, outcome) = std::sync::mpsc::channel();
    std::thread::spawn(move || done.send(exercise(&path)));
    match outcome.recv_timeout(std::time::Duration::from_secs(limit)) {
        Ok(outcome) => outcome,
        Err(_) => panic!("{name} was not read within {limit}s, or reading it panicked"),
    }
}

/// Small files built to be slow. Each of these held a worker for tens of
/// seconds to minutes before its parser was fixed; random damage doesn't
/// build them, so they are written out here.
#[test]
fn slow_files_stay_fast() {
    // Elements nested a million deep, with no body to end the metadata.
    let mut nested = b"<?xml version=\"1.0\"?><FictionBook>".to_vec();
    nested.extend(b"<a>".repeat(1_000_000));
    read_within_seconds("fb2-nested", "fb2", &nested, 30);
    let zipped = support::zip_of(&[("book.fb2", &nested, true)]);
    assert!(zipped.len() < 16 * 1024, "the zipped book is small");
    read_within_seconds("fbz-nested", "fbz", &zipped, 30);

    // Tens of thousands of creators, each looking its role up among tens
    // of thousands of refinements. Searching them one by one took about
    // three times this limit in a debug build; keyed, it takes under a
    // second.
    let mut package = String::from(
        "<?xml version=\"1.0\"?><package xmlns=\"http://www.idpf.org/2007/opf\">\
<metadata xmlns:dc=\"http://purl.org/dc/elements/1.1/\"><dc:title>Many</dc:title>",
    );
    for i in 0..45_000 {
        package.push_str(&format!("<dc:creator id=\"c{i}\">A{i}</dc:creator>"));
    }
    for i in 0..45_000 {
        package.push_str(&format!(
            "<meta refines=\"#x{i}\" property=\"role\">aut</meta>"
        ));
    }
    package.push_str("</metadata><manifest/><spine/></package>");
    let container = "<?xml version=\"1.0\"?><container><rootfiles>\
<rootfile full-path=\"p.opf\"/></rootfiles></container>";
    let epub = support::zip_of(&[
        ("mimetype", b"application/epub+zip", false),
        ("META-INF/container.xml", container.as_bytes(), true),
        ("p.opf", package.as_bytes(), true),
    ]);
    assert!(package.len() < 4 * 1024 * 1024, "under the XML size limit");
    let outcome = read_within_seconds("epub-many-creators", "epub", &epub, 5);
    assert!(outcome.inspected.contains("Many"), "{outcome:?}");
}

/// Covers are made only from the image formats pages come in. libvips can
/// also load SVG, and other formats through ImageMagick, which were never
/// meant for files from strangers.
#[test]
fn covers_come_from_raster_images_only() {
    const SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"8\" height=\"12\">\
<rect width=\"8\" height=\"12\"/></svg>";
    let dir = tempfile::tempdir().unwrap();
    for (name, page) in [("svg", SVG.as_bytes()), ("png", support::PNG)] {
        let path = dir.path().join(format!("{name}.cbz"));
        std::fs::write(&path, support::zip_of(&[("001.png", page, false)])).unwrap();
        let inspection = chek_formats::inspect(&path, Format::Cbz).unwrap();
        let cover = chek_formats::cover_thumbnail(&path, Format::Cbz, &inspection.pages);
        assert_eq!(cover.is_ok(), name == "png", "{name}: {cover:?}");
    }

    // An SVG dressed as AVIF: the eight bytes that name an AVIF file sit
    // where they would in one, inside a comment or after an XML start.
    for disguise in ["<!--ftypavif-->", "<?x ftypavis ?>", "<!--ftypmif1-->"] {
        let cover = chek_formats::cover_from_image(format!("{disguise}{SVG}").as_bytes());
        let error = cover.expect_err(disguise).to_string();
        assert!(error.contains("is not a JPEG"), "{disguise}: {error}");
    }
    // The types pages do come in still make covers.
    let tiff: &[u8] = include_bytes!("corpus/seeds/page.tif");
    for (name, image) in [
        ("png", support::PNG),
        ("jpeg", support::JPEG),
        ("tiff", tiff),
    ] {
        let cover = chek_formats::cover_from_image(image);
        assert!(cover.is_ok(), "{name}: {cover:?}");
    }
}

/// A cover image that declares more pixels than any real page is refused
/// from its header, before anything is decoded.
#[test]
fn a_cover_of_billions_of_pixels_is_refused_at_once() {
    let bytes =
        include_bytes!("corpus/regressions/cbz-cover-declares-billions-of-pixels.cbz").as_slice();
    let outcome = read_within_seconds("billions-of-pixels", "cbz", bytes, 10);
    assert!(
        outcome.cover.contains("too large to make a thumbnail of"),
        "{outcome:?}"
    );
}

/// A page is read from the index stored when its file was scanned, without
/// listing the archive again. The server may since have been restarted in
/// another locale, where libarchive can't give the names it gave then. That
/// read has to work or fail; it used to crash the process.
#[test]
fn archive_pages_read_from_a_stored_index() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("stored.cb7");
    std::fs::write(
        &path,
        include_bytes!("corpus/regressions/cb7-name-outside-ascii.cb7"),
    )
    .unwrap();
    for name in ["pag\u{e9} 001.png", "001.png"] {
        let page = chek_formats::PageEntry {
            name: name.to_owned(),
            data_offset: 0,
            compressed_size: 77,
            size: 77,
            compression: chek_formats::Compression::Archive,
        };
        // In a UTF-8 locale the first name reads; in others it is an error.
        if let Ok(bytes) = chek_formats::read_page(&path, &page) {
            assert_eq!(bytes.len(), 77);
        }
    }
}

/// An entry with an image's name and nothing in it is not a page, so an
/// archive of only those has nothing to show.
#[test]
fn empty_entries_are_not_pages() {
    let dir = tempfile::tempdir().unwrap();
    let pages_of = |name: &str, format: Format, bytes: &[u8]| {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        chek_formats::inspect(&path, format).map(|inspection| inspection.pages.len())
    };

    let none = support::zip_of(&[("001.png", b"", false), ("002.png", b"", false)]);
    assert!(pages_of("none.cbz", Format::Cbz, &none).is_err());
    let one = support::zip_of(&[("001.png", b"", false), ("002.png", support::PNG, false)]);
    assert_eq!(pages_of("one.cbz", Format::Cbz, &one).unwrap(), 1);

    let none = support::tar_of(&[("001.png", b""), ("002.png", b"")]);
    assert!(pages_of("none.cbt", Format::Cbt, &none).is_err());
    let one = support::tar_of(&[("001.png", b""), ("002.png", support::PNG)]);
    assert_eq!(pages_of("one.cbt", Format::Cbt, &one).unwrap(), 1);

    // Holds an empty 001.png and a 002.png that is an image.
    let one = include_bytes!("corpus/regressions/cb7-page-with-nothing-in-it.cb7");
    assert_eq!(pages_of("one.cb7", Format::Cb7, one).unwrap(), 1);
}

/// A book whose container can't be opened is a failure, not a book without
/// metadata: no reader could open it either. A scan lists it and an upload
/// of it is refused.
#[test]
fn books_that_cannot_be_opened_fail() {
    let dir = tempfile::tempdir().unwrap();
    let read = |name: &str, bytes: &[u8]| {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        let format = chek_formats::detect(&path)?.ok_or(FormatError::Invalid("not detected"))?;
        chek_formats::inspect(&path, format)
    };
    let seed = |name: &str| {
        let seeds = support::seeds();
        seeds.into_iter().find(|s| s.name == name).unwrap().bytes
    };
    let garbage = |magic: &[u8]| {
        let mut rng = Rng::new(7);
        let mut bytes = magic.to_vec();
        bytes.extend((0..4096).map(|_| rng.next() as u8));
        bytes
    };
    let cut = |bytes: &[u8]| bytes[..bytes.len() * 2 / 3].to_vec();

    assert!(read("garbage.epub", &garbage(b"PK\x03\x04")).is_err());
    assert!(read("cut.epub", &cut(&seed("epub3"))).is_err());
    // A ZIP that is whole but isn't an EPUB inside.
    let plain = support::zip_of(&[("notes.txt", b"hello", false)]);
    assert!(read("plain.epub", &plain).is_err());
    assert!(read("garbage.fbz", &garbage(b"PK\x03\x04")).is_err());
    assert!(read("cut.fbz", &cut(&seed("fbz"))).is_err());
    assert!(read("garbage.pdf", &garbage(b"%PDF-1.4\n")).is_err());
    let mut magic = seed("mobi")[..68].to_vec();
    magic.extend([0u8; 10]);
    assert!(read("garbage.mobi", &garbage(&magic)).is_err());

    // Books a reader can still open stay listed: a PDF whose table of
    // objects points nowhere is rebuilt from its objects, and a locked one
    // asks for its password.
    let whole = seed("pdf");
    let text = String::from_utf8(whole.clone()).unwrap();
    let table = text.rfind("startxref\n").unwrap();
    let lost = format!("{}startxref\n7\n%%EOF\n", &text[..table]);
    let lost = read("lost-table.pdf", lost.as_bytes()).unwrap();
    assert_eq!(lost.metadata.title.as_deref(), Some("Seed Document"));
    // Without its last lines there is nothing to rebuild from.
    let end = whole.windows(4).position(|w| w == b"xref").unwrap();
    assert!(read("cut.pdf", &whole[..end]).is_err());
    let locked = read("locked.pdf", &locked_pdf()).unwrap();
    assert_eq!(locked.metadata.title, None);
}

/// EPUBs that readers open though their container points at the package
/// loosely, or not at all. They stay listed, with or without metadata.
#[test]
fn loosely_written_epubs_stay_listed() {
    let dir = tempfile::tempdir().unwrap();
    let container = |path: &str| {
        format!("<container><rootfiles><rootfile full-path=\"{path}\"/></rootfiles></container>")
            .into_bytes()
    };
    let utf16: Vec<u8> = "\u{feff}<container><rootfiles><rootfile full-path=\"My Book/a.opf\"/></rootfiles></container>"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let containers = [
        ("encoded", container("My%20Book/a.opf")),
        ("case", container("my book/A.OPF")),
        ("dot", container("./My Book/a.opf")),
        ("missing-target", container("other.opf")),
        ("utf16", utf16),
        ("cut", b"<container><rootfiles><rootfile".to_vec()),
    ];
    let package: &[u8] = b"<package><metadata><title>Loose</title></metadata></package>";
    for (name, container) in containers {
        let bytes = support::zip_of(&[
            ("mimetype", b"application/epub+zip", false),
            ("META-INF/container.xml", &container, true),
            ("My Book/a.opf", package, true),
        ]);
        let path = dir.path().join(format!("{name}.epub"));
        std::fs::write(&path, bytes).unwrap();
        chek_formats::inspect(&path, Format::Epub).unwrap_or_else(|e| panic!("{name}: {e}"));
    }
}

/// libvips keeps one error text for the whole process, so what one file's
/// failure says can't decide how another is read at the same time.
#[test]
fn locked_pdfs_read_while_other_files_fail() {
    let dir = tempfile::tempdir().unwrap();
    let locked = dir.path().join("locked.pdf");
    std::fs::write(&locked, locked_pdf()).unwrap();
    let broken = dir.path().join("broken.pdf");
    std::fs::write(&broken, b"%PDF-1.4\nthe rest never came").unwrap();
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                for _ in 0..300 {
                    assert!(chek_formats::inspect(&locked, Format::Pdf).is_ok());
                    assert!(chek_formats::inspect(&broken, Format::Pdf).is_err());
                }
            });
        }
    });
}

/// A PDF that asks for a password.
fn locked_pdf() -> Vec<u8> {
    let seeds = support::seeds();
    let whole = seeds.into_iter().find(|s| s.name == "pdf").unwrap().bytes;
    String::from_utf8(whole)
        .unwrap()
        .replace(
            "/Info 5 0 R >>",
            &format!(
                "/Info 5 0 R /Encrypt << /Filter /Standard /V 1 /R 2 /O <{0}> /U <{1}> /P -44 >> \
                 /ID [<00> <00>] >>",
                "ab".repeat(32),
                "cd".repeat(32)
            ),
        )
        .into_bytes()
}

/// Only the first ComicInfo.xml of a RAR or 7-Zip archive is read; a second
/// one, here under another case, used to run on from the first and spoil it.
#[test]
fn a_second_comic_info_is_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("two.cb7");
    // Holds COMICINFO.XML (series "Second"), then ComicInfo.xml (series
    // "First", with a summary and a number the other lacks).
    let bytes = include_bytes!("corpus/regressions/cb7-two-comicinfo-files.cb7");
    std::fs::write(&path, bytes).unwrap();
    let inspection = chek_formats::inspect(&path, Format::Cb7).unwrap();
    assert_eq!(inspection.metadata.series.as_deref(), Some("Second"));
    assert_eq!(inspection.metadata.title.as_deref(), Some("Two"));
    assert_eq!(inspection.metadata.summary, None);
    assert_eq!(inspection.metadata.number, None);
}
