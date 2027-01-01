//! Reading the pages of solid RAR and 7-Zip comics in any order, by several
//! readers at once, gives each page's own bytes.

use std::path::Path;

use chek_formats::{Compression, Format, PageEntry, inspect, read_page};

/// What the archives in `corpus/solid` hold as `NNN.png`.
fn page(index: usize) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.extend(format!("page {index} ").repeat(50 + index).bytes());
    bytes
}

#[test]
fn pages_of_solid_archives_read_in_any_order() {
    for (name, format) in [("30-pages.cb7", Format::Cb7), ("30-pages.cbr", Format::Cbr)] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/corpus/solid")
            .join(name);
        let pages = inspect(&path, format).unwrap().pages;
        assert_eq!(pages.len(), 30);
        let read = |index: usize| {
            assert_eq!(
                read_page(&path, &pages[index]).unwrap(),
                page(index),
                "page {index} of {name}"
            );
        };
        (0..30).for_each(read);
        (0..30).rev().for_each(read);
        std::thread::scope(|scope| {
            for reader in 0..8 {
                // Steps that share no factor with 30 visit every page.
                let step = [1, 7, 11, 13, 17, 19, 23, 29][reader];
                scope.spawn(move || (0..90).for_each(|i| read((reader * 3 + i * step) % 30)));
            }
        });

        let gone = PageEntry {
            name: "not there.png".to_owned(),
            data_offset: 0,
            compressed_size: 9,
            size: 9,
            compression: Compression::Archive,
        };
        assert!(read_page(&path, &gone).is_err());
        // Looking for it doesn't cost the pages that are there.
        read(3);
    }
}

/// Whoever waits for a page that fails to decompress is told so at once, not
/// when the archive is next closed.
#[test]
fn a_damaged_page_of_a_solid_archive_fails_at_once() {
    for (name, format, damaged) in [
        ("last-pages-damaged.cb7", Format::Cb7, 29),
        ("first-page-damaged.cbr", Format::Cbr, 0),
    ] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/corpus/solid")
            .join(name);
        let pages = inspect(&path, format).unwrap().pages;
        let (answer, answered) = std::sync::mpsc::channel();
        std::thread::spawn(move || answer.send(read_page(&path, &pages[damaged]).is_err()));
        // Far longer than reading takes, and far shorter than the five
        // minutes an archive stays open.
        let failed = answered.recv_timeout(std::time::Duration::from_secs(30));
        assert_eq!(failed, Ok(true), "page {damaged} of {name}");
    }
}

/// 7-Zip starts its compression afresh every so often, which lets a page be
/// read without what came before it, damaged or not.
#[test]
fn a_page_past_the_damage_in_a_7_zip_comic_still_reads() {
    let whole =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/corpus/solid/8-pages-in-runs.cb7");
    let page = |index: usize| {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        let line = format!("page {index} of a book with fresh starts. ");
        bytes.extend(line.repeat(15_000 + index * 700).bytes());
        bytes
    };
    let pages = inspect(&whole, Format::Cb7).unwrap().pages;
    assert_eq!(pages.len(), 8);
    for index in [7, 0, 4, 3, 5, 1, 2, 6] {
        assert!(read_page(&whole, &pages[index]).unwrap() == page(index));
    }

    let dir = tempfile::tempdir().unwrap();
    let damaged = dir.path().join("damaged.cb7");
    let mut bytes = std::fs::read(&whole).unwrap();
    bytes[60] ^= 0xff;
    std::fs::write(&damaged, bytes).unwrap();
    assert!(read_page(&damaged, &pages[0]).is_err());
    assert!(read_page(&damaged, &pages[7]).unwrap() == page(7));
}

/// libarchive ends the process over a name it can't read when the thread's
/// last error was running out of memory, whatever caused that.
#[test]
fn an_unreadable_name_after_running_out_of_memory_fails_only_its_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("name.cbr");
    let archive =
        b"\x52\x61\x72\x21\x1a\x07\x01\x00\xc5\x1a\x33\x32\x03\x01\x00\x00\x78\x0a\xdf\x52\
        \x18\x02\x02\x01\x04\x01\xa4\x83\x02\x83\x16\xdc\x8c\x00\x01\x09\xc3\xa9\xe6\x61\
        \xe3\x2e\x70\x6e\x67\xd2\x19\xb2\x3a\x35\x03\x05\x00\x00";
    std::fs::write(&path, archive).unwrap();
    const ENOMEM: i32 = 12;
    errno::set_errno(errno::Errno(ENOMEM));
    let _ = inspect(&path, Format::Cbr);
    let page = PageEntry {
        name: "page.png".to_owned(),
        data_offset: 0,
        compressed_size: 1,
        size: 1,
        compression: Compression::Archive,
    };
    errno::set_errno(errno::Errno(ENOMEM));
    assert!(read_page(&path, &page).is_err());
}
