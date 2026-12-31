//! Reads the input as a file of each kind the server handles, the way a scan
//! does. The first byte picks the extension, so one corpus covers every
//! format; the checks are the ones the damaged-file tests make.

#![no_main]

use std::path::PathBuf;
use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;

#[path = "../../crates/chek-formats/tests/support/mod.rs"]
#[allow(dead_code)]
mod support;

const EXTENSIONS: [&str; 12] = [
    "cbz", "cbt", "cbr", "cb7", "epub", "pdf", "mobi", "fb2", "fbz", "txt", "md", "azw3",
];

/// A folder in memory where there is one, since every input is written out.
fn folder() -> &'static PathBuf {
    static FOLDER: OnceLock<PathBuf> = OnceLock::new();
    FOLDER.get_or_init(|| {
        let shm = PathBuf::from("/dev/shm");
        let base = if shm.is_dir() { shm } else { std::env::temp_dir() };
        let folder = base.join(format!("chek-fuzz-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        folder
    })
}

fuzz_target!(|data: &[u8]| {
    let Some((&kind, bytes)) = data.split_first() else {
        return;
    };
    let extension = EXTENSIONS[usize::from(kind) % EXTENSIONS.len()];
    let path = folder().join(format!("input.{extension}"));
    std::fs::write(&path, bytes).unwrap();
    support::exercise(&path);
});
