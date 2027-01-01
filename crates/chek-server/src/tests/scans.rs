//! Scans of folders that hold files the server can't read.

use reqwest::StatusCode;
use serde_json::Value;

use super::{BLUE_PNG, RED_PNG, Server, assert_error, body, cbz};

async fn failures(server: &Server, admin: &str, library: i64, query: &str) -> Value {
    let response = server
        .get(&format!("/api/v1/libraries/{library}/scan/failures{query}"))
        .bearer_auth(admin)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    body(response).await
}

fn paths(page: &Value) -> Vec<&str> {
    page["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scan_lists_each_file_it_could_not_read_and_reads_the_rest() {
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

    // The scan succeeds, reads the good file and counts the rest.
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
    assert_eq!(state["scan"]["failures"], 5, "{state}");
    let publications = server.publications(&admin, library).await;
    assert_eq!(publications.len(), 1, "{publications:?}");
    assert!(!stale.exists(), "the scan clears an upload left unfinished");
    assert!(current.exists(), "an upload under way is left alone");
    for path in &lookalikes {
        assert!(path.exists(), "{} is not an upload's file", path.display());
    }
    let good_id = publications[0]["id"].as_i64().unwrap();

    // Each one is named with a reason, in path order.
    let listed = failures(&server, &admin, library, "").await;
    assert_eq!(
        paths(&listed),
        [
            "Series/cut.cbz",
            "empty.epub",
            "header-only.epub",
            "no-pages.cbz",
            "not-a.pdf"
        ],
        "{listed}"
    );
    for failure in listed["items"].as_array().unwrap() {
        assert!(
            failure["reason"].as_str().is_some_and(|r| r.len() > 10),
            "{failure}"
        );
    }
    assert!(listed.get("nextCursor").is_none());
    let first = failures(&server, &admin, library, "?limit=3").await;
    assert_eq!(paths(&first).len(), 3);
    let cursor = first["nextCursor"].as_str().unwrap();
    let rest = failures(
        &server,
        &admin,
        library,
        &format!("?limit=3&cursor={cursor}"),
    )
    .await;
    assert_eq!(paths(&rest), ["no-pages.cbz", "not-a.pdf"]);

    // Paths on the server are for admins.
    let reader = server.reader(&admin, "reader", &[library]).await;
    let response = server
        .get(&format!("/api/v1/libraries/{library}/scan/failures"))
        .bearer_auth(&reader)
        .send()
        .await
        .unwrap();
    assert_error(response, StatusCode::FORBIDDEN, "forbidden").await;
    let response = server
        .get("/api/v1/libraries/999/scan/failures")
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    // Scanning again changes nothing: the same publication, the same list.
    let state = server.rescan(&admin, library).await;
    assert_eq!(state["scan"]["failures"], 5, "{state}");
    let publications = server.publications(&admin, library).await;
    assert_eq!(publications.len(), 1);
    assert_eq!(publications[0]["id"], good_id);

    // Replacing a bad file with a good one clears its entry.
    std::fs::write(folder.join("Series/cut.cbz"), &good).unwrap();
    let state = server.rescan(&admin, library).await;
    assert_eq!(state["scan"]["failures"], 4, "{state}");
    assert_eq!(server.publications(&admin, library).await.len(), 2);
    let listed = failures(&server, &admin, library, "").await;
    assert_eq!(
        paths(&listed),
        [
            "empty.epub",
            "header-only.epub",
            "no-pages.cbz",
            "not-a.pdf"
        ]
    );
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
    assert_eq!(state["scan"]["failures"], 1, "{state}");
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
    let state = server.rescan(&admin, library).await;
    assert_eq!(state["scan"]["failures"], 0, "{state}");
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
