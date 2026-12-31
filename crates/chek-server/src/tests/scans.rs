//! Scans of folders that hold files the server can't read.

use reqwest::StatusCode;
use serde_json::Value;

use super::{BLUE_PNG, RED_PNG, Server, assert_error, body, cbz};

#[tokio::test(flavor = "multi_thread")]
async fn a_scan_reads_past_files_it_cannot_read() {
    let server = Server::start().await;
    let admin = server.admin().await;
    let good = cbz(&[("01.png", &RED_PNG), ("02.png", &BLUE_PNG)]);
    // A download that stopped halfway: the archive's directory is gone.
    let cut = &good[..good.len() / 2];
    let no_pages = cbz(&[("notes.txt", b"no images here")]);
    let folder = server.folder(
        "mixed",
        &[
            ("Series/good.cbz", &good),
            ("Series/cut.cbz", cut),
            ("empty.epub", b""),
            // A ZIP's first bytes and nothing an EPUB needs after them.
            (
                "header-only.epub",
                b"PK\x03\x04 the rest of the download never came",
            ),
            ("not-a.pdf", b"This is text, not a PDF."),
            ("no-pages.cbz", &no_pages),
            // Not a book, and not named like one.
            ("archive.zip", &no_pages),
            ("cut.zip", cut),
            ("cover.jpg", b"not read at all"),
        ],
    );
    // Left by a server killed mid-upload two days ago, and by an upload
    // going on now.
    let stale = folder.join("Series/.chek-upload-0011223344556677.cbz");
    let current = folder.join("Series/.chek-upload-8899aabbccddeeff.cbz");
    // As old, but only named a little like an upload: someone's own files.
    let lookalikes = [
        "Series/.chek-upload-notes-of-mine.txt",
        "Series/.chek-upload-0011223344556677.CBZ",
        "Series/.chek-upload-00112233445566FF.cbz",
        "Series/.chek-upload-0011223344556677.md",
        "Series/.chek-upload-001122334455667.cbz",
    ]
    .map(|name| folder.join(name));
    for path in [&stale, &current].into_iter().chain(&lookalikes) {
        std::fs::write(path, cut).unwrap();
    }
    let two_days_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 86_400);
    for path in [&stale].into_iter().chain(&lookalikes) {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(two_days_ago)
            .unwrap();
    }
    let library = server.folder_library(&admin, "Mixed", &folder).await;

    // The scan succeeds and reads the good file.
    let state = body(
        server
            .get(&format!("/api/v1/libraries/{library}"))
            .bearer_auth(&admin)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(state["scan"]["status"], "idle", "{state}");
    assert_eq!(state["scan"]["error"], Value::Null);
    let publications = server.publications(&admin, library).await;
    assert_eq!(publications.len(), 1, "{publications:?}");
    assert!(!stale.exists(), "the scan clears an upload left unfinished");
    assert!(current.exists(), "an upload under way is left alone");
    for path in &lookalikes {
        assert!(path.exists(), "{} is not an upload's file", path.display());
    }
    let good_id = publications[0]["id"].as_i64().unwrap();

    // Scanning again changes nothing: the same publication.
    let state = server.rescan(&admin, library).await;
    assert_eq!(state["scan"]["status"], "idle", "{state}");
    let publications = server.publications(&admin, library).await;
    assert_eq!(publications.len(), 1);
    assert_eq!(publications[0]["id"], good_id);

    // A bad file replaced with a good one is read by the next scan.
    std::fs::write(folder.join("Series/cut.cbz"), &good).unwrap();
    server.rescan(&admin, library).await;
    assert_eq!(server.publications(&admin, library).await.len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_goes_bad_is_unavailable_until_it_reads_again() {
    let server = Server::start().await;
    let admin = server.admin().await;
    let good = cbz(&[("01.png", &RED_PNG), ("02.png", &BLUE_PNG)]);
    let folder = server.folder("comics", &[("book.cbz", &good)]);
    let library = server.folder_library(&admin, "Comics", &folder).await;
    let publications = server.publications(&admin, library).await;
    let id = publications[0]["id"].as_i64().unwrap();
    assert_eq!(publications[0]["available"], true);

    // The file is overwritten by a copy that stopped partway.
    std::fs::write(folder.join("book.cbz"), &good[..good.len() - 30]).unwrap();
    let state = server.rescan(&admin, library).await;
    assert_eq!(state["scan"]["status"], "idle", "{state}");
    let publications = server.publications(&admin, library).await;
    assert_eq!(publications.len(), 1, "it keeps its place and its progress");
    assert_eq!(publications[0]["id"], id);
    assert_eq!(publications[0]["available"], false, "{publications:?}");
    let response = server
        .get(&format!("/api/v1/publications/{id}/pages/0"))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap();
    assert_error(response, StatusCode::NOT_FOUND, "unavailable").await;

    // The whole file arrives; the same publication reads again.
    std::fs::write(folder.join("book.cbz"), &good).unwrap();
    server.rescan(&admin, library).await;
    let publications = server.publications(&admin, library).await;
    assert_eq!(publications[0]["id"], id);
    assert_eq!(publications[0]["available"], true);
    let response = server
        .get(&format!("/api/v1/publications/{id}/pages/0"))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap();
    assert_eq!(response.bytes().await.unwrap().as_ref(), RED_PNG);
}
