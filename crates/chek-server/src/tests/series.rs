//! Renaming a series by hand, which scans keep, and walking a series in
//! either direction.

use reqwest::StatusCode;
use serde_json::json;

use super::{RED_PNG, Server, assert_error, body, cbz};

#[tokio::test(flavor = "multi_thread")]
async fn series_edits_survive_rescans_until_cleared() {
    let server = Server::start().await;
    let admin = server.admin().await;
    let book = cbz(&[("01.png", &RED_PNG)]);
    let folder = server.folder(
        "comics",
        &[("Night Watch/01.cbz", &book), ("Night Watch/02.cbz", &book)],
    );
    let library = server.folder_library(&admin, "Comics", &folder).await;
    let reader = server.reader(&admin, "reader", &[library]).await;
    let publications = server.publications(&admin, library).await;
    let series = publications[0]["series"]["id"].as_i64().unwrap();
    assert_eq!(publications[0]["series"]["title"], "Night Watch");
    let path = format!("/api/v1/series/{series}");

    let response = server
        .patch(&path)
        .bearer_auth(&reader)
        .json(&json!({ "title": "Mine" }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response = server
        .patch(&path)
        .bearer_auth(&admin)
        .json(&json!({ "title": "  " }))
        .send()
        .await
        .unwrap();
    assert_error(response, StatusCode::BAD_REQUEST, "bad_request").await;

    let response = server
        .patch(&path)
        .bearer_auth(&admin)
        .json(&json!({ "title": "Night Watch Omnibus" }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let edited = body(response).await;
    assert_eq!(edited["title"], "Night Watch Omnibus");
    assert_eq!(edited["editedFields"], json!(["title"]));

    // The scan derives "Night Watch" from the folder again and the edit
    // is written back over it.
    let response = server
        .post(&format!("/api/v1/libraries/{library}/scan"))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success(), "{}", response.status());
    server.wait_for_scan(&admin, library).await;
    let listed = server
        .read(&reader, &format!("/api/v1/libraries/{library}/series"))
        .await;
    assert_eq!(listed["items"][0]["title"], "Night Watch Omnibus");
    let found = server.read(&reader, "/api/v1/search?q=Omnibus").await;
    assert_eq!(found["items"].as_array().map(Vec::len), Some(2), "{found}");

    let response = server
        .delete(&format!("{path}/edits"))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let restored = body(response).await;
    assert_eq!(restored["title"], "Night Watch");
    assert_eq!(restored["editedFields"], json!([]));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_series_lists_what_comes_before_and_after_a_publication() {
    let server = Server::start().await;
    let admin = server.admin().await;
    let book = cbz(&[("01.png", &RED_PNG)]);
    let folder = server.folder(
        "comics",
        &[
            ("Night Watch/01.cbz", &book),
            ("Night Watch/02.cbz", &book),
            ("Night Watch/03.cbz", &book),
            ("Night Watch/Extras.cbz", &book),
        ],
    );
    let library = server.folder_library(&admin, "Comics", &folder).await;
    let publications = server.publications(&admin, library).await;
    let series = publications[0]["series"]["id"].as_i64().unwrap();
    let ids: Vec<i64> = publications
        .iter()
        .map(|p| p["id"].as_i64().unwrap())
        .collect();
    assert_eq!(ids.len(), 4);
    let list = async |query: String| -> Vec<i64> {
        let page = server
            .read(
                &admin,
                &format!("/api/v1/series/{series}/publications?{query}"),
            )
            .await;
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["id"].as_i64().unwrap())
            .collect()
    };

    assert_eq!(list(String::new()).await, ids);
    let backwards: Vec<i64> = ids.iter().rev().copied().collect();
    assert_eq!(list("order=desc".into()).await, backwards);
    assert_eq!(list(format!("cursor={}&limit=1", ids[1])).await, [ids[2]]);
    assert_eq!(
        list(format!("cursor={}&limit=1&order=desc", ids[1])).await,
        [ids[0]]
    );
    // The unnumbered extra comes last, so the one before it is number 3.
    assert_eq!(
        list(format!("cursor={}&limit=1&order=desc", ids[3])).await,
        [ids[2]]
    );
    assert!(
        list(format!("cursor={}&order=desc", ids[0]))
            .await
            .is_empty()
    );
    assert!(list(format!("cursor={}", ids[3])).await.is_empty());

    let response = server
        .get(&format!(
            "/api/v1/series/{series}/publications?order=sideways"
        ))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_library_pages_through_its_series_without_gaps() {
    let server = Server::start().await;
    let admin = server.admin().await;
    let book = cbz(&[("01.png", &RED_PNG)]);
    // Two folders named alike make two series with the same sort title,
    // which paging has to tell apart by id.
    let folder = server.folder(
        "comics",
        &[
            ("Atlas/01.cbz", &book),
            ("Atlas/02.cbz", &book),
            ("Shelf A/Night Watch/01.cbz", &book),
            ("Shelf A/Night Watch/02.cbz", &book),
            ("Shelf B/Night Watch/01.cbz", &book),
            ("Shelf B/Night Watch/Extras.cbz", &book),
            ("Zero.cbz", &book),
        ],
    );
    let library = server.folder_library(&admin, "Comics", &folder).await;
    let ids = async |query: String| -> (Vec<i64>, Option<String>) {
        let page = server
            .read(
                &admin,
                &format!("/api/v1/libraries/{library}/publications?{query}"),
            )
            .await;
        let ids = page["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["id"].as_i64().unwrap())
            .collect();
        (ids, page["nextCursor"].as_str().map(str::to_owned))
    };

    let (whole, _) = ids(String::new()).await;
    assert_eq!(whole.len(), 7);
    for limit in [1, 2, 3] {
        let mut paged = Vec::new();
        let mut cursor = None;
        loop {
            let query = match &cursor {
                Some(cursor) => format!("limit={limit}&cursor={cursor}"),
                None => format!("limit={limit}"),
            };
            let (page, next) = ids(query).await;
            paged.extend(page);
            match next {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        assert_eq!(paged, whole, "pages of {limit}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_library_lists_its_series_by_what_was_added_or_read_last_and_from_a_letter() {
    let server = Server::start().await;
    let admin = server.admin().await;
    let book = cbz(&[("01.png", &RED_PNG)]);
    let folder = server.folder(
        "comics",
        &[
            ("100 Nights/01.cbz", &book),
            ("Apple/01.cbz", &book),
            ("Mango/01.cbz", &book),
            ("mint/01.cbz", &book),
            ("Élan/01.cbz", &book),
        ],
    );
    let library = server.folder_library(&admin, "Comics", &folder).await;
    let reader = server.reader(&admin, "reader", &[library]).await;
    let path = format!("/api/v1/libraries/{library}/series");
    // Every title a list answers, a page of two at a time.
    let titles = async |token: &str, query: &str| {
        let mut titles = Vec::new();
        let mut cursor = String::new();
        loop {
            let page = server
                .read(token, &format!("{path}?limit=2&{query}{cursor}"))
                .await;
            for series in page["items"].as_array().unwrap() {
                titles.push(series["title"].as_str().unwrap().to_owned());
            }
            match page["nextCursor"].as_str() {
                Some(next) => cursor = format!("&cursor={next}"),
                None => return titles,
            }
        }
    };

    let by_title = ["100 Nights", "Apple", "Mango", "mint", "Élan"];
    assert_eq!(titles(&reader, "").await, by_title);
    assert_eq!(titles(&reader, "sort=title&from=%23").await, by_title);
    assert_eq!(titles(&reader, "from=M").await, by_title[2..]);
    assert_eq!(titles(&reader, "from=%C3%89").await, by_title[4..]);
    let letters = server.read(&reader, &format!("{path}/letters")).await;
    assert_eq!(letters, json!({ "items": ["#", "A", "M", "É"] }));

    // A book added to a series brings it to the front.
    std::fs::write(folder.join("Mango/02.cbz"), &book).unwrap();
    server
        .post(&format!("/api/v1/libraries/{library}/scan"))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap();
    server.wait_for_scan(&admin, library).await;
    let added = titles(&reader, "sort=added").await;
    assert_eq!(added[0], "Mango");
    assert_eq!(added.len(), by_title.len(), "{added:?}");

    // What was read comes first, for its reader only, until it's cleared.
    let mint = server.publications(&admin, library).await;
    let mint = mint
        .iter()
        .find(|p| p["series"]["title"] == "mint")
        .unwrap();
    let place = format!("/api/v1/publications/{}", mint["id"]);
    let read_first = ["mint", "100 Nights", "Apple", "Mango", "Élan"];
    server
        .put(&format!("{place}/finished"))
        .bearer_auth(&reader)
        .send()
        .await
        .unwrap();
    assert_eq!(titles(&reader, "sort=read").await, read_first);
    assert_eq!(titles(&admin, "sort=read").await, by_title);
    server
        .delete(&format!("{place}/progress"))
        .bearer_auth(&reader)
        .send()
        .await
        .unwrap();
    assert_eq!(titles(&reader, "sort=read").await, by_title);

    for query in ["sort=size", "sort=added&cursor=5", "sort=read&from=M"] {
        let response = server
            .get(&format!("{path}?{query}"))
            .bearer_auth(&reader)
            .send()
            .await
            .unwrap();
        assert_error(response, StatusCode::BAD_REQUEST, "bad_request").await;
    }
}
