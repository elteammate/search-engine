# Search engine playground

A Rust workspace for experimenting with search against Simple English Wikipedia.

- `crates/engine`: reusable in-memory inverted index, JSONL ingestion, Unicode
  tokenization, and basic TF–IDF-style ranking with boosted title matches.
- `crates/web-ui`: Axum server with an embedded browser UI and JSON search API.
- `scripts/download_wikipedia.py`: standard-library-only Python downloader and
  streaming XML-to-JSONL extraction. Samples a dated official archive and skips
  redirects and non-article namespaces. Full downloads verify the published SHA-1.

## Run

Requires Rust with edition 2024 support and Python 3.9+.
From the workspace root:

```sh
python3 scripts/download_wikipedia.py
cargo run --release -p web-ui
```

Open http://127.0.0.1:3000. The server builds its index on startup; the default
2,000-article sample may take a few seconds to load. Ctrl-C stops the server.

```sh
# Use another JSONL corpus or bind address:
SEARCH_ADDR=127.0.0.1:4000 cargo run --release -p web-ui -- data/documents.jsonl

# Optionally use a mirror:
python3 scripts/download_wikipedia.py --mirror-base https://mirror.clarkson.edu/wikimedia/simplewiki

# Extract every article from the dump (uses more memory when indexed):
python3 scripts/download_wikipedia.py --full-download --limit 0

# Or choose a smaller sample:
python3 scripts/download_wikipedia.py --limit 500

curl 'http://127.0.0.1:3000/api/search?q=astronomy'
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
python3 -m unittest discover -s scripts -p 'test_*.py'
```

## Disk storage

The experimental posting-list storage lives in
`crates/engine/src/index/storage/seq_docids.rs`. It uses Monoio and can be exercised
independently of the existing Tokio/Axum search UI:

```sh
# The destination must not already exist.
cargo run -p engine --example disk_index -- /tmp/example-index.bin
```

`engine::index::builder::DiskIndexWriter::append(key, ids)` streams strictly increasing document IDs
into 4 KiB blocks of little-endian u64 values (512 IDs per full block).
Every list reserves at least one block, including empty lists. `finish()`
appends the token directory, syncs the data, then writes and syncs the first
block containing the format version and directory location. The exact version-1
layout is documented in `engine::index::format`. File construction lives in
`index::builder`, opening and directory validation in `index::loader`, and
list operations in `index::storage::seq_docids`.

`engine::index::loader::open()` loads the directory into an `InvertedIndex`; posting metadata
includes its key. Sources retain the file and load blocks lazily through the
existing dynamic cursor API. Asynchronous iterator and cursor operations return
`io::Result`; in-memory block operations remain synchronous. Engine futures and
cursors no longer require `Send`, so file-backed queries must stay on the
Monoio runtime that opened the file. The example uses `FusionDriver`, which
selects io_uring when available and otherwise uses Monoio's legacy driver.

This first format supports sequential reads/seeks and block-sized skip spans,
but does not yet persist a skip index or use compression. Skipping spans does
no I/O; skipped blocks are not validated. It validates structure, bounds,
ordering of read IDs, and padding, but has no
checksums. Keys are UTF-8 strings (up to 1 MiB); the directory is limited to
256 MiB and kept in RAM. Files are immutable after completion. WAL, online
merging, crash recovery, and atomic generation publication are still future
work; the writer must not be used to overwrite a live index.

## Data

`data/` is gitignored. By default, the downloader streams the start of the
archive and stops after 2,000 eligible articles. It saves a self-contained
`sample.xml.bz2`, extracted `documents.jsonl`, and source metadata in `source.json`.
This avoids downloading the entire Wikipedia archive. A streaming sample cannot
be verified against the full archive's checksum; metadata explicitly records this.

Use `--full-download` to download and verify the complete original archive
(roughly 368 MiB for the September 2026 dump) before extraction. Existing verified
archives are reused. Interrupted downloads restart on the next invocation.
The default sample is the first 2,000 eligible articles in dump order, not a
random or representative selection. Article text in the sample is unmodified.

Each JSONL line has `id` (Wikipedia page ID), `title`, `url`, `text`, and `metadata`.
The metadata object is also returned in search API results:

- `last_edited_at`: ISO 8601 UTC timestamp of the latest revision **in the dump**.
- `revision_id`, `parent_revision_id`: IDs of that revision and its parent.
- `content_model`, `content_format`: typically `wikitext` and `text/x-wiki`.
- `text_sha1`: the text hash as stored by MediaWiki (base 36).

Unavailable fields are `null`. Older JSONL without metadata still loads.
This current-revision dump does not provide a separate page creation date;
obtaining creation times requires revision history or another metadata source.
The dump date in the source URL is not a page creation or edit timestamp.

**Text is original MediaWiki markup, not cleaned prose.** The index and snippets
currently include that markup. This is a baseline for developing your own
parser, ranking, persistence, and indexing pipeline. Query words use OR matching;
there is no stemming, phrase search, or persistent index yet. The whole extracted
corpus and its index live in memory, so start with the sample.

Source: [Wikimedia Simple English Wikipedia dumps](https://dumps.wikimedia.org/simplewiki/).
Article reuse must follow [Wikipedia’s licensing and attribution terms](https://simple.wikipedia.org/wiki/Wikipedia:Copyrights).
Per-article source URLs are retained for attribution and access to page histories.
