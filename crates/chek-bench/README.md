# chek-bench

Measures how Chek's server handles a large library: how long a scan takes,
how much memory it uses, and how long the catalog queries behind the API's
lists, search and home screen take.

```sh
cargo run --release -p chek-bench
```

It writes a synthetic library once, scans it into a new catalog, scans it
again, runs each query 200 times and prints a JSON report.

| Option | Default | Meaning |
| --- | --- | --- |
| `--items N` | 10000 | Files in the library |
| `--series-size N` | 25 | Files in each series folder. 1 makes every file a series of its own |
| `--file-kb N` | 96 | Kilobytes of filler in each comic and book |
| `--dir PATH` | `target/chek-bench` | Where the library and catalog go |
| `--json PATH` | none | Also write the report to this file |

The default library takes 3.5 GB. It is kept between runs and written again
only when `--items`, `--series-size` or `--file-kb` changes; the catalog and covers start
empty every run.

## The library

Seven files in ten are CBZ comics with a `ComicInfo.xml`, a quarter are
EPUBs and the rest are text files, 25 to a series folder by default. Every comic and
book has its own 800 by 1200 PNG cover, so the scan decodes, resizes and
hashes a different image for each file. Titles share words, so a search for
one word matches thousands of files and a full title matches one series.
The same options always write the same bytes.

The files are much smaller than real comics. A scan hashes every byte of a
file, so set `--file-kb` near your files' size to see what hashing adds.

## What the report holds

- `firstScan`: every file is read, hashed and recorded, and its cover made.
- `secondScanColdCache`: nothing changed, and Linux's disk cache was
  emptied first. `null` when the cache can't be emptied, which needs root.
- `secondScan`: nothing changed, with the disk cache warm.
- `listDuringFirstScan`: how long the library's first page took while the
  scan ran, asked every 20 ms.
- `peakRssBytes`: the most memory the process held. Linux only.
- `queries`: the median (`p50Ms`), slowest 1% (`p99Ms`) and slowest run of
  each query, in milliseconds. A fifth of the library has a saved position
  for Continue Reading. The two walks page through the whole library the
  way a client scrolling to its end does.

Queries run against the catalog directly, so the numbers leave out HTTP,
sign-in checks and JSON. Compare runs on the same machine only.
