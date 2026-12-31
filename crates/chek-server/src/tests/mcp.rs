//! Assistants signing in with OAuth and using the API through `/mcp`.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::StatusCode;
use reqwest::header::{LOCATION, WWW_AUTHENTICATE};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{PASSWORD, Server, body};

const VERIFIER: &str = "a-code-verifier-of-at-least-forty-three-characters";
const REDIRECT: &str = "http://127.0.0.1/callback";

fn field(html: &str, name: &str) -> String {
    let marker = format!("name=\"{name}\" value=\"");
    let start = html.find(&marker).expect("the form has the field") + marker.len();
    html[start..].split('"').next().unwrap().to_owned()
}

fn query(url: &str, key: &str) -> Option<String> {
    reqwest::Url::parse(url)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
}

async fn rpc(server: &Server, token: &str, method: &str, params: Value) -> Value {
    let response = server
        .post("/mcp")
        .bearer_auth(token)
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    body(response).await
}

/// An MCP client finds how to sign in from `/mcp`'s 401, registers, sends
/// the person to sign in, trades the code for a token and calls the API.
#[tokio::test(flavor = "multi_thread")]
async fn a_client_signs_in_with_oauth_and_calls_the_api() {
    let server = Server::start().await;
    let admin = server.admin().await;
    let base = server.url("");

    let response = server
        .post("/mcp")
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let challenge = response.headers()[WWW_AUTHENTICATE]
        .to_str()
        .unwrap()
        .to_owned();
    assert!(challenge.contains(&format!(
        "resource_metadata=\"{base}/.well-known/oauth-protected-resource/mcp\""
    )));
    let resource = body(
        server
            .get("/.well-known/oauth-protected-resource/mcp")
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(resource["resource"], format!("{base}/mcp"));
    let metadata = body(
        server
            .get("/.well-known/oauth-authorization-server")
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(metadata["issuer"], base);
    assert_eq!(
        metadata["code_challenge_methods_supported"],
        json!(["S256"])
    );

    let registered = body(
        server
            .post("/oauth/register")
            .json(&json!({ "client_name": "Test Assistant", "redirect_uris": [REDIRECT] }))
            .send()
            .await
            .unwrap(),
    )
    .await;
    let client_id = registered["client_id"].as_str().unwrap().to_owned();

    // The browser doesn't follow the redirect back to the client.
    let browser = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(VERIFIER.as_bytes()));
    // A loopback client picks its port when it starts.
    let redirect = "http://127.0.0.1:49152/callback";
    let page = browser
        .get(server.url("/oauth/authorize"))
        .query(&[
            ("response_type", "code"),
            ("client_id", &client_id),
            ("redirect_uri", redirect),
            ("state", "opaque"),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("resource", &format!("{base}/mcp")),
        ])
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(page.contains("Let Test Assistant use your Chek library"));

    let response = browser
        .post(server.url("/oauth/authorize"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(
            serde_urlencoded::to_string([
                ("request", field(&page, "request").as_str()),
                ("name", "admin"),
                ("password", PASSWORD),
            ])
            .unwrap(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let back = response.headers()[LOCATION].to_str().unwrap().to_owned();
    assert!(back.starts_with(redirect));
    assert_eq!(query(&back, "state").as_deref(), Some("opaque"));
    assert_eq!(query(&back, "iss").as_deref(), Some(base.as_str()));
    let code = query(&back, "code").unwrap();

    let wrong = server
        .post("/oauth/token")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(
            serde_urlencoded::to_string([
                ("grant_type", "authorization_code"),
                ("code", code.as_str()),
                ("client_id", client_id.as_str()),
                ("redirect_uri", redirect),
                (
                    "code_verifier",
                    "not-the-verifier-not-the-verifier-not-the-verifier",
                ),
            ])
            .unwrap(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), StatusCode::BAD_REQUEST);
    // Each code gets one try, so a stolen code guessed at is spent.
    let spent = server
        .post("/oauth/token")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(
            serde_urlencoded::to_string([
                ("grant_type", "authorization_code"),
                ("code", code.as_str()),
                ("client_id", client_id.as_str()),
                ("redirect_uri", redirect),
                ("code_verifier", VERIFIER),
            ])
            .unwrap(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(body(spent).await["error"], "invalid_grant");

    // Signing in again, with the right verifier this time.
    let page = browser
        .get(server.url("/oauth/authorize"))
        .query(&[
            ("response_type", "code"),
            ("client_id", &client_id),
            ("redirect_uri", redirect),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ])
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let response = browser
        .post(server.url("/oauth/authorize"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(
            serde_urlencoded::to_string([
                ("request", field(&page, "request").as_str()),
                ("name", "admin"),
                ("password", PASSWORD),
            ])
            .unwrap(),
        )
        .send()
        .await
        .unwrap();
    let code = query(response.headers()[LOCATION].to_str().unwrap(), "code").unwrap();
    let tokens = body(
        server
            .post("/oauth/token")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(
                serde_urlencoded::to_string([
                    ("grant_type", "authorization_code"),
                    ("code", code.as_str()),
                    ("client_id", client_id.as_str()),
                    ("redirect_uri", redirect),
                    ("code_verifier", VERIFIER),
                ])
                .unwrap(),
            )
            .send()
            .await
            .unwrap(),
    )
    .await;
    let token = tokens["access_token"].as_str().unwrap().to_owned();
    assert_eq!(tokens["token_type"], "Bearer");

    // A modern client sends its version with every request.
    let meta = json!({ "_meta": { "io.modelcontextprotocol/protocolVersion": "2026-07-28" } });
    let tools = rpc(&server, &token, "tools/list", meta.clone()).await;
    assert_eq!(tools["result"]["resultType"], "complete");
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "getOverview",
            "findOperations",
            "describeOperation",
            "callOperation",
            "exportChapter"
        ]
    );

    let mut params = meta.clone();
    params["name"] = json!("callOperation");
    params["arguments"] = json!({ "operationId": "listSessions" });
    let called = rpc(&server, &token, "tools/call", params).await;
    let text = called["result"]["content"][0]["text"].as_str().unwrap();
    let sessions: Value = serde_json::from_str(text).unwrap();
    // The person sees the assistant among their devices, and can end it there.
    assert!(
        sessions
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["device"] == "Test Assistant (MCP)" && s["current"] == true)
    );

    let unsupported = rpc(
        &server,
        &token,
        "tools/list",
        json!({ "_meta": { "io.modelcontextprotocol/protocolVersion": "1900-01-01" } }),
    )
    .await;
    assert_eq!(unsupported["error"]["code"], -32022);

    // A legacy client opens with initialize instead.
    let initialized = rpc(
        &server,
        &admin,
        "initialize",
        json!({ "protocolVersion": "2025-06-18" }),
    )
    .await;
    assert_eq!(initialized["result"]["protocolVersion"], "2025-06-18");
}

/// A client may name a bare host as its address, without the `/` that
/// parsing adds, and sends it the same way when it trades the code.
#[tokio::test(flavor = "multi_thread")]
async fn a_client_whose_address_has_no_path_can_sign_in() {
    let server = Server::start().await;
    server.admin().await;
    let redirect = "https://assistant.example";
    let registered = body(
        server
            .post("/oauth/register")
            .json(&json!({ "client_name": "Bare", "redirect_uris": [redirect] }))
            .send()
            .await
            .unwrap(),
    )
    .await;
    let client_id = registered["client_id"].as_str().unwrap();
    let browser = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let page = browser
        .get(server.url("/oauth/authorize"))
        .query(&[
            ("response_type", "code"),
            ("client_id", client_id),
            ("redirect_uri", redirect),
            (
                "code_challenge",
                &URL_SAFE_NO_PAD.encode(Sha256::digest(VERIFIER.as_bytes())),
            ),
            ("code_challenge_method", "S256"),
        ])
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let form = [
        ("request", field(&page, "request")),
        ("name", "admin".to_owned()),
        ("password", PASSWORD.to_owned()),
    ];
    let response = browser
        .post(server.url("/oauth/authorize"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(serde_urlencoded::to_string(&form).unwrap())
        .send()
        .await
        .unwrap();
    let code = query(response.headers()[LOCATION].to_str().unwrap(), "code").unwrap();
    let form = [
        ("grant_type", "authorization_code"),
        ("code", &code),
        ("client_id", client_id),
        ("redirect_uri", redirect),
        ("code_verifier", VERIFIER),
    ];
    let tokens = body(
        server
            .post("/oauth/token")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(serde_urlencoded::to_string(form).unwrap())
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(tokens["token_type"], "Bearer", "{tokens}");
}

/// Protocol version 2025-03-26 lets a client send messages in one array.
#[tokio::test(flavor = "multi_thread")]
async fn a_batch_is_answered_message_by_message() {
    let server = Server::start().await;
    let admin = server.admin().await;
    let send = |messages: Value| {
        server
            .post("/mcp")
            .bearer_auth(&admin)
            .json(&messages)
            .send()
    };
    let response = send(json!([
        { "jsonrpc": "2.0", "id": 1, "method": "ping" },
        { "jsonrpc": "2.0", "method": "notifications/initialized" },
        { "jsonrpc": "2.0", "id": "two", "method": "nothing/here" },
    ]))
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let replies = body(response).await;
    assert_eq!(replies.as_array().unwrap().len(), 2);
    assert_eq!(replies[0]["id"], 1);
    assert!(replies[0]["result"].is_object());
    assert_eq!(replies[1]["id"], "two");
    assert_eq!(replies[1]["error"]["code"], -32601);

    let notifications = json!([{ "jsonrpc": "2.0", "method": "notifications/initialized" }]);
    let response = send(notifications).await.unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let response = send(json!([])).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

/// Anyone can name a client id URL before signing in, so the server won't
/// fetch one on its own network.
#[tokio::test(flavor = "multi_thread")]
async fn a_client_id_url_on_the_servers_network_is_refused() {
    let server = Server::start().await;
    for client_id in [
        "https://127.0.0.1/client.json",
        "https://[::1]/client.json",
        "https://169.254.169.254/latest/meta-data",
    ] {
        let page = server
            .get("/oauth/authorize")
            .query(&[
                ("response_type", "code"),
                ("client_id", client_id),
                ("redirect_uri", REDIRECT),
                ("code_challenge", "challenge"),
                ("code_challenge_method", "S256"),
            ])
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(page.contains("public address"), "{client_id}: {page}");
    }
}

async fn tool(server: &Server, token: &str, name: &str, arguments: Value) -> Value {
    let called = rpc(
        server,
        token,
        "tools/call",
        json!({ "name": name, "arguments": arguments }),
    )
    .await;
    called["result"].clone()
}

/// A failed call tells the assistant what went wrong as data, with the
/// API's own code, and what to try next.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_call_carries_a_code_and_a_hint() {
    let server = Server::start().await;
    let admin = server.admin().await;
    let reader = server.reader(&admin, "reader", &[]).await;

    let missing = tool(
        &server,
        &admin,
        "callOperation",
        json!({ "operationId": "getPublication", "arguments": { "publicationId": 999 } }),
    )
    .await;
    assert_eq!(missing["isError"], true);
    let error = &missing["structuredContent"]["error"];
    assert_eq!(error["code"], "not_found");
    assert_eq!(error["status"], 404);
    assert_eq!(error["operationId"], "getPublication");
    assert!(
        error["hint"]
            .as_str()
            .unwrap()
            .contains("searchPublications")
    );
    let text = missing["content"][0]["text"].as_str().unwrap();
    assert!(text.starts_with("Chek answered 404: "), "{text}");

    // The API's rules still apply: a reader can't do what only an admin may.
    let refused = tool(
        &server,
        &reader,
        "callOperation",
        json!({ "operationId": "listUsers" }),
    )
    .await;
    assert_eq!(refused["structuredContent"]["error"]["code"], "forbidden");

    let unknown = tool(
        &server,
        &admin,
        "callOperation",
        json!({ "operationId": "searchPublication" }),
    )
    .await;
    assert_eq!(
        unknown["structuredContent"]["error"]["code"],
        "unknown_operation"
    );
    assert!(
        unknown["structuredContent"]["error"]["hint"]
            .as_str()
            .unwrap()
            .contains("searchPublications")
    );
}

/// Mistaken arguments fail before the API is called, with every problem in
/// one message, and an id can't name another route.
#[tokio::test(flavor = "multi_thread")]
async fn mistaken_arguments_are_refused_before_the_api_is_called() {
    let server = Server::start().await;
    let admin = server.admin().await;

    let misnamed = tool(
        &server,
        &admin,
        "callOperation",
        json!({ "operationId": "searchPublications", "arguments": { "query": "dune" } }),
    )
    .await;
    assert_eq!(
        misnamed["structuredContent"]["error"]["code"],
        "invalid_arguments"
    );
    let text = misnamed["content"][0]["text"].as_str().unwrap();
    assert!(
        text.contains("there's no argument query (did you mean q?)"),
        "{text}"
    );
    assert!(text.contains("q is required"), "{text}");

    let beside_body = tool(
        &server,
        &admin,
        "callOperation",
        json!({ "operationId": "createUser", "arguments": { "name": "eve", "password": "long-enough-password" } }),
    )
    .await;
    let text = beside_body["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("name belongs inside body"), "{text}");
    // Nothing was created by the call that was refused.
    let users = tool(
        &server,
        &admin,
        "callOperation",
        json!({ "operationId": "listUsers" }),
    )
    .await;
    assert!(
        !users["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("eve")
    );

    for id in ["..", ".", ""] {
        let walked = tool(
            &server,
            &admin,
            "callOperation",
            json!({ "operationId": "getLibrary", "arguments": { "libraryId": id } }),
        )
        .await;
        assert_eq!(
            walked["structuredContent"]["error"]["code"], "invalid_arguments",
            "{id:?}: {walked}"
        );
    }

    // Arguments sent as JSON text are read as the object they hold.
    let as_text = tool(
        &server,
        &admin,
        "callOperation",
        json!({ "operationId": "searchPublications", "arguments": "{\"q\":\"dune\"}" }),
    )
    .await;
    assert_eq!(as_text["isError"], false, "{as_text}");

    for arguments in [
        json!({ "publicationId": "1", "format": "docx" }),
        json!({ "publicationId": "../1" }),
        json!({ "publicationID": "1" }),
        json!({ "publicationId": 1, "title": 5 }),
        json!({ "extensionId": { "a": 1 }, "chapterId": ["x"] }),
        json!({}),
    ] {
        let export = tool(&server, &admin, "exportChapter", arguments.clone()).await;
        assert_eq!(
            export["structuredContent"]["error"]["code"], "invalid_arguments",
            "{arguments}: {export}"
        );
    }
}

/// One call orients an assistant, and the ready-made prompts are offered.
#[tokio::test(flavor = "multi_thread")]
async fn the_overview_and_prompts_are_offered() {
    let server = Server::start().await;
    let admin = server.admin().await;

    let overview = tool(&server, &admin, "getOverview", json!({})).await;
    let overview: Value =
        serde_json::from_str(overview["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(overview["user"]["name"], "admin");
    assert_eq!(overview["user"]["role"], "admin");
    assert_eq!(overview["server"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(overview["libraries"], json!([]));
    assert_eq!(overview["continueReading"], json!([]));

    let listed = rpc(&server, &admin, "prompts/list", json!({})).await;
    let names: Vec<&str> = listed["result"]["prompts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        ["reading-now", "find", "export-chapter", "server-checkup"]
    );
    assert!(listed["result"]["prompts"][0].get("text").is_none());

    let prompt = rpc(
        &server,
        &admin,
        "prompts/get",
        json!({ "name": "export-chapter", "arguments": { "title": "Dune 1" } }),
    )
    .await;
    let text = prompt["result"]["messages"][0]["content"]["text"]
        .as_str()
        .unwrap();
    assert!(text.contains("\"Dune 1\" as one pdf file"), "{text}");

    let missing = rpc(&server, &admin, "prompts/get", json!({ "name": "find" })).await;
    assert_eq!(missing["error"]["code"], -32602);
}
