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
