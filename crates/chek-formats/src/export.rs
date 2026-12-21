//! Whole chapters as one file: a PDF of their pages, or a CBZ.

use std::fmt::Write as _;
use std::io::{Cursor, Write as _};

use libvips::VipsImage;

use crate::FormatError;
use crate::cover::{vips, vips_error};

const JPEG_QUALITY: i32 = 92;

/// The image file types a page can have, read from its first bytes, since
/// sources often send the wrong media type.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ImageKind {
    Jpeg,
    Png,
    Webp,
    Avif,
    Gif,
    Other,
}

impl ImageKind {
    pub fn sniff(bytes: &[u8]) -> Self {
        match bytes {
            [0xff, 0xd8, ..] => Self::Jpeg,
            [0x89, b'P', b'N', b'G', ..] => Self::Png,
            [
                b'R',
                b'I',
                b'F',
                b'F',
                _,
                _,
                _,
                _,
                b'W',
                b'E',
                b'B',
                b'P',
                ..,
            ] => Self::Webp,
            [
                _,
                _,
                _,
                _,
                b'f',
                b't',
                b'y',
                b'p',
                b'a',
                b'v',
                b'i',
                b'f' | b's',
                ..,
            ] => Self::Avif,
            [b'G', b'I', b'F', ..] => Self::Gif,
            _ => Self::Other,
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Jpeg => "jpg",
            Self::Png => "png",
            Self::Webp => "webp",
            Self::Avif => "avif",
            Self::Gif => "gif",
            Self::Other => "bin",
        }
    }
}

/// Packs pages into a CBZ in reading order, keeping each image as it is.
pub fn pages_to_cbz(pages: &[Vec<u8>]) -> Result<Vec<u8>, FormatError> {
    let width = pages.len().to_string().len();
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    // Images are already compressed, so storing them is as small and faster.
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (index, page) in pages.iter().enumerate() {
        let name = format!(
            "{:0width$}.{}",
            index + 1,
            ImageKind::sniff(page).extension()
        );
        zip.start_file(name, options)?;
        zip.write_all(page)?;
    }
    Ok(zip.finish()?.into_inner())
}

/// Makes a PDF with one page per image, each at the image's own size so
/// nothing is cropped or scaled. JPEG pages are embedded unchanged; other
/// formats are converted to JPEG first.
pub fn pages_to_pdf(pages: &[Vec<u8>], title: &str) -> Result<Vec<u8>, FormatError> {
    let mut images = Vec::with_capacity(pages.len());
    for page in pages {
        images.push(jpeg_page(page)?);
    }
    Ok(write_pdf(&images, title))
}

struct JpegPage {
    bytes: Vec<u8>,
    width: i32,
    height: i32,
    /// 1 for grayscale, 3 for RGB, 4 for CMYK.
    bands: i32,
}

fn jpeg_page(bytes: &[u8]) -> Result<JpegPage, FormatError> {
    vips()?;
    let image = VipsImage::new_from_buffer(bytes, "").map_err(vips_error)?;
    let (width, height) = (image.get_width(), image.get_height());
    if ImageKind::sniff(bytes) == ImageKind::Jpeg {
        let bands = image.get_bands();
        if matches!(bands, 1 | 3 | 4) {
            return Ok(JpegPage {
                bytes: bytes.to_vec(),
                width,
                height,
                bands,
            });
        }
    }
    // Flattening drops transparency, which JPEG can't hold, onto white.
    let flat = if image.image_hasalpha() {
        libvips::ops::flatten(&image).map_err(vips_error)?
    } else {
        image
    };
    let jpeg = flat
        .image_write_to_buffer(&format!(".jpg[Q={JPEG_QUALITY},strip]"))
        .map_err(vips_error)?;
    let encoded = VipsImage::new_from_buffer(&jpeg, "").map_err(vips_error)?;
    let bands = encoded.get_bands();
    Ok(JpegPage {
        bytes: jpeg,
        width,
        height,
        bands,
    })
}

/// Writes a PDF 1.4 by hand: a catalog, a page tree and, for each image, a
/// page drawing one DCTDecode image XObject that fills it.
fn write_pdf(images: &[JpegPage], title: &str) -> Vec<u8> {
    let mut out: Vec<u8> = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".to_vec();
    let mut offsets: Vec<usize> = Vec::new();
    // Objects: 1 catalog, 2 page tree, 3 info, then per page: page, contents, image.
    let page_id = |index: usize| 4 + index * 3;
    let mut object = |out: &mut Vec<u8>, body: &[u8]| {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", offsets.len()).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    };

    object(&mut out, b"<< /Type /Catalog /Pages 2 0 R >>");
    let mut kids = String::new();
    for index in 0..images.len() {
        let _ = write!(kids, "{} 0 R ", page_id(index));
    }
    object(
        &mut out,
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.trim_end(),
            images.len()
        )
        .as_bytes(),
    );
    object(
        &mut out,
        format!("<< /Title {} /Producer (Chek) >>", pdf_text_string(title)).as_bytes(),
    );
    for (index, image) in images.iter().enumerate() {
        let page = page_id(index);
        let (w, h) = (image.width, image.height);
        object(
            &mut out,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] /Resources << /XObject << /Im0 {} 0 R >> >> /Contents {} 0 R >>",
                page + 2,
                page + 1
            )
            .as_bytes(),
        );
        let draw = format!("q {w} 0 0 {h} 0 0 cm /Im0 Do Q");
        object(
            &mut out,
            format!("<< /Length {} >>\nstream\n{draw}\nendstream", draw.len()).as_bytes(),
        );
        let (color_space, decode) = match image.bands {
            1 => ("/DeviceGray", ""),
            // Adobe writes CMYK JPEGs inverted, and most CMYK JPEGs come from Adobe.
            4 => ("/DeviceCMYK", " /Decode [1 0 1 0 1 0 1 0]"),
            _ => ("/DeviceRGB", ""),
        };
        let mut body = format!(
            "<< /Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace {color_space} /BitsPerComponent 8 /Filter /DCTDecode{decode} /Length {} >>\nstream\n",
            image.bytes.len()
        )
        .into_bytes();
        body.extend_from_slice(&image.bytes);
        body.extend_from_slice(b"\nendstream");
        object(&mut out, &body);
    }

    let xref = out.len();
    let mut table = format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1);
    for offset in &offsets {
        let _ = writeln!(table, "{offset:010} 00000 n ");
    }
    let _ = write!(
        table,
        "trailer\n<< /Size {} /Root 1 0 R /Info 3 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        offsets.len() + 1
    );
    out.extend_from_slice(table.as_bytes());
    out
}

/// A PDF text string in UTF-16BE with a byte order mark, so any title shows
/// correctly, written in hex to need no escaping.
fn pdf_text_string(text: &str) -> String {
    let mut hex = String::from("<FEFF");
    for unit in text.encode_utf16() {
        let _ = write!(hex, "{unit:04X}");
    }
    hex.push('>');
    hex
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A PNG page and a JPEG page come out as a two-page PDF that a PDF
    /// reader (here libvips through poppler) opens at the images' sizes.
    #[test]
    fn pages_become_a_pdf() {
        vips().unwrap();
        let png = libvips::ops::black(30, 40)
            .unwrap()
            .image_write_to_buffer(".png")
            .unwrap();
        let jpeg = libvips::ops::black(50, 20)
            .unwrap()
            .image_write_to_buffer(".jpg")
            .unwrap();
        let pdf = pages_to_pdf(&[png, jpeg], "Chapter 1: \u{2014} Test").unwrap();
        assert!(pdf.starts_with(b"%PDF-1.4"));
        let second = VipsImage::new_from_buffer(&pdf, "page=1").unwrap();
        assert_eq!((second.get_width(), second.get_height()), (50, 20));
        let first = VipsImage::new_from_buffer(&pdf, "page=0").unwrap();
        assert_eq!((first.get_width(), first.get_height()), (30, 40));
    }
}
