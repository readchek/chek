//! Benchmarks a scan of a synthetic library and the catalog queries behind
//! the API's list, search and home endpoints. See this crate's README.

mod generate;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use std::{env, fs, process, thread};

use chek_catalog::{Catalog, NewUser, RecentBy, RecentSeriesCursor, Role, User};
use chek_library::ScanOptions;
use serde_json::{Value, json};

/// The API's default page size.
const PAGE: u32 = 50;
/// How many times each query runs; the median and the slowest 1% are reported.
const RUNS: usize = 200;

struct Args {
    items: usize,
    /// Files in each series folder.
    series_size: usize,
    /// Kilobytes of filler in each comic and book.
    file_kb: usize,
    dir: PathBuf,
    json: Option<PathBuf>,
}

fn args() -> Args {
    let mut parsed = Args {
        items: 10_000,
        series_size: 25,
        file_kb: 96,
        dir: PathBuf::from("target/chek-bench"),
        json: None,
    };
    let mut args = env::args().skip(1);
    while let Some(flag) = args.next() {
        let mut value = || {
            args.next().unwrap_or_else(|| {
                eprintln!("{flag} needs a value");
                process::exit(2);
            })
        };
        match flag.as_str() {
            "--items" => {
                parsed.items = value().parse().unwrap_or_else(|_| {
                    eprintln!("--items takes a number");
                    process::exit(2);
                });
            }
            "--series-size" => {
                parsed.series_size = value()
                    .parse()
                    .ok()
                    .filter(|size| *size > 0)
                    .unwrap_or_else(|| {
                        eprintln!("--series-size takes a number above zero");
                        process::exit(2);
                    });
            }
            "--file-kb" => {
                parsed.file_kb = value().parse().unwrap_or_else(|_| {
                    eprintln!("--file-kb takes a number");
                    process::exit(2);
                });
            }
            "--dir" => parsed.dir = value().into(),
            "--json" => parsed.json = Some(value().into()),
            _ => {
                eprintln!(
                    "usage: chek-bench [--items N] [--series-size N] [--file-kb N] [--dir PATH] [--json PATH]"
                );
                process::exit(2);
            }
        }
    }
    parsed
}

fn main() {
    let args = args();
    let library_dir = args.dir.join(format!(
        "library-{}-{}-{}kb",
        args.items, args.series_size, args.file_kb
    ));
    // A marker written last tells a finished library from a partial one.
    let marker = library_dir.join(".complete");
    let library_bytes = match fs::read_to_string(&marker) {
        Ok(bytes) => bytes.trim().parse().expect("the marker holds a size"),
        Err(_) => {
            eprintln!("writing {} files to {}", args.items, library_dir.display());
            let _ = fs::remove_dir_all(&library_dir);
            fs::create_dir_all(&library_dir).expect("the library folder");
            let bytes = generate::library(
                &library_dir,
                args.items,
                args.series_size,
                args.file_kb * 1024,
            )
            .expect("the library's files");
            fs::write(&marker, bytes.to_string()).expect("the marker");
            bytes
        }
    };

    // The catalog and covers start empty on every run, so the first scan
    // always reads every file.
    let data_dir = args.dir.join("data");
    let _ = fs::remove_dir_all(&data_dir);
    fs::create_dir_all(&data_dir).expect("the data folder");
    let db = data_dir.join("chek.db");
    let catalog = Arc::new(Catalog::open(&db).expect("a new catalog"));
    let library = catalog
        .add_folder_library("Bench", library_dir.to_str().expect("a UTF-8 path"))
        .expect("a library")
        .id;
    let options = ScanOptions {
        workers: chek_library::default_scan_workers(),
        covers_dir: data_dir.join("covers"),
        http: chek_library::http_client().expect("an HTTP client"),
    };
    let runtime = tokio::runtime::Runtime::new().expect("a runtime");

    eprintln!("first scan, {} workers", options.workers);
    let (first, during_first) = scan_with_probe(&runtime, &catalog, library, &options);
    // With the disk cache emptied, a rescan pays for every file it opens,
    // as it would on a disk that hasn't been read for an hour.
    let cold = drop_disk_cache().then(|| {
        eprintln!("second scan, nothing changed, cold disk cache");
        scan_with_probe(&runtime, &catalog, library, &options).0
    });
    eprintln!("second scan, nothing changed, warm disk cache");
    let second = scan_with_probe(&runtime, &catalog, library, &options).0;
    let peak_rss = peak_rss_bytes();

    let admin = user(&catalog, "admin", Role::Admin, &[]);
    let reader = user(&catalog, "reader", Role::Reader, &[library]);
    let queries = queries(&catalog, library, &admin, &reader, args.items);

    let report = json!({
        "items": args.items,
        "libraryBytes": library_bytes,
        "workers": options.workers,
        "firstScan": first,
        "listDuringFirstScan": during_first,
        "secondScanColdCache": cold,
        "secondScan": second,
        "peakRssBytes": peak_rss,
        "databaseBytes": fs::metadata(&db).map(|m| m.len()).ok(),
        "queries": queries,
    });
    let text = serde_json::to_string_pretty(&report).expect("a report");
    println!("{text}");
    if let Some(path) = args.json {
        fs::write(path, text).expect("the report file");
    }
}

/// Scans the library while another thread lists its first page over and
/// over, the way a client browsing during a scan would. Returns the scan's
/// numbers and how long those lists took.
fn scan_with_probe(
    runtime: &tokio::runtime::Runtime,
    catalog: &Arc<Catalog>,
    library: i64,
    options: &ScanOptions,
) -> (Value, Value) {
    let done = Arc::new(AtomicBool::new(false));
    let probe = {
        let catalog = catalog.clone();
        let done = done.clone();
        thread::spawn(move || {
            let mut samples = Vec::new();
            while !done.load(Ordering::Relaxed) {
                let started = Instant::now();
                catalog.publications(library, None, PAGE).expect("a page");
                samples.push(started.elapsed());
                thread::sleep(Duration::from_millis(20));
            }
            samples
        })
    };
    let started = Instant::now();
    let scanned = runtime.block_on(chek_library::scan(
        catalog.clone(),
        library,
        options.clone(),
    ));
    let elapsed = started.elapsed();
    done.store(true, Ordering::Relaxed);
    let samples = probe.join().expect("the probe thread");
    let scanned = scanned.expect("a finished scan");
    (
        json!({
            "seconds": round(elapsed.as_secs_f64()),
            "filesPerSecond": round(scanned.files_seen as f64 / elapsed.as_secs_f64()),
            "recorded": scanned.files_recorded,
            "unchanged": scanned.files_unchanged,
            "failed": scanned.files_failed,
        }),
        summary(samples),
    )
}

fn user(catalog: &Catalog, name: &str, role: Role, library_ids: &[i64]) -> User {
    catalog
        .create_user(
            &NewUser {
                name,
                password_hash: "",
                role,
                library_ids,
            },
            false,
        )
        .expect("a user")
        .expect("a user")
}

fn queries(catalog: &Catalog, library: i64, admin: &User, reader: &User, items: usize) -> Value {
    // Walk the whole library the way a client scrolling to its end does,
    // keeping the cursors a deep page starts from.
    let started = Instant::now();
    let mut ids = Vec::with_capacity(items);
    let mut after = None;
    loop {
        let page = catalog.publications(library, after, PAGE).expect("a page");
        ids.extend(page.iter().map(|p| p.id));
        after = page.last().map(|p| p.id);
        if page.len() < PAGE as usize {
            break;
        }
    }
    let walk_publications = started.elapsed();
    assert_eq!(ids.len(), items, "every file should be listed once");
    let middle = ids[ids.len() / 2];
    let series_id = catalog
        .publication(middle)
        .expect("a publication")
        .expect("a publication")
        .series_id;

    let started = Instant::now();
    let mut series_ids = Vec::new();
    let mut after = None;
    loop {
        let page = catalog
            .series_list(library, None, after, PAGE)
            .expect("a page");
        series_ids.extend(page.iter().map(|s| s.id));
        after = page.last().map(|s| s.id);
        if page.len() < PAGE as usize {
            break;
        }
    }
    let walk_series = started.elapsed();
    let middle_series = series_ids[series_ids.len() / 2];

    // A fifth of the library is in progress, each saved at a different time
    // would be ideal; saves within one second tie and fall back to the id.
    for id in ids.iter().step_by(5) {
        catalog
            .save_progress(
                reader.id,
                *id,
                0,
                r#"{"href":"1","type":"image/png","locations":{"totalProgression":0.4}}"#,
                None,
            )
            .expect("saved progress");
    }

    let word = generate::series_title(0);
    let full_title = word.clone();
    let mut out = serde_json::Map::new();
    let mut time = |name: &str, run: &dyn Fn() -> usize| {
        let mut samples = Vec::with_capacity(RUNS);
        let mut rows = 0;
        for _ in 0..RUNS {
            let started = Instant::now();
            rows = run();
            samples.push(started.elapsed());
        }
        let mut value = summary(samples);
        value["rows"] = json!(rows);
        out.insert(name.to_owned(), value);
    };

    time("publications, first page", &|| {
        catalog.publications(library, None, PAGE).unwrap().len()
    });
    time("publications, middle page", &|| {
        catalog
            .publications(library, Some(middle), PAGE)
            .unwrap()
            .len()
    });
    time("series, first page", &|| {
        catalog
            .series_list(library, None, None, PAGE)
            .unwrap()
            .len()
    });
    time("series, middle page", &|| {
        catalog
            .series_list(library, None, Some(middle_series), PAGE)
            .unwrap()
            .len()
    });
    time("series, from a letter", &|| {
        catalog
            .series_list(library, Some("the s"), None, PAGE)
            .unwrap()
            .len()
    });
    time("series letters", &|| {
        catalog.series_letters(library).unwrap().len()
    });
    for (name, by) in [("added", RecentBy::Added), ("read", RecentBy::Read)] {
        let list = |after: Option<&RecentSeriesCursor>| {
            catalog
                .recent_series(library, reader.id, by, after, PAGE)
                .unwrap()
        };
        time(&format!("series by {name}, first page"), &|| {
            list(None).len()
        });
        let mut middle = None;
        for _ in 0..series_ids.len() / PAGE as usize / 2 {
            middle = list(middle.as_ref()).pop().map(|(_, cursor)| cursor);
        }
        time(&format!("series by {name}, middle page"), &|| {
            list(middle.as_ref()).len()
        });
    }
    time("series publications", &|| {
        catalog
            .series_publications(series_id, None, PAGE, false)
            .unwrap()
            .len()
    });
    time("recently added, admin", &|| {
        catalog
            .recently_added(admin, None, None, PAGE)
            .unwrap()
            .len()
    });
    time("recently added, reader", &|| {
        catalog
            .recently_added(reader, None, None, PAGE)
            .unwrap()
            .len()
    });
    time("continue reading", &|| {
        catalog.continue_reading(reader, None, PAGE).unwrap().len()
    });
    // "the" is in every title, one letter matches most as a prefix, a full
    // title matches one series, and the last matches nothing.
    for (name, query) in [
        ("search, word in every title", "the"),
        ("search, one letter", "s"),
        ("search, one series", full_title.as_str()),
        ("search, author", "tanaka"),
        ("search, no match", "zzyzx"),
    ] {
        time(&format!("{name}, admin"), &|| {
            catalog.search(admin, None, query, 0, PAGE).unwrap().len()
        });
    }
    time("search, word in every title, reader", &|| {
        catalog.search(reader, None, "the", 0, PAGE).unwrap().len()
    });
    time("search, word in every title, page 20", &|| {
        catalog
            .search(admin, None, "the", 19 * PAGE, PAGE)
            .unwrap()
            .len()
    });
    time("publication details", &|| {
        usize::from(catalog.publication_details(middle).unwrap().is_some())
    });
    time("pages of one comic", &|| {
        catalog.pages(ids[0]).unwrap().len()
    });

    out.insert(
        "walk every publication page".to_owned(),
        json!({ "seconds": round(walk_publications.as_secs_f64()), "rows": ids.len() }),
    );
    out.insert(
        "walk every series page".to_owned(),
        json!({ "seconds": round(walk_series.as_secs_f64()), "rows": series_ids.len() }),
    );
    Value::Object(out)
}

/// The median, the slowest 1% and the slowest of `samples`, in milliseconds.
fn summary(mut samples: Vec<Duration>) -> Value {
    if samples.is_empty() {
        return json!({ "runs": 0 });
    }
    samples.sort();
    let at = |q: f64| {
        let index = ((samples.len() - 1) as f64 * q).round() as usize;
        round(samples[index].as_secs_f64() * 1000.0)
    };
    json!({ "runs": samples.len(), "p50Ms": at(0.5), "p99Ms": at(0.99), "maxMs": at(1.0) })
}

fn round(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

/// The most memory this process has held, from Linux's `/proc`. `None`
/// elsewhere.
fn peak_rss_bytes() -> Option<u64> {
    let status = fs::read_to_string(Path::new("/proc/self/status")).ok()?;
    let line = status.lines().find(|l| l.starts_with("VmHWM:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb * 1024)
}

/// Empties Linux's disk cache, which needs root. Returns whether it did.
fn drop_disk_cache() -> bool {
    let _ = process::Command::new("sync").status();
    fs::write("/proc/sys/vm/drop_caches", "3").is_ok()
}
