//! `chek ext try`: runs a source on this computer the way a server does, in
//! the same host with the same limits, so its author sees what it answers
//! before putting it anywhere.

use std::path::Path;
use std::time::Instant;

use chek_sources::{Content, ContentRating, Error, Fetched, Host, Image, Options, OutboundProxy};

/// Results and chapters listed before the rest are only counted.
const LISTED: usize = 5;

const EVERY_RATING: &[ContentRating] = &[
    ContentRating::Safe,
    ContentRating::Suggestive,
    ContentRating::Erotica,
    ContentRating::Pornographic,
];

/// Where to start. Without a series or chapter, it opens the first of each.
pub struct Trial {
    pub query: String,
    pub series: Option<String>,
    pub chapter: Option<String>,
}

impl Trial {
    /// Searches, opens a series and a chapter, and fetches what a reader
    /// would see first, stopping at the first call that fails.
    pub fn run(&self, wasm: &Path) -> Result<(), String> {
        let bytes =
            std::fs::read(wasm).map_err(|e| format!("couldn't read {}: {e}", wasm.display()))?;
        // A new folder each time, so nothing is answered from an earlier
        // run's cache or cookies.
        let state = tempfile::tempdir().map_err(|e| format!("couldn't make a folder: {e}"))?;
        chek_sources::show_work();
        let host = Host::new(
            state.path(),
            &Options {
                outbound_proxy: proxy()?,
                image_cache_bytes: 0,
                browser_solver: std::env::var("CHEK_BROWSER_SOLVER_URL")
                    .ok()
                    .filter(|url| !url.is_empty()),
                browser_executable: None,
                browser_args: Vec::new(),
                browser_native: false,
                worker_executable: None,
            },
        )
        .map_err(|e| e.to_string())?;
        let source = host.load(&bytes, None).map_err(|e| e.to_string())?;
        let manifest = source.manifest();
        println!("{} {} ({})", manifest.name, manifest.version, manifest.id);
        if manifest.sites.iter().any(|site| site == "example.com") {
            println!(
                "note: this source still reads example.com, which has nothing to read; put your site's host in `sites` and its addresses in the functions below it"
            );
        }

        let chapter = match &self.chapter {
            Some(id) => id.clone(),
            None => {
                let series = match &self.series {
                    Some(id) => id.clone(),
                    None => {
                        let found = step(&format!("search {:?}", self.query), || {
                            source.search(&self.query, 1, EVERY_RATING)
                        })?;
                        let more = if found.has_more {
                            ", with more pages"
                        } else {
                            ""
                        };
                        println!("  {}{more}", count(found.items.len(), "result"));
                        for item in found.items.iter().take(LISTED) {
                            println!("  {:?}  {}", item.id, item.title);
                        }
                        let first = found.items.first().ok_or(
                            "the search found nothing, so there's no series to open; try other words, or --series <id>",
                        )?;
                        if let Some(cover) = &first.cover {
                            image("its first cover", cover, |cover| source.fetch_image(cover))?;
                        }
                        first.id.clone()
                    }
                };
                let about = step(&format!("series {series:?}"), || source.series(&series))?;
                println!("  {}", about.title);
                if about.id != series {
                    println!("  note: it answered with another id, {:?}", about.id);
                }
                let people: Vec<String> = about
                    .contributors
                    .iter()
                    .map(|person| format!("{} ({})", person.name, person.role))
                    .collect();
                for (what, value) in [
                    ("by", people.join(", ")),
                    ("tags", about.tags.join(", ")),
                    (
                        "summary",
                        shortened(about.summary.as_deref().unwrap_or_default()),
                    ),
                ] {
                    println!(
                        "  {what}: {}",
                        if value.is_empty() { "none" } else { &value }
                    );
                }

                let chapters = step(&format!("chapters {series:?}"), || source.chapters(&series))?;
                println!("  {}, in reading order", count(chapters.len(), "chapter"));
                for chapter in chapters.iter().take(LISTED) {
                    let number = chapter.number.as_deref().unwrap_or("no number");
                    println!("  {:?}  {number}: {}", chapter.id, chapter.title);
                }
                chapters
                    .first()
                    .ok_or("the series has no chapters to open")?
                    .id
                    .clone()
            }
        };

        let reading = step(&format!("read {chapter:?}"), || source.content(&chapter))?;
        match reading.content {
            Content::Pages(pages) => {
                println!("  {}", count(pages.len(), "page"));
                let first = pages.first().ok_or("the chapter has no pages")?;
                image("its first page", first, |page| source.fetch_image(page))?;
            }
            Content::File(asset) => {
                let file = step(&format!("fetch {}", asset.url), || {
                    source.fetch_asset(&asset)
                })?;
                println!("  {}", described(&file));
            }
        }
        if source.comment_orders().is_some() {
            match step("comments", || source.comment_summary(&chapter))? {
                Some(summary) => println!("  {}", count(summary.count as usize, "comment")),
                None => println!("  the chapter has none"),
            }
        }
        println!("\nEverything answered.");
        Ok(())
    }
}

/// Runs one call and prints how long it took, as a reader would wait.
fn step<T>(what: &str, call: impl FnOnce() -> Result<T, Error>) -> Result<T, String> {
    println!("\n{what}");
    let started = Instant::now();
    let answer = call();
    println!("  took {} ms", started.elapsed().as_millis());
    answer.map_err(|e| format!("{what}: {e}"))
}

fn image(
    what: &str,
    image: &Image,
    fetch: impl FnOnce(&Image) -> Result<Fetched, Error>,
) -> Result<(), String> {
    if image.transform.is_some() {
        println!("  {what} isn't fetched: only a server can transform images");
        return Ok(());
    }
    let fetched = step(&format!("fetch {}", image.url), || fetch(image))?;
    println!("  {what}: {}", described(&fetched));
    Ok(())
}

fn described(fetched: &Fetched) -> String {
    let kind = fetched.content_type.as_deref().unwrap_or("no type");
    format!("{kind}, {} KB", fetched.bytes.len().div_ceil(1000))
}

fn count(many: usize, what: &str) -> String {
    format!("{many} {what}{}", if many == 1 { "" } else { "s" })
}

fn shortened(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(100) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line,
    }
}

/// The proxy this computer uses for https, if it names one.
fn proxy() -> Result<Option<OutboundProxy>, String> {
    ["HTTPS_PROXY", "https_proxy"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|url| !url.is_empty()))
        .map(|url| OutboundProxy::new(&url, None, None).map_err(|e| format!("HTTPS_PROXY: {e}")))
        .transpose()
}
