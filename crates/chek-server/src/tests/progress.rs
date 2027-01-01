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

/// Reading the last book on a page before asking for the next one must not
/// move where the next page starts, or it repeats the first page's books.
#[tokio::test(flavor = "multi_thread")]
async fn continue_reading_pages_hold_still_while_a_book_is_read() {
    let server = Server::start().await;
    let admin = server.admin().await;
    let book = cbz(&[("01.png", &RED_PNG), ("02.png", &RED_PNG)]);
    // Two more than an OPDS page holds.
    let names: Vec<_> = (0..52).map(|n| format!("Series/{n:02}.cbz")).collect();
    let files: Vec<_> = names.iter().map(|n| (n.as_str(), &book[..])).collect();
    let folder = server.folder("library", &files);
    let library = server.folder_library(&admin, "Library", &folder).await;
    let get = async |path: &str| {
        let response = server.get(path).bearer_auth(&admin).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        body(response).await
    };
    let all = get(&format!(
        "/api/v1/libraries/{library}/publications?limit=100"
    ))
    .await;
    let all = all["items"].as_array().unwrap();
    assert_eq!(all.len(), 52);
    let progress = |id: &Value| format!("/api/v1/publications/{id}/progress");
    for publication in all {
        let saved = save(&server, &admin, &progress(&publication["id"]), 0, 1).await;
        assert_eq!(saved.status(), StatusCode::OK);
    }

    let ids = |page: &Value| -> Vec<Value> {
        let items = page["items"].as_array().unwrap();
        items
            .iter()
            .map(|i| i["publication"]["id"].clone())
            .collect()
    };
    let path = "/api/v1/me/continue-reading";
    let whole = ids(&get(&format!("{path}?limit=100")).await);
    let first = get(&format!("{path}?limit=50")).await;
    assert_eq!(ids(&first), whole[..50]);
    let feed = get("/opds/v2/continue-reading").await;
    let next = |feed: &Value| {
        let links = feed["links"].as_array().unwrap();
        links
            .iter()
            .find(|l| l["rel"] == "next")
            .map(|l| l["href"].as_str().unwrap().to_owned())
    };
    let next_feed = next(&feed).unwrap();

    // Times are kept to the second, so this moves the book to the front.
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    let last = &whole[49];
    save(&server, &admin, &progress(last), 1, 2).await;
    assert_eq!(&ids(&get(&format!("{path}?limit=1")).await)[0], last);

    let cursor = first["nextCursor"].as_str().unwrap();
    let rest = get(&format!("{path}?limit=50&cursor={cursor}")).await;
    assert_eq!(ids(&rest), whole[50..]);
    assert_eq!(rest["nextCursor"], Value::Null);
    let rest = get(&next_feed).await;
    assert_eq!(rest["publications"].as_array().unwrap().len(), 2);
    assert_eq!(next(&rest), None);

    // A cursor from an older server is only the id. It goes on from where
    // that book is now.
    let old = get(&format!("{path}?limit=100&cursor={last}")).await;
    assert_eq!(ids(&old).len(), 51);
    for wrong in ["soon", "soon_1", "2026-12-31T18:30:00Z_", "_1"] {
        let response = server
            .get(&format!("{path}?cursor={wrong}"))
            .bearer_auth(&admin)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{wrong}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_series_lists_each_readers_own_place_in_every_book() {
    let server = Server::start().await;
    let admin = server.admin().await;
    let book = cbz(&[("01.png", &RED_PNG), ("02.png", &RED_PNG)]);
    let folder = server.folder(
        "library",
        &[("Saga/Saga 01.cbz", &book), ("Saga/Saga 02.cbz", &book)],
    );
    let library = server.folder_library(&admin, "Library", &folder).await;
    let books = server.publications(&admin, library).await;
    let series = books[0]["series"]["id"].as_i64().unwrap();
    let list = format!("/api/v1/series/{series}/publications");
    let mut finished = locator(2);
    finished["locations"]["totalProgression"] = json!(1.0);
    let id = books[0]["id"].as_i64().unwrap();
    let response = server
        .put(&format!("/api/v1/publications/{id}/progress"))
        .bearer_auth(&admin)
        .json(&json!({ "expectedRevision": 0, "locator": finished }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let listed = body(server.get(&list).bearer_auth(&admin).send().await.unwrap()).await;
    assert_eq!(listed["items"][0]["id"], id);
    assert_eq!(listed["items"][0]["progress"]["revision"], 1);
    assert_eq!(listed["items"][0]["progress"]["locator"], finished);
    assert_eq!(listed["items"][1]["progress"], Value::Null);

    let reader = server.reader(&admin, "reader", &[library]).await;
    let listed = body(server.get(&list).bearer_auth(&reader).send().await.unwrap()).await;
    assert_eq!(listed["items"][0]["progress"], Value::Null);
}

#[tokio::test(flavor = "multi_thread")]
async fn books_and_series_are_marked_finished_and_unread() {
    let server = Server::start().await;
    let admin = server.admin().await;
    let book = cbz(&[("01.png", &RED_PNG), ("02.png", &RED_PNG)]);
    let folder = server.folder(
        "library",
        &[("Saga/Saga 01.cbz", &book), ("Saga/Saga 02.cbz", &book)],
    );
    let library = server.folder_library(&admin, "Library", &folder).await;
    let books = server.publications(&admin, library).await;
    let series = books[0]["series"]["id"].as_i64().unwrap();
    let id = books[0]["id"].as_i64().unwrap();
    let place = format!("/api/v1/publications/{id}/progress");
    let finish = |of: &str| {
        let request = server.put(&format!("/api/v1/{of}/finished"));
        request.bearer_auth(&admin).send()
    };
    let clear = |of: &str| {
        let request = server.delete(&format!("/api/v1/{of}/progress"));
        request.bearer_auth(&admin).send()
    };
    let (book, series_path) = (format!("publications/{id}"), format!("series/{series}"));
    let save = |revision: i64| {
        let request = server
            .put(&place)
            .bearer_auth(&admin)
            .json(&json!({ "expectedRevision": revision, "locator": locator(1) }));
        async move { request.send().await.unwrap() }
    };
    let listed = || async {
        let path = format!("/api/v1/series/{series}/publications");
        let page = body(server.get(&path).bearer_auth(&admin).send().await.unwrap()).await;
        [0, 1].map(|n| page["items"][n]["progress"]["locator"].clone())
    };
    let reading = || async {
        let path = "/api/v1/me/continue-reading";
        let page = body(server.get(path).bearer_auth(&admin).send().await.unwrap()).await;
        page["items"].as_array().unwrap().len()
    };

    // A started book stays on its page, and is finished.
    assert_eq!(save(0).await.status(), StatusCode::OK);
    assert_eq!(reading().await, 1);
    let marked = body(finish(&book).await.unwrap()).await;
    assert_eq!(marked["revision"], 2);
    assert_eq!(marked["locator"]["href"], locator(1)["href"]);
    assert_eq!(marked["locator"]["locations"]["totalProgression"], 1);
    assert_eq!(reading().await, 0);
    let again = body(finish(&book).await.unwrap()).await;
    assert_eq!(again["revision"], 2, "marking again changes nothing");

    // The rest of the series has never been opened.
    let response = finish(&series_path).await.unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let [_, second] = listed().await;
    assert_eq!(second["locations"]["totalProgression"], 1);
    assert_eq!(second["locations"]["position"], 2);

    // Unread: nothing is listed, and a save from before is a conflict.
    let response = clear(&series_path).await.unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(listed().await, [Value::Null, Value::Null]);
    assert_eq!(reading().await, 0);
    let stale = save(2).await;
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    let current = body(stale).await["current"].clone();
    assert_eq!(current["locator"], Value::Null);
    assert_eq!(
        save(current["revision"].as_i64().unwrap()).await.status(),
        StatusCode::OK
    );
    let cleared = body(clear(&book).await.unwrap()).await;
    assert_eq!(cleared["locator"], Value::Null);
    assert_eq!(cleared["revision"], 5);

    // Another reader without the library is told nothing is there.
    let reader = server.reader(&admin, "reader", &[]).await;
    let hidden = server
        .delete(&place)
        .bearer_auth(&reader)
        .send()
        .await
        .unwrap();
    assert_eq!(hidden.status(), StatusCode::NOT_FOUND);
}
