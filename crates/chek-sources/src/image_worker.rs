//! The process that rearranges an image's tiles with libvips.

use std::io::{BufRead, Read, Write};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use libvips::{VipsApp, VipsImage, ops};
use serde::Deserialize;
use serde_json::json;

use crate::transform::{MAX_BYTES, validate};

const MAX_PIXELS: i64 = 8_000_000;

#[derive(Deserialize)]
struct Tiles {
    body: String,
    columns: u32,
    rows: u32,
    order: Vec<u32>,
}

/// Saves in the format the site sent. Lossless PNG of a photographic page is
/// four to eleven times the size of the JPEG or WebP it came from, which
/// readers then wait for; quality 90 stays close to the original at about
/// its size.
fn output_format(input: &[u8]) -> &'static str {
    match crate::sniff(input) {
        Some("image/jpeg") => ".jpg[Q=90,strip]",
        Some("image/webp") => ".webp[Q=90,strip]",
        _ => ".png[strip]",
    }
}

/// Internal worker entry point, called by the server before it reads config
/// or starts serving. It accepts one bounded JSON line and then exits.
pub fn image_worker() -> Result<(), String> {
    let mut input = Vec::new();
    std::io::stdin()
        .lock()
        .take((16 << 20) + 1)
        .read_until(b'\n', &mut input)
        .map_err(|e| e.to_string())?;
    if input.len() > 16 << 20 {
        return Err("image worker input is too large".to_owned());
    }
    let result = serde_json::from_slice::<Tiles>(&input)
        .map_err(|e| e.to_string())
        .and_then(render);
    let result = match result {
        Ok(body) => json!({"body": STANDARD.encode(body)}),
        Err(error) => json!({"error": error}),
    };
    writeln!(std::io::stdout(), "{result}").map_err(|e| e.to_string())
}

fn render(tiles: Tiles) -> Result<Vec<u8>, String> {
    let body = STANDARD.decode(&tiles.body).map_err(|e| e.to_string())?;
    validate(&body, tiles.columns, tiles.rows, &tiles.order)?;
    let app = VipsApp::new("chek-image-worker", false).map_err(|e| e.to_string())?;
    app.concurrency_set(1);
    app.cache_set_max(0);
    let image = VipsImage::new_from_buffer(&body, "").map_err(|e| e.to_string())?;
    if !matches!(
        image.get_format().map_err(|e| e.to_string())?,
        ops::BandFormat::Uchar
    ) {
        return Err("image must use 8-bit channels".to_owned());
    }
    let (width, height) = (image.get_width(), image.get_height());
    if width <= 0
        || height <= 0
        || i64::from(width) * i64::from(height) > MAX_PIXELS
        || image.get_bands() > 4
    {
        return Err("image exceeds 8 million pixels or four bands".to_owned());
    }
    let (columns, rows) = (tiles.columns as i32, tiles.rows as i32);
    let (tile_width, tile_height) = (width / columns, height / rows);
    if tile_width == 0 || tile_height == 0 {
        return Err("grid is larger than the image".to_owned());
    }
    // VipsImage's derived Clone duplicates a raw handle without retaining it.
    let mut output = ops::copy(&image).map_err(|e| e.to_string())?;
    for (destination, source) in tiles.order.iter().enumerate() {
        let source = *source as i32;
        let destination = destination as i32;
        let tile = ops::extract_area(
            &image,
            (source % columns) * tile_width,
            (source / columns) * tile_height,
            tile_width,
            tile_height,
        )
        .map_err(|e| e.to_string())?;
        output = ops::insert(
            &output,
            &tile,
            (destination % columns) * tile_width,
            (destination / columns) * tile_height,
        )
        .map_err(|e| e.to_string())?;
    }
    let bytes = output
        .image_write_to_buffer(output_format(&body))
        .map_err(|e| e.to_string())?;
    if bytes.len() > MAX_BYTES {
        return Err("transformed image exceeds 8 MiB".to_owned());
    }
    Ok(bytes)
}
