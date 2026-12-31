//! The four tools, and calls through the HTTP API on the caller's behalf.

use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{HeaderValue, Method, Request, StatusCode, header};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chek_formats::ImageKind;
use serde_json::{Map, Value, json};
use tower::ServiceExt as _;

use super::Call;
use super::downloads::File;
use super::failure::{Failure, closest};
use super::operations::{self, Body as OperationBody, Operation};

/// Images up to this size come back inline; larger ones as a link, since
/// clients refuse very large tool results.
const INLINE_IMAGE_BYTES: usize = 3_500_000;
/// The largest answer a call reads, which bounds a publication's file.
const MAX_ANSWER_BYTES: usize = 512 << 20;
const MAX_EXPORT_PAGES: usize = 2_000;
/// Pages fetched at once while exporting, so a source isn't flooded.
const EXPORT_CONCURRENCY: usize = 4;

pub fn list() -> Value {
    json!([
        {
            "name": "getOverview",
            "title": "See what's on this Chek server",
            "description": "Returns, in one call, who is signed in, the server's version, the libraries, what the \
    person is reading, what was added lately and the installed extensions. Start here: the ids it returns are the \
    ones other operations take. A part that fails is reported in its place and the rest still comes back.",
            "inputSchema": { "type": "object", "properties": {} },
            "annotations": { "readOnlyHint": true, "openWorldHint": true }
        },
        {
            "name": "findOperations",
            "title": "Find Chek API operations",
            "description": "Searches the Chek server API for operations matching a few words, such as 'search books', \
    'reading progress' or 'source chapters'. Returns each operation's id, method, path and summary. Leave query empty \
    to list all of them. Each line ends with the arguments the operation can't run without. Then read one with \
    describeOperation and run it with callOperation.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Words to look for in operation names and descriptions." },
                    "tag": { "type": "string", "description": "Only this group: Accounts, Libraries, Catalog, Reading, Progress, Annotations or Extensions." }
                }
            },
            "annotations": { "readOnlyHint": true, "openWorldHint": false }
        },
        {
            "name": "describeOperation",
            "title": "Describe a Chek API operation",
            "description": "Returns an operation's full description and the JSON Schema of its arguments, as callOperation expects them.",
            "inputSchema": {
                "type": "object",
                "properties": { "operationId": { "type": "string", "description": "An id from findOperations, such as searchPublications." } },
                "required": ["operationId"]
            },
            "annotations": { "readOnlyHint": true, "openWorldHint": false }
        },
        {
            "name": "callOperation",
            "title": "Call a Chek API operation",
            "description": "Runs an operation on this Chek server as the signed-in person. arguments holds its path and \
    query parameters by name, plus body for a JSON request body, as describeOperation lists them. JSON answers come \
    back as text, images inline, and files as a download link that works for an hour. Operations other than GET change \
    data on the server. A failure comes back with isError and structuredContent.error, which holds a code, the \
    message, the HTTP status when the API answered, and a hint for what to try next.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "operationId": { "type": "string", "description": "An id from findOperations." },
                    "arguments": { "type": "object", "description": "The operation's arguments.", "additionalProperties": true }
                },
                "required": ["operationId"]
            },
            "annotations": { "readOnlyHint": false, "destructiveHint": true, "openWorldHint": true }
        },
        {
            "name": "exportChapter",
            "title": "Save a chapter as one file",
            "description": "Makes one PDF or CBZ of every page of a chapter and returns a download link that works for \
    an hour. Give publicationId for a book or chapter in a library, or extensionId and chapterId for a chapter from a \
    source (chapter ids come from the listRemoteChapters operation). A chapter that is a file, such as an EPUB, is \
    linked unchanged.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "publicationId": { "type": "string", "description": "A publication in one of the server's libraries." },
                    "extensionId": { "type": "string", "description": "An installed extension's id." },
                    "chapterId": { "type": "string", "description": "The source's own chapter id." },
                    "format": { "type": "string", "enum": ["pdf", "cbz"], "description": "pdf (default) or cbz." },
                    "title": { "type": "string", "description": "The file's name and the PDF's title, such as 'One Piece 1100'." }
                }
            },
            "annotations": { "readOnlyHint": true, "openWorldHint": true }
        }
    ])
}

fn text(value: impl Into<String>) -> Value {
    json!({ "content": [{ "type": "text", "text": value.into() }], "isError": false })
}

/// The operation by that id, or a failure that names the ids close to it.
fn find_operation(id: Option<&Value>) -> Result<&'static Operation, Failure> {
    let Some(id) = id.and_then(Value::as_str).filter(|id| !id.is_empty()) else {
        return Err(Failure::invalid(
            "operationId is required, such as searchPublications.",
        ));
    };
    operations::find(id).ok_or_else(|| {
        let near = closest(id, operations::OPERATIONS.iter().map(|o| o.id.as_str()));
        let hint = if near.is_empty() {
            "Look one up with findOperations.".to_owned()
        } else {
            format!(
                "Did you mean {}? findOperations lists them all.",
                near.join(" or ")
            )
        };
        Failure::new(
            "unknown_operation",
            format!("There's no operation named {id}."),
        )
        .operation(id)
        .hint(hint)
    })
}

/// Runs a tool. `None` when there's no tool by that name.
pub async fn call(call: &Call<'_>, name: &str, arguments: &Value) -> Option<Value> {
    let string = |key: &str| match arguments.get(key) {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    };
    Some(match name {
        "findOperations" => {
            let found = operations::search(
                &string("query").unwrap_or_default(),
                string("tag").as_deref(),
            );
            if found.is_empty() {
                text(
                    "No operation matches. Try other words, or leave query empty to list them all.",
                )
            } else {
                text(
                    found
                        .iter()
                        .map(|o| o.summary_line())
                        .collect::<Vec<_>>()
                        .join("\n"),
                )
            }
        }
        "getOverview" => overview(call).await,
        "describeOperation" => match find_operation(arguments.get("operationId")) {
            Ok(operation) => text(describe(operation)),
            Err(failure) => failure.into_result(),
        },
        "callOperation" => match find_operation(arguments.get("operationId")) {
            Ok(operation) => match check_arguments(operation, arguments.get("arguments")) {
                Ok(args) => call_operation(call, operation, &Value::Object(args)).await,
                Err(failure) => failure.into_result(),
            },
            Err(failure) => failure.into_result(),
        },
        "exportChapter" => match export(call, arguments).await {
            Ok(result) => result,
            Err(failure) => failure.into_result(),
        },
        _ => return None,
    })
}

fn describe(operation: &Operation) -> String {
    let mut out = format!(
        "{}. {} {}",
        operation.summary, operation.method, operation.path
    );
    if !operation.description.is_empty() {
        out.push_str("\n\n");
        out.push_str(&operation.description);
    }
    if matches!(operation.body, Some(OperationBody::File)) {
        out.push_str("\n\nThis operation takes a file's bytes, which callOperation can't send.");
    }
    out.push_str("\n\nArguments (JSON Schema):\n");
    out.push_str(&operation.input_schema().to_string());
    out
}

/// Percent-encodes one path segment.
fn encode_segment(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn plain(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// An answer from the API, read whole.
struct Answer {
    status: StatusCode,
    media_type: String,
    file_name: Option<String>,
    bytes: Bytes,
}

/// Sends requests through the API's router with the caller's credentials.
#[derive(Clone)]
struct Client {
    api: Router,
    authorization: Option<HeaderValue>,
}

impl Client {
    fn new(call: &Call<'_>) -> Self {
        Self {
            api: call.mcp.api.clone(),
            authorization: call.headers.get(header::AUTHORIZATION).cloned(),
        }
    }

    async fn send(
        &self,
        method: Method,
        uri: &str,
        body: Option<&Value>,
    ) -> Result<Answer, String> {
        let mut request = Request::builder().method(method).uri(uri);
        if let Some(authorization) = &self.authorization {
            request = request.header(header::AUTHORIZATION, authorization);
        }
        let request = match body {
            Some(body) => request
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string())),
            None => request.body(Body::empty()),
        }
        .map_err(|e| format!("couldn't build the request: {e}"))?;
        let Ok(response) = self.api.clone().oneshot(request).await;
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = axum::body::to_bytes(response.into_body(), MAX_ANSWER_BYTES)
            .await
            .map_err(|e| format!("couldn't read the answer: {e}"))?;
        let media_type = headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            .unwrap_or_default()
            .trim()
            .to_owned();
        let file_name = headers
            .get(header::CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split("filename=").nth(1))
            // A `filename*=` for other alphabets may follow the plain name.
            .and_then(|name| name.split(';').next())
            .map(|name| name.trim().trim_matches('"').to_owned());
        Ok(Answer {
            status,
            media_type,
            file_name,
            bytes,
        })
    }

    /// GETs JSON, failing with the API's own message on an error.
    async fn get_json(&self, uri: &str) -> Result<Value, Failure> {
        let answer = self.send(Method::GET, uri, None).await?;
        if !answer.status.is_success() {
            return Err(Failure::refused(
                answer.status.as_u16(),
                &answer.bytes,
                None,
            ));
        }
        serde_json::from_slice(&answer.bytes)
            .map_err(|e| Failure::new("failed", format!("{uri} didn't answer JSON: {e}")))
    }
}

/// The path parameter that names a file under a library's folder, so it
/// keeps its slashes.
const FILE_PATH_PARAMETER: &str = "path";

/// Checks arguments before the API is called, so a mistake comes back as
/// one message naming every problem, not as the API's answer to a request
/// the assistant didn't mean to make.
fn check_arguments(
    operation: &Operation,
    raw: Option<&Value>,
) -> Result<Map<String, Value>, Failure> {
    let describe = format!("Read them with describeOperation {}.", operation.id);
    let not_an_object = || {
        Failure::invalid("arguments must be an object of the operation's arguments by name.")
            .operation(&operation.id)
            .hint(describe.clone())
    };
    let args = match raw {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(args)) => args.clone(),
        // Some clients send the arguments object as JSON text.
        Some(Value::String(text)) => match serde_json::from_str(text) {
            Ok(Value::Object(args)) => args,
            _ => return Err(not_an_object()),
        },
        Some(_) => return Err(not_an_object()),
    };

    let mut allowed: Vec<&str> = operation
        .parameters
        .iter()
        .map(|p| p.name.as_str())
        .collect();
    let body_schema = match &operation.body {
        Some(OperationBody::Json { schema, .. }) => {
            allowed.push("body");
            Some(schema)
        }
        _ => None,
    };
    let present = |name: &str| args.get(name).is_some_and(|v| !v.is_null());
    let mut problems: Vec<String> = Vec::new();
    for name in args.keys() {
        if allowed.contains(&name.as_str()) {
            continue;
        }
        if body_schema
            .is_some_and(|schema| schema.pointer(&format!("/properties/{name}")).is_some())
        {
            problems.push(format!("{name} belongs inside body"));
            continue;
        }
        let near = closest(name, allowed.iter().copied());
        problems.push(if near.is_empty() {
            format!("there's no argument {name}")
        } else {
            format!(
                "there's no argument {name} (did you mean {}?)",
                near.join(" or ")
            )
        });
    }

    let mut missing: Vec<&str> = operation
        .parameters
        .iter()
        .filter(|p| p.required && !present(&p.name))
        .map(|p| p.name.as_str())
        .collect();
    if matches!(
        &operation.body,
        Some(OperationBody::Json { required: true, .. })
    ) && !present("body")
    {
        missing.push("body");
    }
    if !missing.is_empty() {
        problems.push(format!(
            "{} {} required",
            missing.join(" and "),
            if missing.len() > 1 { "are" } else { "is" }
        ));
    }

    for parameter in &operation.parameters {
        let Some(given) = args.get(&parameter.name).filter(|v| !v.is_null()) else {
            continue;
        };
        if !parameter.in_path {
            let nested = match given {
                Value::Array(items) => items.iter().any(|i| !is_scalar(i)),
                other => !is_scalar(other),
            };
            if nested {
                problems.push(format!(
                    "{} must be text, a number or true or false",
                    parameter.name
                ));
            }
            continue;
        }
        if !matches!(given, Value::String(_) | Value::Number(_)) {
            problems.push(format!("{} must be text or a number", parameter.name));
            continue;
        }
        let text = plain(given);
        // "." and ".." would name another route once the path is put together.
        let dotted = |segment: &str| segment.is_empty() || segment == "." || segment == "..";
        let bad = if parameter.name == FILE_PATH_PARAMETER {
            text.split('/').any(dotted)
        } else {
            dotted(&text)
        };
        if bad {
            problems.push(format!(
                "{} can't be empty, \".\" or \"..\"",
                parameter.name
            ));
        }
    }
    if let (Some(schema), Some(body)) = (body_schema, args.get("body").filter(|v| !v.is_null()))
        && schema.get("type").and_then(Value::as_str) == Some("object")
        && !body.is_object()
    {
        problems.push("body must be an object".to_owned());
    }

    if problems.is_empty() {
        return Ok(args);
    }
    let takes = if allowed.is_empty() {
        "no arguments".to_owned()
    } else {
        allowed.join(", ")
    };
    Err(
        Failure::invalid(format!("{}: {}.", operation.id, problems.join("; ")))
            .operation(&operation.id)
            .hint(format!("{} takes {takes}. {describe}", operation.id)),
    )
}

fn is_scalar(value: &Value) -> bool {
    matches!(value, Value::String(_) | Value::Number(_) | Value::Bool(_))
}

/// One answer that orients an assistant: who it is, what the server holds
/// and what the person is reading. Each part is read on its own, so one
/// that fails doesn't lose the rest.
async fn overview(call: &Call<'_>) -> Value {
    const LISTED: usize = 5;
    let client = Client::new(call);
    let read = async |uri: String| match client.get_json(&uri).await {
        Ok(value) => value,
        Err(failure) => json!({ "error": failure.message() }),
    };
    let (server, user, libraries, reading, added, extensions) = tokio::join!(
        read("/api/v1/server".to_owned()),
        read("/api/v1/me".to_owned()),
        read("/api/v1/libraries".to_owned()),
        read(format!("/api/v1/me/continue-reading?limit={LISTED}")),
        read(format!("/api/v1/recently-added?limit={LISTED}")),
        read("/api/v1/me/extensions".to_owned()),
    );
    // A part that failed is passed on as it is; a list is cut down to what names each item.
    let items = |value: &Value, shape: &dyn Fn(&Value) -> Value| match value.get("items") {
        Some(Value::Array(items)) => Value::Array(items.iter().map(shape).collect()),
        _ => value.clone(),
    };
    let brief = |publication: &Value| {
        let mut out = json!({
            "publicationId": publication["id"],
            "title": publication["title"],
            "format": publication["format"],
        });
        if let Some(series) = publication.get("series").filter(|s| !s.is_null()) {
            out["seriesId"] = series["id"].clone();
            out["series"] = series["title"].clone();
        }
        out
    };
    let pick = |value: &Value, keys: &[&str]| match value {
        Value::Object(object) if !object.contains_key("error") => Value::Object(
            keys.iter()
                .filter_map(|key| Some(((*key).to_owned(), object.get(*key)?.clone())))
                .collect(),
        ),
        other => other.clone(),
    };
    let result = json!({
        "server": pick(&server, &["version"]),
        "user": pick(&user, &["id", "name", "role"]),
        "libraries": items(&libraries, &|library| {
            let mut out = json!({ "libraryId": library["id"], "name": library["name"], "kind": library["kind"] });
            if let Some(status) = library.pointer("/scan/status") {
                out["scan"] = status.clone();
            }
            out
        }),
        "continueReading": items(&reading, &|item| {
            let mut out = brief(&item["publication"]);
            // 0 to 1, how far through the person is.
            if let Some(read) = item
                .pointer("/progress/locator/locations/totalProgression")
                .filter(|read| read.is_number())
            {
                out["read"] = read.clone();
            }
            out
        }),
        "recentlyAdded": items(&added, &brief),
        "installedExtensions": items(&extensions, &|extension| {
            json!({ "extensionId": extension["id"], "name": extension["name"] })
        }),
        "next": [
            "searchPublications finds books and comics in the libraries by title.",
            "listLibraryPublications and listLibrarySeries list a library.",
            "searchSource searches an installed extension's source, and listRemoteChapters lists a series' chapters.",
            "getProgress and saveProgress read and save a reading position.",
            "exportChapter makes one PDF or CBZ of a chapter.",
        ],
    });
    text(result.to_string())
}

async fn call_operation(call: &Call<'_>, operation: &Operation, args: &Value) -> Value {
    let mut path = operation.path.clone();
    let mut query: Vec<(String, String)> = Vec::new();
    for parameter in &operation.parameters {
        match args.get(&parameter.name) {
            None | Some(Value::Null) => {}
            Some(value) if parameter.in_path => {
                let value = plain(value);
                let encoded = if parameter.name == FILE_PATH_PARAMETER {
                    let segments: Vec<String> = value.split('/').map(encode_segment).collect();
                    segments.join("/")
                } else {
                    encode_segment(&value)
                };
                path = path.replace(&format!("{{{}}}", parameter.name), &encoded);
            }
            Some(Value::Array(items)) => {
                query.extend(
                    items
                        .iter()
                        .map(|item| (parameter.name.clone(), plain(item))),
                );
            }
            Some(value) => query.push((parameter.name.clone(), plain(value))),
        }
    }
    if !query.is_empty() {
        path.push('?');
        path.push_str(&serde_urlencoded::to_string(&query).unwrap_or_default());
    }
    let body = match &operation.body {
        Some(OperationBody::File) => {
            return Failure::new(
                "unsupported",
                format!(
                    "{} takes a file's bytes, which can't be sent through MCP.",
                    operation.id
                ),
            )
            .operation(&operation.id)
            .hint("Send the file to the HTTP API directly, or use the @readchek/mcp package, which reads local files.")
            .into_result();
        }
        Some(OperationBody::Json { .. }) => args.get("body"),
        None => None,
    };
    let method = Method::from_bytes(operation.method.as_bytes()).unwrap_or(Method::GET);
    let answer = match Client::new(call).send(method, &path, body).await {
        Ok(answer) => answer,
        Err(message) => {
            return Failure::new("failed", message)
                .operation(&operation.id)
                .into_result();
        }
    };
    if !answer.status.is_success() {
        return Failure::refused(answer.status.as_u16(), &answer.bytes, Some(&operation.id))
            .into_result();
    }
    if answer.bytes.is_empty() {
        return text(format!("Done (HTTP {}).", answer.status.as_u16()));
    }
    if answer.media_type.contains("json") {
        return text(String::from_utf8_lossy(&answer.bytes));
    }
    let kind = ImageKind::sniff(&answer.bytes);
    if kind != ImageKind::Other && answer.bytes.len() <= INLINE_IMAGE_BYTES {
        let media_type = match kind {
            ImageKind::Jpeg => "image/jpeg",
            ImageKind::Png => "image/png",
            ImageKind::Webp => "image/webp",
            ImageKind::Avif => "image/avif",
            ImageKind::Gif => "image/gif",
            ImageKind::Other => answer.media_type.as_str(),
        };
        return json!({
            "content": [{ "type": "image", "data": STANDARD.encode(&answer.bytes), "mimeType": media_type }],
            "isError": false
        });
    }
    let name = answer.file_name.clone().unwrap_or_else(|| {
        let ids: Vec<String> = operation
            .parameters
            .iter()
            .filter(|p| p.in_path)
            .filter_map(|p| args.get(&p.name).map(plain))
            .collect();
        format!("{}-{}.{}", operation.id, ids.join("-"), kind.extension())
    });
    offer(
        call,
        File {
            name,
            media_type: answer.media_type.clone(),
            bytes: answer.bytes,
        },
        None,
    )
}

/// Keeps a file for download and returns its link as the tool's answer.
fn offer(call: &Call<'_>, file: File, note: Option<String>) -> Value {
    let size = file.bytes.len();
    let (name, media_type) = (file.name.clone(), file.media_type.clone());
    let key = call.mcp.downloads.insert(file);
    let url = format!(
        "{}/mcp/downloads/{key}",
        crate::oauth::base_url(&call.mcp.app, call.headers)
    );
    let mut message = format!("{name} ({size} bytes) is ready for an hour at {url}");
    if let Some(note) = note {
        message.push_str("\n\n");
        message.push_str(&note);
    }
    json!({
        "content": [
            { "type": "text", "text": message },
            { "type": "resource_link", "uri": url, "name": name, "mimeType": media_type, "size": size }
        ],
        "isError": false
    })
}

fn safe_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_control() || r#"/\?%*:|"<>"#.contains(c) {
                ' '
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let cleaned: String = cleaned.chars().take(120).collect();
    if cleaned.is_empty() {
        "chapter".to_owned()
    } else {
        cleaned
    }
}

const EXPORT_ARGUMENTS: &[&str] = &[
    "publicationId",
    "extensionId",
    "chapterId",
    "format",
    "title",
];

async fn export(call: &Call<'_>, arguments: &Value) -> Result<Value, Failure> {
    let get = |key: &str| arguments.get(key).filter(|v| !v.is_null()).map(plain);
    let format = get("format").unwrap_or_else(|| "pdf".to_owned());
    let mut problems: Vec<String> = Vec::new();
    let unknown: Vec<&str> = arguments
        .as_object()
        .into_iter()
        .flat_map(|o| o.keys())
        .map(String::as_str)
        .filter(|key| !EXPORT_ARGUMENTS.contains(key))
        .collect();
    if !unknown.is_empty() {
        problems.push(format!("there's no argument {}", unknown.join(" or ")));
    }
    if format != "pdf" && format != "cbz" {
        problems.push("format must be pdf or cbz".to_owned());
    }
    for key in ["extensionId", "chapterId", "title"] {
        let text = arguments.get(key).filter(|v| !v.is_null());
        if text.is_some_and(|v| v.as_str().is_none_or(str::is_empty)) {
            problems.push(format!("{key} must be text"));
        }
    }
    let source = get("extensionId").is_some() || get("chapterId").is_some();
    match get("publicationId") {
        Some(id) if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) => {
            problems.push("publicationId must be a publication's number".to_owned());
        }
        Some(_) if source => {
            problems.push("give publicationId or extensionId and chapterId, not both".to_owned());
        }
        None if get("extensionId").is_none() || get("chapterId").is_none() => {
            problems.push("give publicationId, or extensionId and chapterId".to_owned());
        }
        _ => {}
    }
    if !problems.is_empty() {
        return Err(Failure::invalid(format!("exportChapter: {}.", problems.join("; "))).hint(
            "Publication ids come from searchPublications. Chapter ids come from listRemoteChapters.",
        ));
    }
    let client = Client::new(call);
    let mut title = get("title");

    let (page_uris, file_uri) = if let Some(id) = get("publicationId") {
        let id = encode_segment(&id);
        if title.is_none() {
            let publication = client
                .get_json(&format!("/api/v1/publications/{id}"))
                .await?;
            let own = publication
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let series = publication.pointer("/series/title").and_then(Value::as_str);
            title = Some(match series {
                Some(series) if !own.starts_with(series) => format!("{series} - {own}"),
                _ => own.to_owned(),
            });
        }
        let pages = client
            .get_json(&format!("/api/v1/publications/{id}/pages"))
            .await?;
        let uris: Vec<String> = pages["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| p.get("index").and_then(Value::as_u64))
            .map(|index| format!("/api/v1/publications/{id}/pages/{index}"))
            .collect();
        (uris, Some(format!("/api/v1/publications/{id}/file")))
    } else if let (Some(extension), Some(chapter)) = (get("extensionId"), get("chapterId")) {
        let query =
            serde_urlencoded::to_string([("chapterId", chapter.as_str())]).unwrap_or_default();
        let content = client
            .get_json(&format!(
                "/api/v1/me/extensions/{}/content?{query}",
                encode_segment(&extension)
            ))
            .await?;
        let mut pages: Vec<(u64, String)> = content["pages"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| {
                Some((
                    p.get("index")?.as_u64()?,
                    p.get("url")?.as_str()?.to_owned(),
                ))
            })
            .collect();
        pages.sort_by_key(|(index, _)| *index);
        title.get_or_insert(chapter);
        let file = content
            .pointer("/file/url")
            .and_then(Value::as_str)
            .map(str::to_owned);
        (pages.into_iter().map(|(_, url)| url).collect(), file)
    } else {
        return Err(Failure::invalid(
            "exportChapter: give publicationId, or extensionId and chapterId.",
        ));
    };
    let title = safe_name(title.as_deref().unwrap_or("chapter"));

    // Books without pages, such as EPUB, are one file already.
    if page_uris.is_empty() {
        let uri = file_uri.ok_or("The chapter has no pages and no file.")?;
        let answer = client.send(Method::GET, &uri, None).await?;
        if !answer.status.is_success() {
            return Err(Failure::refused(
                answer.status.as_u16(),
                &answer.bytes,
                None,
            ));
        }
        let extension = match answer.media_type.as_str() {
            "application/epub+zip" => "epub",
            "application/pdf" => "pdf",
            _ => "bin",
        };
        let name = answer
            .file_name
            .clone()
            .unwrap_or_else(|| format!("{title}.{extension}"));
        return Ok(offer(
            call,
            File {
                name,
                media_type: answer.media_type,
                bytes: answer.bytes,
            },
            Some(format!(
                "This chapter is an {} file, so it's linked as it is.",
                extension.to_uppercase()
            )),
        ));
    }
    if page_uris.len() > MAX_EXPORT_PAGES {
        return Err(Failure::from(format!(
            "The chapter has more than {MAX_EXPORT_PAGES} pages."
        )));
    }

    let mut pages: Vec<Option<Bytes>> = vec![None; page_uris.len()];
    let mut tasks = tokio::task::JoinSet::new();
    let mut next = 0;
    while next < page_uris.len() || !tasks.is_empty() {
        while next < page_uris.len() && tasks.len() < EXPORT_CONCURRENCY {
            let (client, uri, index) = (client.clone(), page_uris[next].clone(), next);
            tasks.spawn(async move { (index, client.send(Method::GET, &uri, None).await) });
            next += 1;
        }
        let Some(done) = tasks.join_next().await else {
            break;
        };
        let (index, answer) = done.map_err(|e| format!("a page download stopped: {e}"))?;
        let answer = answer?;
        if !answer.status.is_success() {
            let refused = Failure::refused(answer.status.as_u16(), &answer.bytes, None);
            return Err(Failure::from(format!(
                "Page {}: {}",
                index + 1,
                refused.message()
            )));
        }
        pages[index] = Some(answer.bytes);
    }
    let pages: Vec<Vec<u8>> = pages.into_iter().flatten().map(|b| b.to_vec()).collect();
    let count = pages.len();

    let pdf_title = title.clone();
    let bytes = tokio::task::spawn_blocking(move || {
        if format == "pdf" {
            chek_formats::pages_to_pdf(&pages, &pdf_title)
        } else {
            chek_formats::pages_to_cbz(&pages)
        }
    })
    .await
    .map_err(|e| format!("making the file stopped: {e}"))?
    .map_err(|e| format!("couldn't make the file: {e}"))?;
    let (extension, media_type) = match arguments.get("format").and_then(Value::as_str) {
        Some("cbz") => ("cbz", "application/vnd.comicbook+zip"),
        _ => ("pdf", "application/pdf"),
    };
    Ok(offer(
        call,
        File {
            name: format!("{title}.{extension}"),
            media_type: media_type.to_owned(),
            bytes: Bytes::from(bytes),
        },
        Some(format!("{count} pages.")),
    ))
}
