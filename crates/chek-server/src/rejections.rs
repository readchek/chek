//! Gives the refusals axum answers by itself the API's `code` and `message`.
//! It rejects a malformed id or query in plain text and a wrong method with
//! nothing at all, and clients shouldn't have to read two kinds of errors.

use axum::body::to_bytes;
use axum::extract::Request;
use axum::http::{StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::api::ApiError;

/// Axum's own messages are a line of text.
const MAX_MESSAGE_BYTES: usize = 4096;

pub async fn as_api_errors(request: Request, next: Next) -> Response {
    let path = request.uri().path();
    if !path.starts_with("/api/") && !path.starts_with("/opds/") {
        return next.run(request).await;
    }
    let path = path.to_owned();
    let method = request.method().clone();
    let response = next.run(request).await;
    let (code, message) = match response.status() {
        StatusCode::METHOD_NOT_ALLOWED => (
            "method_not_allowed",
            format!("{method} doesn't work on {path}"),
        ),
        StatusCode::NOT_FOUND if response.headers().get(header::CONTENT_TYPE).is_none() => {
            ("not_found", format!("there's nothing at {path}"))
        }
        StatusCode::BAD_REQUEST if is_plain_text(&response) => {
            let (parts, body) = response.into_parts();
            let text = to_bytes(body, MAX_MESSAGE_BYTES).await.unwrap_or_default();
            return ApiError {
                status: parts.status,
                code: "bad_request",
                message: plainly(&String::from_utf8_lossy(&text)),
            }
            .into_response();
        }
        _ => return response,
    };
    let mut answer = ApiError {
        status: response.status(),
        code,
        message,
    }
    .into_response();
    if let Some(allow) = response.headers().get(header::ALLOW) {
        answer.headers_mut().insert(header::ALLOW, allow.clone());
    }
    answer
}

fn is_plain_text(response: &Response) -> bool {
    response
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|t| t.as_bytes().starts_with(b"text/plain"))
}

/// Axum's message without the words about its own workings, such as
/// `limit: invalid digit found in string`.
fn plainly(message: &str) -> String {
    for (prefix, kind) in [
        ("Failed to deserialize query string: ", "the query"),
        ("Invalid URL: ", "the address"),
    ] {
        if let Some(rest) = message.strip_prefix(prefix) {
            // "Cannot parse `abc` to a `i64`"
            if let Some((value, _)) = rest
                .strip_prefix("Cannot parse ")
                .and_then(|rest| rest.split_once(" to a "))
            {
                return format!("{kind} isn't valid: {value} should be a number");
            }
            return format!("{kind} isn't valid: {rest}");
        }
    }
    message.to_owned()
}
