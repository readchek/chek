//! PDF metadata and first pages, read through poppler.
//!
//! libvips can open PDFs through poppler too, but the way it does makes
//! poppler keep a copy of the whole file in memory, twice for a cover. Opened
//! by its path, only the parts that are needed are read.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use cairo::{Context, Format, ImageSurface};
use poppler::Document;

use crate::FormatError;
use crate::metadata::{MAX_FIELD_CHARS, Metadata, Role, clean, clean_summary, push_contributor};

fn open(path: &Path) -> Result<Document, gio::glib::Error> {
    Document::from_gfile(&gio::File::for_path(path), None, None::<&gio::Cancellable>)
}

/// Reads the title, authors and subject a PDF declares. Titles that are only
/// the name of the file the PDF was made from, as office software writes
/// them, are ignored.
pub(crate) fn metadata(path: &Path) -> Result<Metadata, FormatError> {
    // Opening reads only the tables that lead to pages; none is rendered.
    let document = match open(path) {
        Ok(document) => document,
        Err(_) if has_structure(path)? => return Ok(Metadata::default()),
        Err(_) => {
            return Err(FormatError::Invalid(
                "the PDF can't be opened; the file may be damaged or cut short",
            ));
        }
    };
    let mut metadata = Metadata {
        title: document
            .title()
            .and_then(|t| clean(&t, MAX_FIELD_CHARS))
            .filter(|t| !is_file_name(t)),
        summary: document.subject().and_then(|s| clean_summary(&s)),
        ..Metadata::default()
    };
    // Several authors are usually separated by semicolons.
    for name in document.author().iter().flat_map(|a| a.split(';')) {
        push_contributor(&mut metadata.contributors, name, Role::Author);
    }
    Ok(metadata)
}

/// A rendered page: eight bits each of red, green and blue, with no gaps
/// between rows.
pub(crate) struct Rendered {
    pub width: i32,
    pub height: i32,
    pub rgb: Vec<u8>,
}

/// Draws the first page on white. `long_side` is given the page's size in
/// points and answers how many pixels its longer side should have.
pub(crate) fn first_page(
    path: &Path,
    long_side: impl FnOnce(f64, f64) -> Result<i32, FormatError>,
) -> Result<Rendered, FormatError> {
    let failed = |e: &dyn std::fmt::Display| {
        FormatError::Image(format!("the PDF's first page can't be drawn: {e}"))
    };
    let document = open(path).map_err(|e| failed(&e))?;
    let page = document.page(0).ok_or_else(|| failed(&"it has no pages"))?;
    let (page_width, page_height) = page.size();
    let (page_width, page_height) = (page_width.max(1.0), page_height.max(1.0));
    let scale = f64::from(long_side(page_width, page_height)?) / page_width.max(page_height);
    let width = ((page_width * scale).round() as i32).max(1);
    let height = ((page_height * scale).round() as i32).max(1);

    let mut surface = ImageSurface::create(Format::Rgb24, width, height).map_err(|e| failed(&e))?;
    {
        let context = Context::new(&surface).map_err(|e| failed(&e))?;
        // Most pages don't paint their own background.
        context.set_source_rgb(1.0, 1.0, 1.0);
        context.paint().map_err(|e| failed(&e))?;
        context.scale(scale, scale);
        page.render(&context);
        context.status().map_err(|e| failed(&e))?;
    }
    let stride = surface.stride() as usize;
    let data = surface.data().map_err(|e| failed(&e))?;
    let mut rgb = Vec::with_capacity(width as usize * height as usize * 3);
    for row in data.chunks_exact(stride) {
        // Each pixel is a 32-bit number in the machine's byte order.
        for pixel in row.as_chunks::<4>().0.iter().take(width as usize) {
            let [_, r, g, b] = u32::from_ne_bytes(*pixel).to_be_bytes();
            rgb.extend([r, g, b]);
        }
    }
    Ok(Rendered { width, height, rgb })
}

/// Whether a PDF that poppler won't open still has what a reader needs to try:
/// a lock, for which the reader can ask the password, or the trailer that
/// leads to its pages. One that was cut short, or is noise after its first
/// bytes, has neither.
fn has_structure(path: &Path) -> Result<bool, FormatError> {
    const MARKS: [&[u8]; 3] = [b"/Encrypt", b"startxref", b"trailer"];
    /// One byte less than the longest mark, so one split across two reads is
    /// still found.
    const OVERLAP: usize = 8;
    let mut file = File::open(path)?;
    let mut buf = vec![0; 64 * 1024];
    let mut kept = 0;
    loop {
        let read = match file.read(&mut buf[kept..]) {
            Ok(0) => return Ok(false),
            Ok(read) => read,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        let end = kept + read;
        if MARKS
            .iter()
            .any(|mark| buf[..end].windows(mark.len()).any(|w| w == *mark))
        {
            return Ok(true);
        }
        kept = end.min(OVERLAP);
        buf.copy_within(end - kept..end, 0);
    }
}

/// Whether a title is a document's file name, such as
/// `Microsoft Word - draft3.docx` or `report.tex`, rather than a real title.
fn is_file_name(title: &str) -> bool {
    const EXTENSIONS: [&str; 11] = [
        "doc", "docx", "odt", "rtf", "txt", "tex", "dvi", "pdf", "indd", "pages", "qxd",
    ];
    let lower = title.to_lowercase();
    lower.starts_with("microsoft word - ")
        || lower
            .rsplit_once('.')
            .is_some_and(|(_, ext)| EXTENSIONS.contains(&ext))
}
