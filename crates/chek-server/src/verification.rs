//! User-owned source browser handoff. No raw CDP endpoint reaches clients.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use base64::Engine;
use chek_sources::Source;
use serde::Deserialize;

use crate::api::{ApiError, AppState};
use crate::auth::CurrentUser;
use crate::browse::usable_source;

pub async fn page() -> impl IntoResponse {
    (
        [
            (header::CACHE_CONTROL, "no-store"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; img-src blob:; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
            ),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
        Html(include_str!("verification.html")),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Start {
    url: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Click {
    x: u32,
    y: u32,
}

pub async fn start(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<String>,
    Json(body): Json<Start>,
) -> Result<StatusCode, ApiError> {
    handoff(&state, &current, &id, move |s| s.start_handoff(&body.url)).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn frame(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let data = handoff(&state, &current, &id, Source::handoff_frame).await?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(ApiError::internal)?;
    Ok((
        [
            (header::CONTENT_TYPE, "image/jpeg"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        bytes,
    )
        .into_response())
}

pub async fn click(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<String>,
    Json(body): Json<Click>,
) -> Result<StatusCode, ApiError> {
    handoff(&state, &current, &id, move |s| {
        s.handoff_click(body.x, body.y)
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn close(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    handoff(&state, &current, &id, Source::close_handoff).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn resume(
    State(state): State<AppState>,
    current: CurrentUser,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    handoff(&state, &current, &id, Source::resume_handoff).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Runs one step of the handoff in the user's own source.
async fn handoff<T, F>(
    state: &AppState,
    current: &CurrentUser,
    id: &str,
    step: F,
) -> Result<T, ApiError>
where
    F: FnOnce(&Source) -> Result<T, String> + Send + 'static,
    T: Send + 'static,
{
    // Visitors of a shared account would share one browser.
    current.refuse_demo()?;
    let (_, source) = usable_source(state, current, id).await?;
    tokio::task::spawn_blocking(move || step(&source))
        .await
        .map_err(ApiError::internal)?
        .map_err(|message| ApiError {
            status: StatusCode::CONFLICT,
            code: "verification_unavailable",
            message,
        })
}
