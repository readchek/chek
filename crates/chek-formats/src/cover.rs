//! Cover thumbnails, made with libvips.

use std::path::Path;
use std::sync::OnceLock;

use libvips::{VipsApp, VipsImage, ops};

use crate::{Format, FormatError, PageEntry, epub, fb2, mobi, read_page_once};

/// Covers fit inside this box, keeping their aspect ratio.
const COVER_WIDTH: i32 = 400;
const COVER_HEIGHT: i32 = 600;
const COVER_QUALITY: i32 = 82;
/// The most pixels a cover's source image may declare.
const MAX_COVER_PIXELS: f64 = 250_000_000.0;

/// Makes a JPEG thumbnail of a publication's cover. Returns `None` when the
/// publication has no cover to show, such as an EPUB that doesn't mark one.
pub fn cover_thumbnail(
    path: &Path,
    format: Format,
    pages: &[PageEntry],
) -> Result<Option<Vec<u8>>, FormatError> {
    vips()?;
    // Only the operations' required arguments are passed. This crate's
    // `_with_opts` calls set every option of the newest libvips, which fails on
    // older ones, so sizing is computed here and saving takes a suffix string.
    let source = match format {
        Format::Cbz | Format::Cbt | Format::Cbr | Format::Cb7 => {
            let Some(first) = pages.first() else {
                return Ok(None);
            };
            Source::Bytes(read_page_once(path, first)?)
        }
        Format::Epub => match epub::cover_image(path)? {
            Some(bytes) => Source::Bytes(bytes),
            None => return Ok(None),
        },
        Format::Mobi | Format::Azw3 => match mobi::cover_image(path)? {
            Some(bytes) => Source::Bytes(bytes),
            None => return Ok(None),
        },
        Format::Fb2 => match fb2::cover_image(path)? {
            Some(bytes) => Source::Bytes(bytes),
            None => return Ok(None),
        },
        Format::Txt | Format::Markdown => return Ok(None),
        // libvips renders the first page of a PDF through poppler.
        Format::Pdf => match path.to_str() {
            Some(path) => Source::File(path),
            None => return Ok(None),
        },
    };
    // libvips decodes lazily, reading the source while the JPEG is written, so
    // `source` has to outlive the save below.
    let image = match &source {
        Source::Bytes(bytes) => thumbnail_of_bytes(bytes)?,
        Source::File(path) => {
            let header = VipsImage::new_from_file(path).map_err(vips_error)?;
            ops::thumbnail(path, target_size(&header)?).map_err(vips_error)?
        }
    };
    let jpeg = image
        .image_write_to_buffer(&format!(".jpg[Q={COVER_QUALITY},strip,optimize-coding]"))
        .map_err(vips_error)?;
    drop(image);
    drop(source);
    Ok(Some(jpeg))
}

/// Makes a JPEG cover thumbnail from an image, such as a thumbnail another
/// server made.
pub fn cover_from_image(bytes: &[u8]) -> Result<Vec<u8>, FormatError> {
    vips()?;
    let image = thumbnail_of_bytes(bytes)?;
    image
        .image_write_to_buffer(&format!(".jpg[Q={COVER_QUALITY},strip,optimize-coding]"))
        .map_err(vips_error)
}

const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

/// Shrinks an image held in memory to cover size. The result decodes lazily,
/// so `bytes` has to outlive it.
fn thumbnail_of_bytes(bytes: &[u8]) -> Result<VipsImage, FormatError> {
    require_raster(bytes)?;
    let header = VipsImage::new_from_buffer(bytes, "").map_err(vips_error)?;
    let size = target_size(&header)?;
    if bytes.starts_with(PNG_SIGNATURE) {
        // A PNG whose data ends early must fail on its first missing row.
        // By default libvips 8.16 logs a warning for every such row and
        // carries on, so a few bytes declaring millions of rows kept a scan
        // worker busy for minutes writing warnings. PNG has no shrink on
        // load, so thumbnailing the loaded image costs the same.
        let image = VipsImage::new_from_buffer(bytes, "[access=sequential,fail_on=truncated]")
            .map_err(vips_error)?;
        ops::thumbnail_image(&image, size)
    } else {
        ops::thumbnail_buffer(bytes, size)
    }
    .map_err(vips_error)
}

enum Source<'a> {
    Bytes(Vec<u8>),
    File(&'a str),
}

/// The size to pass to libvips' thumbnail, which fits the image in a square of
/// that size. Using the long side of the scaled image fits it in the cover box
/// instead, without ever enlarging it.
fn target_size(image: &VipsImage) -> Result<i32, FormatError> {
    let (width, height) = (
        f64::from(image.get_width().max(1)),
        f64::from(image.get_height().max(1)),
    );
    // A few bytes can declare an image of billions of pixels, which takes
    // minutes to shrink. Real pages, long strips included, are far smaller.
    if width * height > MAX_COVER_PIXELS {
        return Err(FormatError::Image(format!(
            "the cover image is {width}x{height}, too large to make a thumbnail of"
        )));
    }
    let scale = (f64::from(COVER_WIDTH) / width)
        .min(f64::from(COVER_HEIGHT) / height)
        .min(1.0);
    Ok(((width.max(height) * scale).round() as i32).max(1))
}

/// Checks that bytes taken from a publication are one of the image formats
/// pages come in. libvips would also load SVG and, through ImageMagick, many
/// formats that were never meant for files from strangers.
fn require_raster(bytes: &[u8]) -> Result<(), FormatError> {
    let known = bytes.starts_with(&[0xff, 0xd8, 0xff])
        || bytes.starts_with(PNG_SIGNATURE)
        || bytes.starts_with(b"GIF87a")
        || bytes.starts_with(b"GIF89a")
        || (bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"))
        || bytes.starts_with(b"II*\0")
        || bytes.starts_with(b"MM\0*")
        || is_iso_image(bytes)
        // JPEG XL, bare or in its container.
        || bytes.starts_with(&[0xff, 0x0a])
        || bytes.starts_with(b"\0\0\0\x0cJXL \r\n\x87\n");
    if known {
        Ok(())
    } else {
        Err(FormatError::Image(
            "the cover is not a JPEG, PNG, WebP, GIF, AVIF, HEIC, TIFF or JPEG XL image".to_owned(),
        ))
    }
}

/// Whether the bytes open with the file type box of an AVIF or HEIC image.
/// The box's size is checked as well as its name, because the eight bytes
/// `ftypavif` alone can follow four bytes that start a text format such as
/// SVG, which libvips would then load. A real box is a few dozen bytes long,
/// so its size starts with zero bytes no text format has.
fn is_iso_image(bytes: &[u8]) -> bool {
    const BRANDS: [&[u8; 4]; 6] = [b"avif", b"avis", b"mif1", b"msf1", b"heic", b"heix"];
    let (Some(size), Some(name), Some(brand)) = (
        bytes.first_chunk::<4>().map(|b| u32::from_be_bytes(*b)),
        bytes.get(4..8),
        bytes.get(8..12),
    ) else {
        return false;
    };
    // A header, a brand, a version and then compatible brands of four bytes.
    (16..=4096).contains(&size)
        && size % 4 == 0
        && size as usize <= bytes.len()
        && name == b"ftyp"
        && BRANDS.iter().any(|b| brand == *b)
}

/// Starts libvips once per process. Each call runs on a single libvips
/// thread, because scans already run one file per worker and the worker count
/// is what keeps scans below the core count.
pub(crate) fn vips() -> Result<&'static VipsApp, FormatError> {
    static VIPS: OnceLock<Result<VipsApp, String>> = OnceLock::new();
    VIPS.get_or_init(|| {
        let app = VipsApp::new("chek", false).map_err(|e| e.to_string())?;
        app.concurrency_set(1);
        // Thumbnails are made once per file; caching operations only holds memory.
        app.cache_set_max(0);
        Ok(app)
    })
    .as_ref()
    .map_err(|e| FormatError::Image(format!("libvips failed to start: {e}")))
}

pub(crate) fn vips_error(e: libvips::error::Error) -> FormatError {
    let detail = vips()
        .ok()
        .and_then(|app| {
            let detail = app.error_buffer().ok().map(|b| b.trim().to_owned());
            app.error_clear();
            detail
        })
        .filter(|d| !d.is_empty());
    FormatError::Image(detail.map_or_else(|| e.to_string(), |d| format!("{e}: {d}")))
}
