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
cargo run --release -p web-ui -- --build-index /hdd/search-engine/sample-unicode-v1/documents.jsonl
cargo run --release -p web-ui
```

Open http://127.0.0.1:3000. These commands explicitly build the default 2,000-article sample into
`/hdd/search-engine/index-unicode-v1`; the server reopens that index. Ctrl-C stops it.
Existing indexes are preserved. Analyzer changes require a new-directory rebuild;
no full-corpus reindex or service restart happens automatically.

```sh
# Use another JSONL corpus or bind address:
SEARCH_ADDR=127.0.0.1:4000 cargo run --release -p web-ui -- data/documents.jsonl

# Optionally use a mirror:
python3 scripts/download_wikipedia.py --mirror-base https://mirror.clarkson.edu/wikimedia/simplewiki

# Extract every article from the dump (uses more memory when indexed):
python3 scripts/download_wikipedia.py --full-download --limit 0

# Build the larger 50,000-article test corpus separately:
python3 scripts/download_wikipedia.py --limit 50000 --output-dir data/large
SEARCH_ADDR=127.0.0.1:3017 cargo run --release -p web-ui -- data/large/documents.jsonl

# For testing beyond 100,000 documents:
python3 scripts/download_wikipedia.py --limit 150000 --output-dir data/large-150k
SEARCH_ADDR=127.0.0.1:3017 cargo run --release -p web-ui -- data/large-150k/documents.jsonl

# Or choose a smaller sample:
python3 scripts/download_wikipedia.py --limit 500

curl 'http://127.0.0.1:3000/api/search?q=astronomy'
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
python3 -m unittest discover -s scripts -p 'test_*.py'
```

## Query workbench

The home page includes a Rhai editor, examples, result and batch limits, a clickable
physical plan, document results, execution timelines, and searchable events.
Select a Load node to inspect posting-list metadata and the DocIds observed in
its cursor replies. An event slider reveals observations over time; clicking an
ID shows its first reply. Coverage is by document count: block boundaries and
byte offsets are not captured. Profile mode has no posting observations.
Choose **Profile** for stage timings, **Trace** for cursor operations without batch
buffers, or **Full** for complete query-protocol payloads and lossless JSON export.
Only complete Full recordings support reconstruction. The UI reports record loss.

Queries run on a dedicated Monoio worker behind the Axum server. Pass a JSONL
file for the original RAM mode, or a built index directory for **disk postings
and on-disk document snippets**. In disk mode the directory is opened once;
query cursors read posting blocks lazily. Classic ranked search is RAM-mode only. Timeline tracks distinguish logical cursors from actual OS threads;
currently queries execute sequentially on one worker. Results use DocId order.

`POST /api/query` accepts `script`, `level` (`profile`, `trace`, `full`),
`result_limit` (1–1,000,000; default 100,000), and `batch_size` (1–4,096). `GET /api/playground` describes
the corpus. Runs store at most 300,000 trace records and check a 30-second
execution budget between batches. Result caps stop consumption (with one extra
lookahead document), and the UI marks truncation. The queue holds eight jobs.
Results (50 per page), observed IDs (200), events (70), and timeline intervals
(500, ordered by start time) have first/previous/next/last and direct page controls.
Filtering resets pagination. `POST /api/query` returns only a run ID, plan,
counts, timings, and aggregated node statistics. The browser holds fetched pages,
not complete results or traces. The server retains at most three runs, expiring
after 30 minutes, with a 512 MiB retention accounting budget (including a
conservative multiplier for parsed traces; not a hard RSS cap). Old runs may be
evicted sooner. Expired/evicted run URLs return HTTP 410 with a rerun message.

`GET /api/runs/{id}/{results|events|timeline|storage}` takes a zero-based `page`,
optional bounded `size`, and `q` filter. Events accept `physical`; storage requires
`physical` and optionally accepts `through` (event sequence). Timeline uses an unpaginated viewport API with `execution_only`, `mode`
(`cursor` or `thread`), optional nanosecond `start`/`end`, and `pixels` (32–2048).
It returns stable whole-run tracks and pixel-binned intervals; `count > 1` marks
an aggregate that can be expanded by zooming. Exact payloads stay server-side.
The canvas timeline supports drag-to-pan, wheel zoom, arrow keys, and Fit run.
The plan graph also supports dragging, wheel/button zoom, and Fit plan. Event pages contain summaries only; exact payloads come from
`GET /api/runs/{id}/record/{sequence}`. Full export downloads separately from
`GET /api/runs/{id}/export` without constructing a browser-side Blob.
Completed DocIds and recordings remain in server memory; no session persistence
or distributed/shared cache is provided yet.
These are local experimentation limits, not a hardened public hosting service.

## Build and reopen a disk corpus

```sh
# English Wikipedia (not Simple English), separate from previous corpora:
python3 scripts/download_wikipedia.py --wiki enwiki --limit 200000 --no-sample --output-dir /hdd/search-engine/enwiki-200k
cargo run --release -p web-ui -- --build-index /hdd/search-engine/enwiki-200k/documents.jsonl /hdd/search-engine/enwiki-200k/index-unicode-v1
SEARCH_ADDR=127.0.0.1:3017 cargo run --release -p web-ui -- /hdd/search-engine/enwiki-200k/index-unicode-v1
```

The destination must be new. The builder streams JSONL, spills posting runs at
250,000 token/document pairs, then performs merges with fan-in limited to 64.
Merge inputs use 1 MiB buffers to reduce seeks on HDD storage such as `/hdd/`.
The data directory is configurable; the executable can remain on the SSD.
It writes `title-N.bin` and `content-N.bin` shards, document snippets, a sorted document-offset
directory, and finally a completion manifest. Posting files roll over at a
64 MiB directory budget; opening combines their disjoint terms into one logical
index per field. Failed builds lack the manifest
and cannot be opened. Reopening needs no source JSONL or tokenization. Document
IDs/offsets and posting term directories remain in RAM; posting payloads and
snippet bodies stay on disk. Snippet reads use synchronous seek/read access on the HTTP blocking pool, only
when a result page is requested. The separate UI document layer reuses its read
buffer. Query execution and its timings include no document-row reads.
Title filters explicitly scan returned IDs’ document rows; ordinary pagination
reads only the selected page. No application-level row cache is maintained. Full article text remains in the source.

The verified local sample contains 200,000 English Wikipedia articles from the
2026-10-01 dump: 5,770,591,939 bytes of source JSONL and about 39 GiB of index
files (97,761 title terms and 9,570,677 content terms; one title shard and eight
content shards). A disk-backed `load(CONTENT, "the", NONE)` returned 198,136
matches with a 599-byte initial API response; pages are fetched separately.
The source currently contains raw MediaWiki markup, including templates and
references; this is not a cleaned article-text corpus.

This is a larger-corpus prototype, not yet a whole-English-Wikipedia solution.
One-block-per-term allocation, in-memory term/document directories, and
uncompressed posting data still limit scale. Each file retains the engine’s
256 MiB directory validation limit. Packing short lists, compression, and
on-disk dictionary lookup are next steps.
A streaming sample cannot verify the complete source archive checksum; the
source manifest records that explicitly.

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
Document IDs use `NonZeroU64`; zero is reserved for padding.
Every list reserves at least one block, including empty lists. `finish()`
appends the token directory, syncs the data, then writes and syncs the first
block containing the format version and directory location. The exact version-2
layout is documented in `engine::index::format`. File construction lives in
`index::builder`, opening and directory validation in `index::loader`, and
list operations in `index::storage::seq_docids`.

`engine::index::loader::open()` loads the directory into an `InvertedIndex`; posting metadata
includes its key. Sources retain the file and load blocks lazily through the
existing dynamic cursor API. Asynchronous iterator and cursor operations return
`io::Result`; in-memory block operations remain synchronous. Engine futures and
cursors no longer require `Send`, so file-backed queries must stay on the
Monoio runtime that bound their local file handles. The example uses `FusionDriver`, which
selects io_uring when available and otherwise uses Monoio's legacy driver.

For multiple runtime threads, use `loader::open_shared(path)` once per shard.
It returns an `Arc<SharedShard>` containing the complete validated directory,
shared skip arrays, and a retained OS file. Clone that Arc into each worker,
call `shared.bind()` inside its Monoio runtime, and use `bound.get(term)` to
construct the runtime-local posting source for planning. Binding duplicates
file descriptors but never copies the directory or skip arrays. Positional
reads, cursor state and batch buffers remain independent. The retained file
also keeps bindings attached to the original inode if the path is replaced;
in-place modification remains unsupported. Existing `open/open_into` callers
continue to work through the same validation path.

This first format supports sequential reads/seeks and block-sized skip spans,
but does not yet persist a skip index or use compression. Skipping spans does
no I/O; skipped blocks are not validated. It validates structure, bounds,
ordering of read IDs, and padding, but has no
checksums. Keys are UTF-8 strings (up to 1 MiB); the directory is limited to
256 MiB and kept in RAM. Files are immutable after completion. WAL, online
merging, crash recovery, and atomic generation publication are still future
work; the writer must not be used to overwrite a live index.

## Query language prototype

The experimental query pipeline builds a lazy DAG with Rhai, plans from posting
metadata, and executes through the Monoio cursor APIs. Fields are separate
inverted indexes. For example:

```rust
(load(TITLE, "rust", NONE) | load(CONTENT, "rust", NONE)).limit(10)
```

Only `NONE` (DocId-only output) is currently supported. Loads analyze one Unicode word
with shared NFKC normalization and full case folding;
results are ordered by DocId, with limits allowed only at the query root.
Use `a.and_not(b)` or `a & !b` for document exclusion; `X AND_NOT X` is planned as Empty.
The optimizer canonicalizes AND/OR and applies bounded Boolean rewrites.
An explicitly prepared, snapshot-bound common-term complement cache is optional.
See [query details](docs/query-language.md) and [benchmarks](docs/and-not-benchmark.md).
The web UI at `/` runs this pipeline. The original ranked search remains at
`/search` and `/api/search`.

```sh
# Creates field indexes, prints plan + results, and writes trace.json:
cargo run -p engine --example query_index -- /hdd/search-engine/query-demo
```

See [the language and execution design draft](docs/query-language.md) for the
API, semantics, planner choices, and current limitations.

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

## Execution performance checks

Run `cargo run --release -p engine --example execution_bench` for resident
posting execution, or append `-- 2000` to also measure Trace and Full. Parsing,
planning, disk I/O, document materialization, and trace export are excluded;
executor construction and teardown are included. Each case reports a median of
nine samples and verifies checksums across recording modes. These are
microbenchmarks, not end-to-end HDD latency measurements.

The October 18 optimization pass forwards batches through source cursors and
Limit, fills resident batches directly, and uses galloping search for nearby
seeks. Full batch events serialize borrowed buffers; Trace emits buffer lengths
without first constructing those buffers. Full's wire representation is unchanged.

Local release measurements (five alternating before/after processes pinned to
CPU 2, median of reported medians; 200,000 source IDs, second list every other ID):

| Query | Profile before | Profile after |
| --- | ---: | ---: |
| Load, 200,000 results | 0.380 ms | 0.103 ms |
| Limit, 100,000 results | 0.261 ms | 0.052 ms |
| And, 100,000 results | 4.715 ms | 2.546 ms |
| Or, 200,000 results | 7.618 ms | 4.072 ms |

Profile had no measurable slowdown against disabled tracing in these cases.
`cargo test -p engine --test profile_allocations` checks zero allocations during
a warmed resident Load+Limit batch loop for both modes. This does not include
initialization, block loads, or teardown, and does not imply every operator is
allocation-free. Dynamic cursor dispatch, scalar generic And/Or composition, boxed
block-load futures, and initial disk-buffer allocations remain. Profile retains a few
stage-level timing records per query; it does not wrap each cursor operation.

Sequential disk scans now propagate batch demand to storage, coalescing physical
reads up to 64 KiB while preserving 4 KiB logical blocks and skip spans. Encoded
read buffers are reused, and decoded blocks return to an iterator-local pool
when their owners drop them (at most two spare blocks). Retaining blocks keeps
their data valid and can require additional allocations. Small limits constrain
the demand before I/O. Or and generic scalar And still request individual
documents; the DocId executor now uses the batched And path described below.

Run `cargo run --release -p engine --example disk_scan_bench -- /tmp/new-index.bin`
with a nonexistent output path to compare one-block reads against demand-driven
reads using equal 4,096-document cursor batches and the same buffer pool. The
benchmark builds a one-million-ID list, excludes construction/opening, validates
checksums, discards a warmup, and reports seven-sample medians. Locally these were
2.910 ms versus 2.584 ms (about 11% less time). This measures cached-file scans,
not cold HDD throughput. Tests separately verify eight logical blocks use one
physical read, buffer recycling, bounded small reads, final short windows, and
validation of prefetched blocks only when consumed.

### Batched intersections and RAM skip indexes

The DocId executor uses `BatchedAnd` for LeftFirst and RightFirst. It reads up to
256 candidates from the driving child and probes the other with `advance_batch`.
Buffers are reused; misses can move the next driver seek forward. Pending reads,
short batches, non-consuming seeks, and independent shared-subquery cursors are
preserved. The generic `And` still supports non-Clone document steps using its
scalar implementation; Leapfrog is unchanged. `advance_batch` on leaf cursors
currently loops over scalar seeks, which now benefit from the skip index.

New posting files use format version 2, with block maxima in the trailing
directory for multi-block lists. Opening the file loads these immutable maxima
into RAM once. `IndexedSeqDocIdsSource` composes the existing skip-list layer
with the sequential disk source; a seek selects the first block whose maximum
is at least the target, without reading earlier blocks. Single-block lists need
no extra index. The storage cost is eight bytes per indexed 4 KiB block.

Only version 2 posting files are supported. Rebuild older indexes; legacy
skip sidecars are no longer read. Posting files must remain immutable while open.
