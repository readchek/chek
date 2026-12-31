//! Extension repositories: who may add and change them, and the addresses
//! and credentials refused before the server fetches anything. Also what
//! an installed extension answers when its file can't be found.

use chek_catalog::{Catalog, ExtensionInstall};
use reqwest::StatusCode;
use serde_json::json;

use super::{Server, assert_error, body};

#[tokio::test(flavor = "multi_thread")]
async fn readers_add_repositories_only_when_the_admin_allows() {
    let server = Server::start().await;
    let admin = server.admin().await;
    let reader = server.reader(&admin, "reader", &[]).await;

    let list = body(
        server
            .get("/api/v1/extension-repositories")
            .bearer_auth(&reader)
            .send()
            .await
            .unwrap(),
    )
    .await;
    let official = &list["items"][0];
    assert_eq!(official["url"], "https://chek.page/extensions/index.json");
    assert_eq!(official["allowListed"], true);
    assert_eq!(official["hasCredentials"], false);
    let official_url = official["url"].clone();
    let official = official["id"].as_i64().unwrap();

    let add = |token: &str, request: serde_json::Value| {
        server
            .post("/api/v1/extension-repositories")
            .bearer_auth(token)
            .json(&request)
            .send()
    };
    assert_error(
        add(&reader, json!({ "url": "example.org/chek" }))
            .await
            .unwrap(),
        StatusCode::FORBIDDEN,
        "repository_not_allowed",
    )
    .await;

    let response = server
        .put("/api/v1/settings")
        .bearer_auth(&admin)
        .json(&json!({ "allowAnyRepository": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let settings = body(
        server
            .get("/api/v1/settings")
            .bearer_auth(&reader)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(settings["allowAnyRepository"], true);
    // Comments stay off until an admin turns them on, and a change that
    // names one setting keeps the others.
    assert_eq!(settings["extensionComments"], false);
    let settings = body(
        server
            .put("/api/v1/settings")
            .bearer_auth(&admin)
            .json(&json!({ "extensionComments": true }))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(settings["extensionComments"], true);
    assert_eq!(settings["allowAnyRepository"], true);
    // The allow list's repositories are already the reader's.
    assert_error(
        add(&reader, json!({ "url": official_url })).await.unwrap(),
        StatusCode::CONFLICT,
        "repository_exists",
    )
    .await;
    assert_error(
        server
            .put("/api/v1/settings")
            .bearer_auth(&reader)
            .json(&json!({ "extensionComments": false }))
            .send()
            .await
            .unwrap(),
        StatusCode::FORBIDDEN,
        "forbidden",
    )
    .await;

    // Refused before anything is fetched: a password in the address would
    // be shown to everyone, and an empty header list can't sign in.
    assert_error(
        add(
            &reader,
            json!({ "url": "https://reader:secret@example.org/chek" }),
        )
        .await
        .unwrap(),
        StatusCode::BAD_REQUEST,
        "bad_request",
    )
    .await;
    assert_error(
        add(
            &reader,
            json!({ "url": "example.org/chek", "credentials": { "type": "headers", "headers": [] } }),
        )
        .await
        .unwrap(),
        StatusCode::BAD_REQUEST,
        "bad_request",
    )
    .await;

    // The allow list is the admin's to change.
    let response = server
        .patch(&format!("/api/v1/extension-repositories/{official}"))
        .bearer_auth(&reader)
        .json(&json!({ "credentials": null }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

/// A backup of only the database leaves installs without their files. With
/// the repository down too, they stay installed and say what's wrong.
#[tokio::test(flavor = "multi_thread")]
async fn an_extension_whose_file_is_lost_says_so() {
    let server = Server::start().await;
    let admin = server.admin().await;
    let catalog = Catalog::open(&server.data.path().join("chek.db")).unwrap();
    let digest = "0".repeat(64);
    let index = json!({ "extensions": [{
        "id": "test.lost", "name": "Lost", "version": "1.0.0", "file": "lost.wasm",
        "sha256": digest, "sites": ["example.org"],
    }] });
    let repository = catalog
        .add_extension_repository(
            // Nothing listens on port 1, so no request leaves the machine.
            "https://127.0.0.1:1/index.json",
            None,
            None,
            &index.to_string(),
            None,
        )
        .unwrap();
    catalog
        .save_extension_install(&ExtensionInstall {
            user_id: 1,
            extension_id: "test.lost".to_owned(),
            repository_id: repository.id,
            name: "Lost".to_owned(),
            version: "1.0.0".to_owned(),
            sha256: digest,
            sites: "[\"example.org\"]".to_owned(),
            languages: "[]".to_owned(),
            formats: "[\"images\"]".to_owned(),
            comments: None,
            installed_at: String::new(),
        })
        .unwrap();

    let get = |path: &str| server.get(path).bearer_auth(&admin).send();
    assert_error(
        get("/api/v1/me/extensions/test.lost/search?query=any")
            .await
            .unwrap(),
        StatusCode::BAD_GATEWAY,
        "extension_missing",
    )
    .await;
    let list = body(get("/api/v1/me/extensions").await.unwrap()).await;
    assert_eq!(list["items"][0]["id"], "test.lost");
    assert_eq!(list["items"][0]["fileMissing"], true);
}
