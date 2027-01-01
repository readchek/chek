//! Serving pages from library files, and uploading files into libraries.

use reqwest::StatusCode;
use reqwest::header::{CONTENT_TYPE, ETAG, IF_NONE_MATCH};

use super::{BLUE_PNG, RED_PNG, Server, assert_error, body, cbz};

#[tokio::test(flavor = "multi_thread")]
async fn pages_come_from_the_scanned_file_until_it_changes() {
    let server = Server::start().await;
    let admin = server.admin().await;
    // Entries are written out of order to check pages are sorted by name.
    let book = cbz(&[("02.png", &BLUE_PNG), ("01.png", &RED_PNG)]);
    let folder = server.folder("comics", &[("book.cbz", &book)]);
    let library = server.folder_library(&admin, "Comics", &folder).await;

    let publications = server.publications(&admin, library).await;
    assert_eq!(publications.len(), 1, "{publications:?}");
    assert_eq!(publications[0]["format"], "cbz");
    assert_eq!(publications[0]["pageCount"], 2);
    let id = publications[0]["id"].as_i64().unwrap();
    let page = |index: u32| server.get(&format!("/api/v1/publications/{id}/pages/{index}"));

    let response = page(0).bearer_auth(&admin).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[CONTENT_TYPE], "image/png");
    let etag = response.headers()[ETAG].clone();
    assert_eq!(response.bytes().await.unwrap().as_ref(), RED_PNG);
    let response = page(1).bearer_auth(&admin).send().await.unwrap();
    assert_eq!(response.bytes().await.unwrap().as_ref(), BLUE_PNG);
    let response = page(2).bearer_auth(&admin).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let response = page(0)
        .bearer_auth(&admin)
        .header(IF_NONE_MATCH, &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_MODIFIED);

    // The file is replaced by one of another size, so the stored offsets no
    // longer describe it. Clients get a conflict instead of bytes from the
    // wrong place, and the rescan the conflict starts fixes the index.
    let replaced = cbz(&[
        ("01.png", &BLUE_PNG),
        ("02.png", &RED_PNG),
        ("03.png", &RED_PNG),
    ]);
    std::fs::write(folder.join("book.cbz"), &replaced).unwrap();
    let response = page(0).bearer_auth(&admin).send().await.unwrap();
    assert_error(response, StatusCode::CONFLICT, "content_changed").await;
    server
        .wait_until(|| async {
            let pages = body(
                server
                    .get(&format!("/api/v1/publications/{id}/pages"))
                    .bearer_auth(&admin)
                    .send()
                    .await
                    .unwrap(),
            )
            .await;
            pages["items"].as_array().is_some_and(|p| p.len() == 3)
        })
        .await;
    let response = page(0)
        .bearer_auth(&admin)
        .header(IF_NONE_MATCH, &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the old ETag no longer matches"
    );
    assert_eq!(response.bytes().await.unwrap().as_ref(), BLUE_PNG);
}

#[tokio::test(flavor = "multi_thread")]
async fn uploads_land_inside_the_library_folder() {
    let server = Server::start().await;
    let admin = server.admin().await;
    let folder = server.folder("uploads", &[]);
    let library = server.folder_library(&admin, "Uploads", &folder).await;
    let book = cbz(&[("01.png", &RED_PNG)]);
    let file = |path: &str| server.put(&format!("/api/v1/libraries/{library}/files/{path}"));

    // `..` arrives percent-encoded, as a client would have to send it.
    let response = file("..%2Fescape.cbz")
        .bearer_auth(&admin)
        .body(book.clone())
        .send()
        .await
        .unwrap();
    assert_error(response, StatusCode::BAD_REQUEST, "bad_request").await;
    assert!(!server.data.path().join("escape.cbz").exists());

    let response = file("Series/one.cbz")
        .bearer_auth(&admin)
        .body(book.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let publication = body(response).await;
    assert_eq!(publication["format"], "cbz");
    assert_eq!(publication["pageCount"], 1);
    assert_eq!(
        std::fs::read(folder.join("Series/one.cbz")).unwrap(),
        book,
        "the upload is kept byte for byte"
    );
    let id = publication["id"].as_i64().unwrap();
    let response = server
        .get(&format!("/api/v1/publications/{id}/pages/0"))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap();
    assert_eq!(response.bytes().await.unwrap().as_ref(), RED_PNG);

    // Sending the same file again, as a client retrying does, is answered
    // with the publication it already made.
    let response = file("Series/one.cbz")
        .bearer_auth(&admin)
        .body(book.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body(response).await["id"], id);

    // A scan missed the file, as when its drive is away. Once it's back,
    // sending it again finds the book there, without waiting for a scan.
    let away = server.data.path().join("away");
    std::fs::rename(folder.join("Series"), &away).unwrap();
    server.rescan(&admin, library).await;
    let missing = server.publications(&admin, library).await;
    assert_eq!(missing[0]["available"], false);
    std::fs::rename(&away, folder.join("Series")).unwrap();
    let response = file("Series/one.cbz")
        .bearer_auth(&admin)
        .body(book.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let back = body(response).await;
    assert_eq!(back["id"], id);
    assert_eq!(back["available"], true);

    // Nothing is ever replaced through an upload: not by a file of another
    // size, refused before its body is read, nor by one of the same size.
    let other = cbz(&[("01.png", &RED_PNG), ("02.png", &BLUE_PNG)]);
    let mut same_size = book.clone();
    let middle = same_size.len() / 2;
    same_size[middle] ^= 1;
    for replacement in [other, same_size] {
        let response = file("Series/one.cbz")
            .bearer_auth(&admin)
            .body(replacement)
            .send()
            .await
            .unwrap();
        assert_error(response, StatusCode::CONFLICT, "file_exists").await;
    }
    assert_eq!(std::fs::read(folder.join("Series/one.cbz")).unwrap(), book);

    // A folder or a link at the path is never replaced or written through,
    // whether or not the request says how long its body is.
    std::fs::create_dir(folder.join("Series/folder.cbz")).unwrap();
    let outside = server.data.path().join("outside.cbz");
    std::fs::write(&outside, &book).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, folder.join("Series/link.cbz")).unwrap();
    #[cfg(not(unix))]
    std::fs::create_dir(folder.join("Series/link.cbz")).unwrap();
    for path in ["Series/folder.cbz", "Series/link.cbz"] {
        let response = file(path)
            .bearer_auth(&admin)
            .body(book.clone())
            .send()
            .await
            .unwrap();
        assert_error(response, StatusCode::CONFLICT, "file_exists").await;

        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let address = server.url("").trim_start_matches("http://").to_owned();
        let mut socket = tokio::net::TcpStream::connect(&address).await.unwrap();
        let mut request = format!(
            "PUT /api/v1/libraries/{library}/files/{path} HTTP/1.1\r\n\
             Host: {address}\r\nAuthorization: Bearer {admin}\r\n\
             Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n\
             {:x}\r\n",
            book.len()
        )
        .into_bytes();
        request.extend_from_slice(&book);
        request.extend_from_slice(b"\r\n0\r\n\r\n");
        // In one write: the server can answer from the headers alone and
        // hang up, and a second write would then fail.
        socket.write_all(&request).await.unwrap();
        let mut answer = Vec::new();
        socket.read_to_end(&mut answer).await.unwrap();
        let answer = String::from_utf8_lossy(&answer);
        assert!(answer.starts_with("HTTP/1.1 409"), "{path}: {answer}");
        assert!(answer.contains("file_exists"), "{path}: {answer}");
    }
    assert_eq!(std::fs::read(&outside).unwrap(), book);
    std::fs::remove_dir(folder.join("Series/folder.cbz")).unwrap();
    std::fs::remove_file(folder.join("Series/link.cbz"))
        .or_else(|_| std::fs::remove_dir(folder.join("Series/link.cbz")))
        .unwrap();

    // A link to a folder outside the library is refused before any folder
    // is made beyond it.
    #[cfg(unix)]
    {
        let elsewhere = server.data.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, folder.join("Series/out")).unwrap();
        let response = file("Series/out/made/deeper/one.cbz")
            .bearer_auth(&admin)
            .body(book.clone())
            .send()
            .await
            .unwrap();
        assert_error(response, StatusCode::BAD_REQUEST, "bad_request").await;
        assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
        std::fs::remove_file(folder.join("Series/out")).unwrap();
    }

    // A book that can't be opened is answered like a broken comic, not
    // recorded as a book: a ZIP's first bytes and then noise, named .epub.
    let mut broken = b"PK\x03\x04".to_vec();
    broken.extend((0u32..4096).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8));
    let response = file("Series/broken.epub")
        .bearer_auth(&admin)
        .body(broken)
        .send()
        .await
        .unwrap();
    assert_error(
        response,
        StatusCode::UNPROCESSABLE_ENTITY,
        "unreadable_file",
    )
    .await;
    assert_eq!(server.publications(&admin, library).await.len(), 1);
    // The file itself is kept, as the answer says.
    std::fs::remove_file(folder.join("Series/broken.epub")).unwrap();

    // An upload whose connection drops partway leaves nothing behind, and
    // the same path can be uploaded afterwards.
    {
        use tokio::io::AsyncWriteExt;
        let address = server.url("").trim_start_matches("http://").to_owned();
        let mut socket = tokio::net::TcpStream::connect(&address).await.unwrap();
        let head = format!(
            "PUT /api/v1/libraries/{library}/files/Series/cut.cbz HTTP/1.1\r\n\
             Host: {address}\r\nAuthorization: Bearer {admin}\r\n\
             Content-Length: {}\r\n\r\n",
            book.len()
        );
        socket.write_all(head.as_bytes()).await.unwrap();
        socket.write_all(&book[..book.len() / 2]).await.unwrap();
        socket.flush().await.unwrap();
        drop(socket);
    }
    let names = || {
        let mut names: Vec<_> = std::fs::read_dir(folder.join("Series"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    };
    server.wait_until(|| async { names() == ["one.cbz"] }).await;
    let response = file("Series/cut.cbz")
        .bearer_auth(&admin)
        .body(book.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    std::fs::remove_file(folder.join("Series/cut.cbz")).unwrap();

    // A body that isn't the format its name claims leaves nothing behind.
    let response = file("Series/two.cbz")
        .bearer_auth(&admin)
        .body("not an archive")
        .send()
        .await
        .unwrap();
    assert_error(response, StatusCode::BAD_REQUEST, "bad_request").await;
    let left: Vec<_> = std::fs::read_dir(folder.join("Series"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(left, ["one.cbz"]);

    // Readers can't upload.
    let reader = server.reader(&admin, "reader", &[library]).await;
    let response = file("Series/three.cbz")
        .bearer_auth(&reader)
        .body(book)
        .send()
        .await
        .unwrap();
    assert_error(response, StatusCode::FORBIDDEN, "forbidden").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn zipped_fictionbooks_are_books() {
    let server = Server::start().await;
    let admin = server.admin().await;
    let fb2 = br#"<?xml version="1.0" encoding="UTF-8"?>
<FictionBook xmlns="http://www.gribuser.ru/xml/fictionbook/2.0">
  <description><title-info><book-title>The Zipped Book</book-title></title-info></description>
  <body><section><p>Hello.</p></section></body>
</FictionBook>"#;
    let zipped = cbz(&[("The Zipped Book.fb2", fb2)]);
    let folder = server.folder(
        "books",
        &[
            ("zipped.fb2.zip", &zipped),
            ("plain.fb2", fb2),
            ("other.zip", &cbz(&[("notes.txt", b"x")])),
        ],
    );
    let library = server.folder_library(&admin, "Books", &folder).await;

    let mut publications = server.publications(&admin, library).await;
    publications.sort_by_key(|p| p["title"].as_str().unwrap_or_default().to_owned());
    // The plain and zipped books are read alike; a ZIP without a FictionBook isn't a book.
    assert_eq!(
        publications
            .iter()
            .map(|p| (p["title"].as_str().unwrap(), p["format"].as_str().unwrap()))
            .collect::<Vec<_>>(),
        [("The Zipped Book", "fb2"), ("The Zipped Book", "fb2")],
        "{publications:?}"
    );
    for publication in &publications {
        let id = publication["id"].as_i64().unwrap();
        let response = server
            .get(&format!("/api/v1/publications/{id}/file"))
            .bearer_auth(&admin)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let content_type = response.headers()[CONTENT_TYPE]
            .to_str()
            .unwrap()
            .to_owned();
        let bytes = response.bytes().await.unwrap();
        if bytes.starts_with(b"PK") {
            assert_eq!(content_type, "application/x-zip-compressed-fb2");
            assert_eq!(bytes.as_ref(), zipped);
        } else {
            assert_eq!(content_type, "application/x-fictionbook+xml");
        }
    }
}

/// Lists shrink for clients that ask; images are compressed already.
#[tokio::test(flavor = "multi_thread")]
async fn lists_are_compressed_for_clients_that_accept_it_and_pages_are_not() {
    let server = Server::start().await;
    let admin = server.admin().await;
    // Over 1 KB, so its size alone would have it compressed.
    let mut image = BLUE_PNG.to_vec();
    image.resize(4096, 0);
    let book = cbz(&[("01.png", &image)]);
    let names: Vec<String> = (0..20).map(|i| format!("book {i}.cbz")).collect();
    let files: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &book[..])).collect();
    let folder = server.folder("comics", &files);
    let library = server.folder_library(&admin, "Comics", &folder).await;
    let id = server.publications(&admin, library).await[0]["id"].clone();

    // With the header set by hand, reqwest leaves the answer as it was sent.
    let get = async |path: String, encoding: &str| {
        let request = server.get(&path).bearer_auth(&admin);
        let request = request.header("accept-encoding", encoding);
        request.send().await.unwrap()
    };
    let list = format!("/api/v1/libraries/{library}/publications");
    let small = get(list.clone(), "gzip").await;
    assert_eq!(small.headers()["content-encoding"], "gzip");
    let plain = get(list, "identity").await;
    assert!(!plain.headers().contains_key("content-encoding"));
    assert!(small.bytes().await.unwrap().len() * 2 < plain.bytes().await.unwrap().len());

    let page = get(format!("/api/v1/publications/{id}/pages/0"), "gzip").await;
    assert!(!page.headers().contains_key("content-encoding"));
    assert_eq!(page.bytes().await.unwrap().as_ref(), image);
}
