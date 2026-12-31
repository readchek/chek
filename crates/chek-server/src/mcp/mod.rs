//! The API as an MCP server over Streamable HTTP at `/mcp`, so Claude, Codex
//! and other assistants can use a Chek server by its address alone.
//!
//! The server is stateless and speaks both eras of the protocol: modern
//! clients (2026-07-28) send their version in each request's `_meta`, and
//! legacy clients (2025-11-25 and earlier) open with `initialize`. No
//! session id is issued, so any server behind a load balancer can answer.
//!
//! Rather than one tool per operation, it offers four tools: find an
//! operation, read its arguments, call it, and save a chapter as one file.
//! Calls go through the same router as the HTTP API, with the caller's own
//! token, so every rule the API enforces applies unchanged.

mod downloads;
mod failure;
mod operations;
mod prompts;
mod tools;

use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::{Value, json};

use crate::api::AppState;
use crate::auth::CurrentUser;

/// Protocol versions served statelessly with per-request `_meta`.
const MODERN_VERSIONS: &[&str] = &["2026-07-28"];
/// Versions that open with `initialize`, newest first.
const LEGACY_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26"];
/// The most messages one request may carry.
const MAX_BATCH: usize = 50;

const UNSUPPORTED_VERSION: i64 = -32022;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;

const INSTRUCTIONS: &str = "Chek is a self-hosted server for books and comics. Start with getOverview, which \
returns the libraries, what the person is reading and the installed extensions in one call. For anything else, \
find an API operation with findOperations, read its arguments with describeOperation, and run it with \
callOperation. Useful operations: searchPublications, listContinueReading, listInstalledExtensions, searchSource \
and listRemoteChapters. Use exportChapter to make a PDF or CBZ of a whole chapter; it returns a download link. \
A failed call has a code and a hint in structuredContent.error; follow the hint.";

pub struct Mcp {
    app: AppState,
    /// The HTTP API, which tool calls go through.
    api: Router,
    downloads: downloads::Downloads,
}

/// `/mcp` and its downloads. `api` is the server's own router, without these routes.
pub fn router(app: AppState, api: Router) -> Router {
    let mcp = Arc::new(Mcp {
        app,
        api,
        downloads: downloads::Downloads::default(),
    });
    Router::new()
        // Server-sent notifications aren't offered, so there's no stream to GET.
        .route("/mcp", post(handle).get(not_allowed).delete(not_allowed))
        .route("/mcp/downloads/{key}", get(download))
        .with_state(mcp)
}

async fn not_allowed() -> Response {
    (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "POST")]).into_response()
}

async fn download(State(mcp): State<Arc<Mcp>>, Path(key): Path<String>) -> Response {
    match mcp.downloads.get(&key) {
        Some(file) => (
            [
                (
                    header::CONTENT_TYPE,
                    HeaderValue::from_str(&file.media_type)
                        .unwrap_or(HeaderValue::from_static("application/octet-stream")),
                ),
                (
                    header::CONTENT_DISPOSITION,
                    HeaderValue::from_str(&crate::api::content_disposition(&file.name))
                        .unwrap_or(HeaderValue::from_static("attachment")),
                ),
                (
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("private, no-store"),
                ),
            ],
            file.bytes.clone(),
        )
            .into_response(),
        None => (
            StatusCode::NOT_FOUND,
            "This download has expired. Ask for it again.",
        )
            .into_response(),
    }
}

fn rpc_error(id: &Value, code: i64, message: &str, data: Option<Value>) -> Value {
    let mut error = json!({ "code": code, "message": message });
    if let Some(data) = data {
        error["data"] = data;
    }
    json!({ "jsonrpc": "2.0", "id": id, "error": error })
}

fn json_response(status: StatusCode, body: &Value) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        body.to_string(),
    )
        .into_response()
}

/// The answer to a request without a valid token: it names where to learn
/// how to sign in (RFC 9728), which starts the client's OAuth flow.
fn unauthorized(app: &AppState, headers: &HeaderMap, message: &str) -> Response {
    let metadata = format!(
        "{}/.well-known/oauth-protected-resource/mcp",
        crate::oauth::base_url(app, headers)
    );
    let challenge = format!(
        "Bearer resource_metadata=\"{metadata}\", error=\"invalid_token\", error_description=\"{}\"",
        message.replace('"', "'")
    );
    let mut response = json_response(
        StatusCode::UNAUTHORIZED,
        &json!({ "code": "unauthorized", "message": message }),
    );
    if let Ok(value) = HeaderValue::from_str(&challenge) {
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, value);
    }
    response
}

/// Browsers send `Origin`; a page on another site must not drive the
/// server through someone's browser (DNS rebinding), so only the server's
/// own origin and the web app's are let through.
fn origin_allowed(app: &AppState, headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN).and_then(|o| o.to_str().ok()) else {
        return true;
    };
    origin == crate::oauth::base_url(app, headers) || app.web_origins.iter().any(|o| o == origin)
}

async fn handle(State(mcp): State<Arc<Mcp>>, request: Request) -> Response {
    let (mut parts, body) = request.into_parts();
    if !origin_allowed(&mcp.app, &parts.headers) {
        return json_response(
            StatusCode::FORBIDDEN,
            &json!({ "code": "forbidden", "message": "this origin may not use the MCP endpoint" }),
        );
    }
    let user = match <CurrentUser as axum::extract::FromRequestParts<AppState>>::from_request_parts(
        &mut parts, &mcp.app,
    )
    .await
    {
        Ok(user) => user,
        Err(e) => return unauthorized(&mcp.app, &parts.headers, &e.message),
    };
    let Ok(body) = axum::body::to_bytes(body, 4 << 20).await else {
        return json_response(
            StatusCode::BAD_REQUEST,
            &rpc_error(
                &Value::Null,
                INVALID_REQUEST,
                "the request is too large",
                None,
            ),
        );
    };
    let message: Value = match serde_json::from_slice(&body) {
        Ok(message) => message,
        Err(e) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                &rpc_error(&Value::Null, PARSE_ERROR, &format!("not JSON: {e}"), None),
            );
        }
    };
    // The token was checked above; tool calls pass it on to the API.
    drop(user);
    let call = Call {
        mcp: &mcp,
        headers: &parts.headers,
    };
    let reply = match message {
        // Version 2025-03-26 lets a client send several messages at once.
        Value::Array(messages) => {
            if messages.is_empty() || messages.len() > MAX_BATCH {
                return json_response(
                    StatusCode::BAD_REQUEST,
                    &rpc_error(
                        &Value::Null,
                        INVALID_REQUEST,
                        &format!("a batch holds 1 to {MAX_BATCH} messages"),
                        None,
                    ),
                );
            }
            let mut replies = Vec::new();
            for message in &messages {
                replies.extend(reply(&call, message).await);
            }
            (!replies.is_empty()).then_some(Value::Array(replies))
        }
        message => reply(&call, &message).await,
    };
    match reply {
        Some(reply) => json_response(StatusCode::OK, &reply),
        None => StatusCode::ACCEPTED.into_response(),
    }
}

/// The answer to one message, or `None` for notifications and the client's
/// own answers, which need no reply.
async fn reply(call: &Call<'_>, message: &Value) -> Option<Value> {
    let id = message.get("id")?;
    let method = message.get("method")?.as_str()?;
    let params = message.get("params").cloned().unwrap_or_else(|| json!({}));
    Some(answer(call, id, method, &params).await)
}

/// What a tool call needs from the request it came in on.
pub(crate) struct Call<'a> {
    mcp: &'a Mcp,
    headers: &'a HeaderMap,
}

fn server_info() -> Value {
    json!({ "name": "chek", "title": "Chek", "version": env!("CARGO_PKG_VERSION") })
}

fn capabilities() -> Value {
    json!({ "tools": { "listChanged": false }, "prompts": { "listChanged": false } })
}

async fn answer(call: &Call<'_>, id: &Value, method: &str, params: &Value) -> Value {
    let modern = params
        .pointer("/_meta/io.modelcontextprotocol~1protocolVersion")
        .and_then(Value::as_str);
    if let Some(version) = modern
        && !MODERN_VERSIONS.contains(&version)
    {
        let supported: Vec<&str> = MODERN_VERSIONS
            .iter()
            .chain(LEGACY_VERSIONS)
            .copied()
            .collect();
        return rpc_error(
            id,
            UNSUPPORTED_VERSION,
            "Unsupported protocol version",
            Some(json!({ "supported": supported, "requested": version })),
        );
    }

    let result = match method {
        "initialize" => {
            let requested = params.get("protocolVersion").and_then(Value::as_str);
            let version = requested
                .filter(|v| LEGACY_VERSIONS.contains(v))
                .unwrap_or(LEGACY_VERSIONS[0]);
            json!({
                "protocolVersion": version,
                "capabilities": capabilities(),
                "serverInfo": server_info(),
                "instructions": INSTRUCTIONS,
            })
        }
        "server/discover" => {
            let supported: Vec<&str> = MODERN_VERSIONS
                .iter()
                .chain(LEGACY_VERSIONS)
                .copied()
                .collect();
            json!({
                "supportedVersions": supported,
                "capabilities": capabilities(),
                "instructions": INSTRUCTIONS,
                "ttlMs": 3_600_000,
                "cacheScope": "public",
            })
        }
        "ping" => json!({}),
        "tools/list" => {
            let mut result = json!({ "tools": tools::list() });
            if modern.is_some() {
                // The list is the same for everyone, and changes only with the server.
                result["ttlMs"] = json!(3_600_000);
                result["cacheScope"] = json!("public");
            }
            result
        }
        "prompts/list" => {
            let mut result = json!({ "prompts": prompts::list() });
            if modern.is_some() {
                result["ttlMs"] = json!(3_600_000);
                result["cacheScope"] = json!("public");
            }
            result
        }
        "prompts/get" => {
            let name = params
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            match prompts::get(name, params.get("arguments")) {
                Ok(prompt) => prompt,
                Err(message) => return rpc_error(id, INVALID_PARAMS, &message, None),
            }
        }
        "tools/call" => {
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return rpc_error(id, INVALID_PARAMS, "tools/call needs a tool name", None);
            };
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match tools::call(call, name, &arguments).await {
                Some(result) => result,
                None => {
                    return rpc_error(
                        id,
                        INVALID_PARAMS,
                        &format!("there's no tool named {name}"),
                        None,
                    );
                }
            }
        }
        _ => {
            return rpc_error(
                id,
                METHOD_NOT_FOUND,
                &format!("{method} isn't supported"),
                None,
            );
        }
    };
    let mut result = result;
    if modern.is_some() {
        result["resultType"] = json!("complete");
        result["_meta"] = json!({ "io.modelcontextprotocol/serverInfo": server_info() });
    }
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}
