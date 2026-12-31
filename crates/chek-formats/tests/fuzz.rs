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

use chek_formats::Format;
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
