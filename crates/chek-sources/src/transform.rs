//! Raster work runs outside the server, so a slow decoder can be stopped.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::json;

use crate::worker::Worker;

pub(crate) const MAX_BYTES: usize = 8 << 20;
const TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) fn rearrange(
    path: &Path,
    body: &[u8],
    columns: u32,
    rows: u32,
    order: &[u32],
) -> Result<Vec<u8>, String> {
    validate(body, columns, rows, order)?;
    let mut command = Command::new(path);
    command.arg("--extension-image-worker");
    let worker = Worker::start(command, TIMEOUT)?;
    worker.send(
        &json!({"body": STANDARD.encode(body), "columns": columns, "rows": rows, "order": order}),
        worker.deadline,
    )?;
    let result = worker.receive(worker.deadline)?;
    if let Some(error) = result.get("error").and_then(|v| v.as_str()) {
        return Err(error.to_owned());
    }
    let encoded = result
        .get("body")
        .and_then(|v| v.as_str())
        .ok_or("image worker returned no image")?;
    let bytes = STANDARD.decode(encoded).map_err(|e| e.to_string())?;
    if bytes.len() > MAX_BYTES {
        return Err("transformed image exceeds 8 MiB".to_owned());
    }
    Ok(bytes)
}

pub(crate) fn validate(body: &[u8], columns: u32, rows: u32, order: &[u32]) -> Result<(), String> {
    if body.len() > MAX_BYTES {
        return Err("image exceeds 8 MiB".to_owned());
    }
    let tiles = columns
        .checked_mul(rows)
        .filter(|n| *n > 0 && *n <= 256)
        .ok_or("grid must have 1 to 256 tiles")?;
    let mut sorted = order.to_vec();
    sorted.sort_unstable();
    if sorted != (0..tiles).collect::<Vec<_>>() {
        return Err("tile order must be a permutation of the grid".to_owned());
    }
    if crate::sniff(body).is_none() {
        return Err("image must be JPEG, PNG or WebP".to_owned());
    }
    Ok(())
}
