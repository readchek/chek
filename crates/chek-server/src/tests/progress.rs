//! Reading progress sync between devices, and the OPDS sign-in challenge.

use reqwest::StatusCode;
use reqwest::header::{LINK, WWW_AUTHENTICATE};
use serde_json::{Value, json};

use super::{PASSWORD, RED_PNG, Server, assert_error, body, cbz, locator};

#[tokio::test(flavor = "multi_thread")]
async fn progress_saves_name_the_revision_they_replace() {
    let server = Server::start().await;
    let admin = server.admin().await;
    let book = cbz(&[("01.png", &RED_PNG), ("02.png", &RED_PNG)]);
    let folder = server.folder("library", &[("book.cbz", &book)]);
    let library = server.folder_library(&admin, "Library", &folder).await;
    let id = server.publications(&admin, library).await[0]["id"]
        .as_i64()
        .unwrap();
    let progress = format!("/api/v1/publications/{id}/progress");
    // Two devices signed in to the same account.
    let phone = server.sign_in("admin", PASSWORD).await;
    let phone = body(phone).await["token"].as_str().unwrap().to_owned();

    let saved = body(
        server
            .get(&progress)
            .bearer_auth(&admin)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(saved["revision"], 0);
    assert!(saved["locator"].is_null());

    let response = server
        .put(&progress)
        .bearer_auth(&admin)
        .json(&json!({ "expectedRevision": 0, "locator": locator(1) }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body(response).await["revision"], 1);

    // The phone hasn't seen revision 1, so its save is refused with the
    // position it would have overwritten, never merged by the server.
    let response = server
        .put(&progress)
        .bearer_auth(&phone)
        .json(&json!({ "expectedRevision": 0, "locator": locator(2) }))
        .send()
        .await
        .unwrap();
    let conflict = assert_error(response, StatusCode::CONFLICT, "progress_conflict").await;
    assert_eq!(conflict["current"]["revision"], 1);
    assert_eq!(conflict["current"]["locator"], locator(1));

    let response = server
        .put(&progress)
        .bearer_auth(&phone)
        .json(&json!({ "expectedRevision": 1, "locator": locator(2) }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let saved = body(
        server
            .get(&progress)
            .bearer_auth(&admin)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(saved["revision"], 2);
    assert_eq!(saved["locator"], locator(2));
}

#[tokio::test(flavor = "multi_thread")]
async fn opds_asks_for_basic_credentials() {
    let server = Server::start().await;
    server.admin().await;

    let response = server.get("/opds/v2/catalog").send().await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let challenge = response.headers()[WWW_AUTHENTICATE].to_str().unwrap();
    assert!(challenge.starts_with("Basic realm=\"Chek\""), "{challenge}");

    // Behind a proxy, the sign-in document is at the address people use.
    let response = server
        .get("/opds/v2/catalog")
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-host", "books.example")
        .send()
        .await
        .unwrap();
    let link = response.headers()[LINK].to_str().unwrap();
    assert!(
        link.starts_with("<https://books.example/opds/v2/auth>"),
        "{link}"
    );

    let response = server
        .get("/opds/v2/catalog")
        .basic_auth("admin", Some("wrong password"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let response = server
        .get("/opds/v2/catalog")
        .basic_auth("admin", Some(PASSWORD))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

/// One library with one two-page comic, and the path of its progress.
async fn one_book(server: &Server, admin: &str) -> (i64, i64, String) {
    let book = cbz(&[("01.png", &RED_PNG), ("02.png", &RED_PNG)]);
    let folder = server.folder("library", &[("Series/book.cbz", &book)]);
    let library = server.folder_library(admin, "Library", &folder).await;
    let id = server.publications(admin, library).await[0]["id"]
        .as_i64()
        .unwrap();
    (library, id, format!("/api/v1/publications/{id}/progress"))
}

async fn second_device(server: &Server) -> String {
    let response = server.sign_in("admin", PASSWORD).await;
    body(response).await["token"].as_str().unwrap().to_owned()
}

async fn save(
    server: &Server,
    token: &str,
    path: &str,
    expected: i64,
    position: u64,
) -> reqwest::Response {
    server
        .put(path)
        .bearer_auth(token)
        .json(&json!({ "expectedRevision": expected, "locator": locator(position) }))
        .send()
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_save_sent_twice_is_kept_once() {
    let server = Server::start().await;
    let admin = server.admin().await;
    let (_, _, progress) = one_book(&server, &admin).await;

    assert_eq!(
        body(save(&server, &admin, &progress, 0, 1).await).await["revision"],
        1
    );
    // The answer never arrived, so the device sends the same save again.
    let again = save(&server, &admin, &progress, 0, 1).await;
    assert_eq!(again.status(), StatusCode::OK);
    let again = body(again).await;
    assert_eq!(again["revision"], 1);
    assert_eq!(again["locator"], locator(1));

    // Another device that happens to be at the same place has nothing to
    // choose between either.
    let phone = second_device(&server).await;
    let same = save(&server, &phone, &progress, 0, 1).await;
    assert_eq!(same.status(), StatusCode::OK);
    assert_eq!(body(same).await["revision"], 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_old_save_that_arrives_late_never_moves_the_place_back() {
    let server = Server::start().await;
    let admin = server.admin().await;
    let (_, _, progress) = one_book(&server, &admin).await;

    // The device saved page 2 on revision 0. A save of page 1 it sent
    // earlier, also on revision 0, was held up on the way and lands now.
    assert_eq!(
        body(save(&server, &admin, &progress, 0, 2).await).await["revision"],
        1
    );
    let late = save(&server, &admin, &progress, 0, 1).await;
    let conflict = assert_error(late, StatusCode::CONFLICT, "progress_conflict").await;
    assert_eq!(conflict["current"]["locator"], locator(2));
    let kept = body(
        server
            .get(&progress)
            .bearer_auth(&admin)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(kept["revision"], 1);
    assert_eq!(kept["locator"], locator(2));
}

#[tokio::test(flavor = "multi_thread")]
async fn two_devices_saving_at_once_never_both_win() {
    let server = Server::start().await;
    let admin = server.admin().await;
    let (_, _, progress) = one_book(&server, &admin).await;
    let phone = second_device(&server).await;

    for round in 0..10 {
        let (a, b) = tokio::join!(
            save(&server, &admin, &progress, round, round as u64 * 2 + 1),
            save(&server, &phone, &progress, round, round as u64 * 2 + 2),
        );
        let statuses = [a.status(), b.status()];
        assert!(statuses.contains(&StatusCode::OK), "{statuses:?}");
        assert!(statuses.contains(&StatusCode::CONFLICT), "{statuses:?}");
        let (won, lost) = if a.status() == StatusCode::OK {
            (a, b)
        } else {
            (b, a)
        };
        let won = body(won).await;
        assert_eq!(won["revision"], round + 1);
        // The loser is told the winner's place, which is what was kept.
        assert_eq!(body(lost).await["current"], won);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_place_read_offline_waits_through_an_ended_session() {
    let server = Server::start().await;
    let admin = server.admin().await;
    let (_, _, progress) = one_book(&server, &admin).await;
    let phone = second_device(&server).await;
    assert_eq!(
        save(&server, &phone, &progress, 0, 1).await.status(),
        StatusCode::OK
    );

    let response = server
        .post("/api/v1/auth/sign-out")
        .bearer_auth(&phone)
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success());
    // The phone's session is over: its save is refused and changes nothing.
    assert_eq!(
        save(&server, &phone, &progress, 1, 2).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let kept = body(
        server
            .get(&progress)
            .bearer_auth(&admin)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(kept["revision"], 1);

    // Signed in again, the place it read meanwhile saves over the revision
    // it had, since nobody else saved.
    let phone = second_device(&server).await;
    let saved = save(&server, &phone, &progress, 1, 2).await;
    assert_eq!(saved.status(), StatusCode::OK);
    assert_eq!(body(saved).await["revision"], 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_clock_has_no_say() {
    let server = Server::start().await;
    let admin = server.admin().await;
    let (_, _, progress) = one_book(&server, &admin).await;
    // Order comes from revisions alone. A save can't carry a time, so a
    // device whose clock is wrong can't make its place look newer.
    let response = server
        .put(&progress)
        .bearer_auth(&admin)
        .json(&json!({ "expectedRevision": 0, "locator": locator(1), "updatedAt": "2099-01-01T00:00:00Z" }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

/// Scans the library again and gives its publications once `changed` holds
/// for them and the scan is over. A scan starts a moment after it's asked
/// for, so waiting for the library to be idle alone could return before it.
async fn rescan(
    server: &Server,
    admin: &str,
    library: i64,
    changed: impl Fn(&[Value]) -> bool,
) -> Vec<Value> {
    let response = server
        .post(&format!("/api/v1/libraries/{library}/scan"))
        .bearer_auth(admin)
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success(), "{}", response.status());
    server
        .wait_until(|| async { changed(&server.publications(admin, library).await) })
        .await;
    server.wait_for_scan(admin, library).await;
    server.publications(admin, library).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_moved_or_renamed_file_keeps_its_place() {
    let server = Server::start().await;
    let admin = server.admin().await;
    let (library, id, progress) = one_book(&server, &admin).await;
    assert_eq!(
        save(&server, &admin, &progress, 0, 2).await.status(),
        StatusCode::OK
    );

    let root = server.data.path().join("library");
    std::fs::create_dir_all(root.join("Renamed Series")).unwrap();
    std::fs::rename(
        root.join("Series/book.cbz"),
        root.join("Renamed Series/Volume 1.cbz"),
    )
    .unwrap();
    let publications = rescan(&server, &admin, library, |all| {
        all.iter().any(|p| p["title"] == "Volume 1")
    })
    .await;
    assert_eq!(publications.len(), 1, "{publications:?}");
    assert_eq!(
        publications[0]["id"], id,
        "the moved file is the same publication"
    );
    assert_eq!(publications[0]["title"], "Volume 1");
    let kept = body(
        server
            .get(&progress)
            .bearer_auth(&admin)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(kept["revision"], 1);
    assert_eq!(kept["locator"], locator(2));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_copy_of_a_file_is_a_book_of_its_own() {
    let server = Server::start().await;
    let admin = server.admin().await;
    let (library, id, progress) = one_book(&server, &admin).await;
    assert_eq!(
        save(&server, &admin, &progress, 0, 2).await.status(),
        StatusCode::OK
    );

    // The original is still there, so the copy doesn't take its place.
    let root = server.data.path().join("library");
    std::fs::copy(root.join("Series/book.cbz"), root.join("Series/copy.cbz")).unwrap();
    let publications = rescan(&server, &admin, library, |all| all.len() == 2).await;
    assert_eq!(publications.len(), 2, "{publications:?}");
    let copy = publications
        .iter()
        .find(|p| p["id"] != id)
        .expect("a second publication");
    let copy_progress = format!("/api/v1/publications/{}/progress", copy["id"]);
    let none = body(
        server
            .get(&copy_progress)
            .bearer_auth(&admin)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(none["revision"], 0);
    let kept = body(
        server
            .get(&progress)
            .bearer_auth(&admin)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(kept["locator"], locator(2));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replaced_file_keeps_its_place() {
    let server = Server::start().await;
    let admin = server.admin().await;
    let (library, id, progress) = one_book(&server, &admin).await;
    assert_eq!(
        save(&server, &admin, &progress, 0, 2).await.status(),
        StatusCode::OK
    );

    // A better copy of the same book put at the same path.
    let better = cbz(&[
        ("01.png", &RED_PNG),
        ("02.png", &RED_PNG),
        ("03.png", &RED_PNG),
    ]);
    std::fs::write(server.data.path().join("library/Series/book.cbz"), better).unwrap();
    let publications = rescan(&server, &admin, library, |all| all[0]["pageCount"] == 3).await;
    assert_eq!(publications.len(), 1, "{publications:?}");
    assert_eq!(publications[0]["id"], id);
    let kept = body(
        server
            .get(&progress)
            .bearer_auth(&admin)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(kept["revision"], 1);
    assert_eq!(kept["locator"], locator(2));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_goes_away_and_comes_back_keeps_its_place() {
    let server = Server::start().await;
    let admin = server.admin().await;
    let (library, id, progress) = one_book(&server, &admin).await;
    assert_eq!(
        save(&server, &admin, &progress, 0, 2).await.status(),
        StatusCode::OK
    );

    // A drive that's unplugged for one scan and back for the next.
    let root = server.data.path().join("library");
    let away = server.data.path().join("away.cbz");
    std::fs::rename(root.join("Series/book.cbz"), &away).unwrap();
    rescan(&server, &admin, library, |all| {
        all.iter().all(|p| p["available"] == false)
    })
    .await;
    std::fs::rename(&away, root.join("Series/book.cbz")).unwrap();
    let publications = rescan(&server, &admin, library, |all| {
        all.iter().any(|p| p["available"] == true)
    })
    .await;
    assert_eq!(publications.len(), 1, "{publications:?}");
    assert_eq!(publications[0]["id"], id);
    let kept = body(
        server
            .get(&progress)
            .bearer_auth(&admin)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(kept["locator"], locator(2));
}

#[tokio::test(flavor = "multi_thread")]
async fn saving_the_place_already_kept_moves_nothing() {
    let server = Server::start().await;
    let admin = server.admin().await;
    let (_, _, progress) = one_book(&server, &admin).await;
    let phone = second_device(&server).await;
    assert_eq!(
        body(save(&server, &admin, &progress, 0, 2).await).await["revision"],
        1
    );
    let first = body(
        server
            .get(&progress)
            .bearer_auth(&admin)
            .send()
            .await
            .unwrap(),
    )
    .await;

    // The phone opens the book where it is and saves that place, as apps do.
    let opened = save(&server, &phone, &progress, 1, 2).await;
    assert_eq!(opened.status(), StatusCode::OK);
    let opened = body(opened).await;
    assert_eq!(opened["revision"], 1);
    assert_eq!(opened["device"], first["device"]);

    // So the first device, which never heard of the phone, isn't in conflict
    // with it when it reads on.
    let next = save(&server, &admin, &progress, 1, 1).await;
    assert_eq!(next.status(), StatusCode::OK);
    assert_eq!(body(next).await["revision"], 2);
}
