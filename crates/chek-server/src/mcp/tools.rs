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
            "name": "findOperations",
            "title": "Find Chek API operations",
            "description": "Searches the Chek server API for operations matching a few words, such as 'search books', \
    'reading progress' or 'source chapters'. Returns each operation's id, method, path and summary. Leave query empty \
    to list all of them. Then read one with describeOperation and run it with callOperation.",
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
    data on the server.",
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

fn failure(value: impl Into<String>) -> Value {
    json!({ "content": [{ "type": "text", "text": value.into() }], "isError": true })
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
        "describeOperation" => match string("operationId").as_deref().and_then(operations::find) {
            Some(operation) => text(describe(operation)),
            None => failure("There's no operation by that id. Use findOperations to look one up."),
        },
        "callOperation" => match string("operationId").as_deref().and_then(operations::find) {
            Some(operation) => {
                let empty = Value::Object(Map::new());
                let args = arguments.get("arguments").unwrap_or(&empty);
                call_operation(call, operation, args).await
            }
            None => failure("There's no operation by that id. Use findOperations to look one up."),
        },
        "exportChapter" => match export(call, arguments).await {
            Ok(result) => result,
            Err(message) => failure(message),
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
            .map(|name| name.trim_matches('"').to_owned());
        Ok(Answer {
            status,
            media_type,
            file_name,
            bytes,
        })
    }

    /// GETs JSON, failing with the API's own message on an error.
    async fn get_json(&self, uri: &str) -> Result<Value, String> {
        let answer = self.send(Method::GET, uri, None).await?;
        if !answer.status.is_success() {
            return Err(error_text(&answer));
        }
        serde_json::from_slice(&answer.bytes).map_err(|e| format!("{uri} didn't answer JSON: {e}"))
    }
}

fn error_text(answer: &Answer) -> String {
    format!(
        "Chek answered {}: {}",
        answer.status.as_u16(),
        String::from_utf8_lossy(&answer.bytes)
    )
}

async fn call_operation(call: &Call<'_>, operation: &Operation, args: &Value) -> Value {
    let mut path = operation.path.clone();
    let mut query: Vec<(String, String)> = Vec::new();
    for parameter in &operation.parameters {
        match args.get(&parameter.name) {
            None | Some(Value::Null) if parameter.required => {
                return failure(format!("{} needs {}.", operation.id, parameter.name));
            }
            None | Some(Value::Null) => {}
            Some(value) if parameter.in_path => {
                // A library file's path keeps its slashes.
                let encoded: Vec<String> = plain(value).split('/').map(encode_segment).collect();
                path = path.replace(&format!("{{{}}}", parameter.name), &encoded.join("/"));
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
            return failure(format!(
                "{} takes a file's bytes, which can't be sent through MCP. Use the HTTP API directly.",
                operation.id
            ));
        }
        Some(OperationBody::Json { .. }) => args.get("body"),
        None => None,
    };
    let method = Method::from_bytes(operation.method.as_bytes()).unwrap_or(Method::GET);
    let answer = match Client::new(call).send(method, &path, body).await {
        Ok(answer) => answer,
        Err(message) => return failure(message),
    };
    if !answer.status.is_success() {
        return failure(error_text(&answer));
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

async fn export(call: &Call<'_>, arguments: &Value) -> Result<Value, String> {
    let get = |key: &str| arguments.get(key).filter(|v| !v.is_null()).map(plain);
    let format = get("format").unwrap_or_else(|| "pdf".to_owned());
    if format != "pdf" && format != "cbz" {
        return Err("format must be pdf or cbz".to_owned());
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
        return Err("Give publicationId, or extensionId and chapterId.".to_owned());
    };
    let title = safe_name(title.as_deref().unwrap_or("chapter"));

    // Books without pages, such as EPUB, are one file already.
    if page_uris.is_empty() {
        let uri = file_uri.ok_or("The chapter has no pages and no file.")?;
        let answer = client.send(Method::GET, &uri, None).await?;
        if !answer.status.is_success() {
            return Err(error_text(&answer));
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
        return Err(format!(
            "The chapter has more than {MAX_EXPORT_PAGES} pages."
        ));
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
            return Err(format!("Page {}: {}", index + 1, error_text(&answer)));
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
