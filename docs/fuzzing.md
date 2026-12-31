# Damaged-file tests

A library folder holds whatever people put in it: downloads that stopped
halfway, archives from old tools, files renamed to the wrong extension. A scan
must get through all of it. Reading one bad file may fail, and the file is then
listed with the library's scan failures, but the read must return: no panic, no
hang, and no page that lies outside its file.

Two things check that, and they share their checks
(`crates/chek-formats/tests/support/mod.rs`).

## In `cargo test`

`crates/chek-formats/tests/fuzz.rs` builds a small valid file of every format,
damages each one a few hundred times in seeded random ways, and reads the
results as a scan does: detect, metadata and page index, cover, first pages.
The sequence is fixed, so the same files are read on every run and on every
pull request.

```sh
cargo test -p chek-formats --test fuzz
# More files, or another sequence:
CHEK_FUZZ_ITERATIONS=20000 CHEK_FUZZ_SEED=7 cargo test -p chek-formats --test fuzz
```

A failure names the file it kept under `target/tmp/fuzz-failures`. To look at
one file, give its whole path, since the test runs from the crate's folder:

```sh
CHEK_FUZZ_FILE=$PWD/target/tmp/fuzz-failures/cbz-165.cbz \
  cargo test -p chek-formats --test fuzz one_file -- --nocapture
```

With the fix, copy the file to `crates/chek-formats/tests/corpus/regressions`.
Every file there is read on every run. Name it for what was wrong, and keep its
extension.

The RAR and 7-Zip seeds in `tests/corpus/seeds` are files, since nothing in
the workspace writes those formats. `seed.cbr` was written by hand as a RAR 5
archive of stored entries; the `.cb7` files come from `7z a`.

## Coverage-guided, with cargo-fuzz

`fuzz/` is a [cargo-fuzz](https://rust-fuzz.github.io/book/cargo-fuzz.html)
target that reads each input as one of the formats, picked by its first byte,
and learns from the code each input reaches. It needs a nightly toolchain.

```sh
cargo install cargo-fuzz
CHEK_FUZZ_CORPUS=$PWD/fuzz/corpus/read_file cargo test -p chek-formats --test fuzz write_corpus
cd fuzz
cargo +nightly fuzz run read_file -- -max_len=8192 -timeout=30
```

A crash is saved under `fuzz/artifacts/read_file`. Drop its first byte, give
it the extension that byte picked (the list is in
`fuzz/fuzz_targets/read_file.rs`), and it is a file for the steps above.

The Fuzz workflow runs both every week, the first with a new sequence, and
keeps what fails as an artifact.

## What they don't cover

Random damage rarely builds a file that is slow on purpose: tens of thousands
of nested elements, or a tiny image that declares billions of pixels. Those
were found by reading the parsers and are kept as tests
(`tests/corpus/regressions` and `slow_files_stay_fast`). When a parser gains a
loop over something the file counts, add a file that makes the count large.

libvips, poppler and libarchive are C libraries. The tests run them on every
damaged file, and a crash inside one would stop the test run, but the
coverage-guided fuzzer can't see into them, so it doesn't steer toward their
bugs. Keep them up to date.
