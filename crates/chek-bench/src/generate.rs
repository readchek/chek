//! Writes the synthetic library: comics, books and text files in series
//! folders, each with its own cover and metadata so a scan does real work.
//! The same `items` and seed always write the same bytes.

use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::Path;

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

const COVER_WIDTH: usize = 800;
const COVER_HEIGHT: usize = 1200;

const ADJECTIVES: [&str; 24] = [
    "Silent",
    "Crimson",
    "Hollow",
    "Golden",
    "Broken",
    "Hidden",
    "Electric",
    "Paper",
    "Wandering",
    "Last",
    "Iron",
    "Glass",
    "Winter",
    "Burning",
    "Quiet",
    "Lunar",
    "Savage",
    "Gentle",
    "Midnight",
    "Scarlet",
    "Distant",
    "Feral",
    "Marble",
    "Velvet",
];
const NOUNS: [&str; 24] = [
    "Garden",
    "Empire",
    "Harbor",
    "Circus",
    "Orchard",
    "Station",
    "Kingdom",
    "Archive",
    "Voyage",
    "Lantern",
    "Mirror",
    "Compass",
    "Dragon",
    "Detective",
    "Alchemist",
    "Cathedral",
    "Signal",
    "Tide",
    "Frontier",
    "Labyrinth",
    "Sparrow",
    "Machine",
    "Witness",
    "Comet",
];
const NAMES: [&str; 16] = [
    "Ada", "Noor", "Ines", "Kenji", "Tomas", "Leila", "Mateo", "Yuki", "Priya", "Omar", "Freya",
    "Dmitri", "Amara", "Jonas", "Mei", "Rafael",
];
const SURNAMES: [&str; 16] = [
    "Okafor",
    "Lindqvist",
    "Tanaka",
    "Moreau",
    "Haddad",
    "Castillo",
    "Novak",
    "Iyer",
    "Brennan",
    "Sato",
    "Keller",
    "Mbeki",
    "Rossi",
    "Larsen",
    "Quint",
    "Abara",
];
const PUBLISHERS: [&str; 6] = [
    "Paper Lantern Press",
    "Northlight",
    "Tidewater Books",
    "Gallows Hill",
    "Bluebird",
    "Ember",
];

/// A small deterministic generator, so the library is the same on every run
/// without a dependency.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
        from[(self.next() % from.len() as u64) as usize]
    }
}

/// The title of series `index`. Words repeat across series, so a search for
/// one word matches hundreds of files and a full title only a few.
pub fn series_title(index: usize) -> String {
    let mut rng = Rng::new(index as u64 + 1);
    let adjective = rng.pick(&ADJECTIVES);
    let noun = rng.pick(&NOUNS);
    format!("The {adjective} {noun} {}", index + 1)
}

/// Writes `items` files under `root` and returns how many bytes they take.
/// Each comic and book carries `filler_bytes` of filler, standing in for the
/// pages a scan hashes but never decodes. Each series folder holds
/// `series_size` files.
pub fn library(
    root: &Path,
    items: usize,
    series_size: usize,
    filler_bytes: usize,
) -> io::Result<u64> {
    let mut bytes = 0;
    for index in 0..items {
        let series = index / series_size;
        let number = index % series_size + 1;
        let title = series_title(series);
        let folder = root.join(&title);
        if number == 1 {
            fs::create_dir_all(&folder)?;
        }
        let mut rng = Rng::new(index as u64 + 0x5EED);
        // Seven comics in ten, a quarter books, the rest text.
        let path = match index % 20 {
            0..14 => {
                let path = folder.join(format!("{title} {number:03}.cbz"));
                comic(&path, &title, number, filler_bytes, &mut rng)?;
                path
            }
            14..19 => {
                let path = folder.join(format!("{title} {number:03}.epub"));
                book(&path, &title, number, filler_bytes, &mut rng)?;
                path
            }
            _ => {
                let path = folder.join(format!("{title} {number:03}.txt"));
                fs::write(&path, filler(&mut rng, 8 * 1024, true))?;
                path
            }
        };
        bytes += fs::metadata(path)?.len();
    }
    Ok(bytes)
}

fn comic(
    path: &Path,
    series: &str,
    number: usize,
    filler_bytes: usize,
    rng: &mut Rng,
) -> io::Result<()> {
    let mut zip = ZipWriter::new(BufWriter::new(File::create(path)?));
    let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    let writer = format!("{} {}", rng.pick(&NAMES), rng.pick(&SURNAMES));
    let publisher = rng.pick(&PUBLISHERS);
    zip.start_file("ComicInfo.xml", stored)?;
    write!(
        zip,
        "<?xml version=\"1.0\"?><ComicInfo><Series>{series}</Series><Number>{number}</Number>\
         <Title>{series} #{number}</Title><Writer>{writer}</Writer><Publisher>{publisher}</Publisher>\
         <Summary>Issue {number} of {series}, made for benchmarks.</Summary></ComicInfo>"
    )?;
    zip.start_file("001.png", stored)?;
    zip.write_all(&cover(rng))?;
    // Pages after the cover are only indexed and hashed, never decoded, so
    // filler stands in for them: one large entry and many small ones.
    let pages = 20 + (rng.next() % 20) as usize;
    zip.start_file("002.png", stored)?;
    zip.write_all(&filler(rng, filler_bytes, false))?;
    for page in 3..=pages {
        zip.start_file(format!("{page:03}.png"), stored)?;
        zip.write_all(&rng.next().to_le_bytes())?;
    }
    zip.finish()?.flush()
}

fn book(
    path: &Path,
    series: &str,
    number: usize,
    filler_bytes: usize,
    rng: &mut Rng,
) -> io::Result<()> {
    let mut zip = ZipWriter::new(BufWriter::new(File::create(path)?));
    let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    let author = format!("{} {}", rng.pick(&NAMES), rng.pick(&SURNAMES));
    let publisher = rng.pick(&PUBLISHERS);
    zip.start_file("mimetype", stored)?;
    zip.write_all(b"application/epub+zip")?;
    zip.start_file("META-INF/container.xml", stored)?;
    zip.write_all(
        b"<?xml version=\"1.0\"?><container version=\"1.0\" \
          xmlns=\"urn:oasis:names:tc:opendocument:xmlns:container\"><rootfiles>\
          <rootfile full-path=\"OEBPS/content.opf\" media-type=\"application/oebps-package+xml\"/>\
          </rootfiles></container>",
    )?;
    zip.start_file("OEBPS/content.opf", stored)?;
    write!(
        zip,
        "<?xml version=\"1.0\"?><package xmlns=\"http://www.idpf.org/2007/opf\" version=\"3.0\">\
         <metadata xmlns:dc=\"http://purl.org/dc/elements/1.1/\">\
         <dc:title>{series}, Book {number}</dc:title><dc:creator>{author}</dc:creator>\
         <dc:publisher>{publisher}</dc:publisher><dc:language>en</dc:language>\
         <dc:description>Book {number} of {series}, made for benchmarks.</dc:description>\
         <meta name=\"calibre:series\" content=\"{series}\"/>\
         <meta name=\"calibre:series_index\" content=\"{number}\"/></metadata>\
         <manifest><item id=\"cover\" href=\"cover.png\" media-type=\"image/png\" properties=\"cover-image\"/>\
         <item id=\"c1\" href=\"c1.xhtml\" media-type=\"application/xhtml+xml\"/></manifest>\
         <spine><itemref idref=\"c1\"/></spine></package>"
    )?;
    zip.start_file("OEBPS/cover.png", stored)?;
    zip.write_all(&cover(rng))?;
    zip.start_file("OEBPS/c1.xhtml", stored)?;
    zip.write_all(b"<html xmlns=\"http://www.w3.org/1999/xhtml\"><body><p>")?;
    zip.write_all(&filler(rng, filler_bytes, true))?;
    zip.write_all(b"</p></body></html>")?;
    zip.finish()?.flush()
}

/// Bytes that don't compress, as text when `text` is set.
fn filler(rng: &mut Rng, len: usize, text: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        let word = rng.next().to_le_bytes();
        if text {
            out.extend(word.iter().map(|b| b'a' + b % 26));
            out.push(b' ');
        } else {
            out.extend_from_slice(&word);
        }
    }
    out
}

/// A PNG of coloured blocks, different for every file, so each cover is
/// decoded, resized and hashed like a real one.
fn cover(rng: &mut Rng) -> Vec<u8> {
    const BLOCK: usize = 100;
    let columns = COVER_WIDTH / BLOCK;
    let colours: Vec<[u8; 3]> = (0..columns * (COVER_HEIGHT / BLOCK))
        .map(|_| {
            let v = rng.next().to_le_bytes();
            [v[0], v[1], v[2]]
        })
        .collect();
    let mut raw = Vec::with_capacity(COVER_HEIGHT * (1 + COVER_WIDTH * 3));
    for y in 0..COVER_HEIGHT {
        raw.push(0); // No filter on this scanline.
        for x in 0..COVER_WIDTH {
            let [r, g, b] = colours[(y / BLOCK) * columns + x / BLOCK];
            // A gradient inside each block keeps the image from being flat.
            let shade = ((x % BLOCK) + (y % BLOCK)) as u8 / 4;
            raw.extend_from_slice(&[
                r.saturating_add(shade),
                g.saturating_add(shade),
                b.saturating_add(shade),
            ]);
        }
    }
    let mut idat = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    idat.write_all(&raw).expect("writing to memory");
    let idat = idat.finish().expect("writing to memory");

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&(COVER_WIDTH as u32).to_be_bytes());
    ihdr.extend_from_slice(&(COVER_HEIGHT as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]); // 8-bit RGB.

    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    for (kind, data) in [
        (b"IHDR", &ihdr[..]),
        (b"IDAT", &idat[..]),
        (b"IEND", &[][..]),
    ] {
        png.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut crc = flate2::Crc::new();
        crc.update(kind);
        crc.update(data);
        png.extend_from_slice(kind);
        png.extend_from_slice(data);
        png.extend_from_slice(&crc.sum().to_be_bytes());
    }
    png
}
