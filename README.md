# Search engine playground

A Rust workspace for experimenting with Wikipedia search, from a small JSONL
sample to a disk-backed English/French article index.

- `crates/engine` owns corpus building and opening, Unicode analysis, Boolean
  planning and execution, document access, classic in-memory search, ranked
  whole-article search and the ranked passage experiment.
- `crates/web-ui` provides the CLI, Axum routes, query worker, recorded sessions
  and browser UI.
- `scripts/download_wikipedia.py` streams a dated Wikipedia archive into JSONL
  with the Python standard library. It skips redirects and non-article
  namespaces. Full downloads verify the published SHA-1.

See the [engine API and verification steps](docs/engine-foundation.md), the
[evaluation plan](docs/evaluation.md) and the [MIRACL alignment audit](docs/miracl-audit.md).
The [research cleanup report](docs/research-cleanup.md) maps the main paths
and records API changes, release comparisons and replay commands.

## Ranked articles on the full English and French index

The local article demo searches **10,031,579 pages in one ranked list**.
It uses a side-by-side index and reads the original v5 document store.

```sh
./data/article-graded-v1/run
```

Open the printed loopback URL, try **Marie Curie**, then narrow the results
by edition, inclusive UTC last-edit days or an exact sequence of words
in the title or body. Use Ctrl+C to stop the server. The launcher and
snapshot are local artifacts outside Git. For a fresh build or to compare
checkpoints, use the commands in [article reproduction](docs/article-reproduction.md). The Boolean workbench and the
smaller passage demo below have their own entry points.

The browser starts with the **graded pairwise reranker**, trained on
78,852 numeric relevance judgments and selected by validation pFound@10.
The [graded evaluation](experiments/article-graded-v1/README.md) reports
held-out improvement over both the [previous proxy-trained model](experiments/article-v2/models)
and lexical ranking. Select **Inspect full ranking pipeline** to see the
actual quorum, stage timeline, candidate features and weighted scores, or
use **Order results by** to compare against the lexical baseline.
The model sees only the best 50 eligible pages. Exact filters check
complete forward fields so deeper eligible results can enter that pool.

The [second graded-data experiment](experiments/article-graded-v2/README.md)
provides alternate pairwise and regression model exports trained on 177,508
numeric judgments. Pairwise quality was effectively unchanged, so the first
graded pairwise model remains the default. The experiment documents how to
load either alternate in a separate CLI or browser session.

See [measurements and limitations](docs/article-results.md),
[the model and filter semantics](docs/article-methods.md),
[CLI, HTTP and experiment commands](docs/article-reproduction.md)
and [the sidecar format and build log](docs/article-snapshot.md).

The [MonoForest audit](docs/quorum-monoforest.md) explains how the
optional adaptive policy sets its minimum word count and which known
targets it excludes. Run `python3 scripts/quorum/cases.py` to check
12 worked examples with the Python standard library alone.

For the opt-in [Boolean score gate](docs/article-boolean-gate.md), run
`./data/article-boolean-v1/run` in the sandbox and select the exact or
bounded Boolean candidate policy. The formula uses shallow per-document
coverage; the existing reranker and default OR search remain unchanged.
[The experiment](experiments/article-boolean-gate-v1/README.md) reports
exact compact threshold compilation and held-out comparison, not a proven
ranking-quality advantage.

The [posting-block experiment](docs/article-blocks.md) measures how
much of the same ranked search can skip coordinate reads.
Use the [opt-in CLI and server instructions](docs/article-block-replay.md)
to try it without changing the published demo.

## Ranked passage demo

This workspace includes a separate, local English/French demo with BM25,
proximity, fixed and learned quorum, pairwise reranking and dense fusion.
It runs on small MIRACL passage collections. The article index stays closed.
The v1 corpus contains passages from the judgment pools of all its local
splits, so its reported improvements apply only to that selected collection.

```sh
./data/ranking-demo-v1/run
```

Open the printed loopback URL. Stop the process with Ctrl+C. The local
package is excluded from Git. See the [results and limitations](docs/ranking.md)
and the [reproduction instructions for a fresh checkout](docs/ranking-reproduction.md).

## Run the Boolean workbench

Use Rust with edition 2024 support and Python 3.9+. Run the following commands
from the workspace root to download and build a sample. Choose a fresh
`--output-dir` for each extraction. The downloader can reuse a verified
archive but refuses to replace existing samples, receipts or corpora.

```sh
python3 scripts/download_wikipedia.py
cargo run --release -p web-ui -- --build-index /hdd/search-engine/sample-unicode-v1/documents.jsonl
cargo run --release -p web-ui
```

Open http://127.0.0.1:3000 for the Boolean workbench. These commands build the
default 2,000-article sample into a new `/hdd/search-engine/index-unicode-v1`.
To reopen an existing index, run just the server with its directory as the
positional argument. Ctrl-C stops it. Analyzer changes require a new directory.
For a check without Wikipedia downloads, use the [isolated fixtures](docs/engine-foundation.md#reproduce-the-checks).

```sh
# Use another JSONL corpus or bind address:
SEARCH_ADDR=127.0.0.1:4000 cargo run --release -p web-ui -- data/documents.jsonl

# Optionally use a mirror:
python3 scripts/download_wikipedia.py --mirror-base https://mirror.clarkson.edu/wikimedia/simplewiki --output-dir data/mirror

# Extract every article from the dump (uses more memory when indexed):
python3 scripts/download_wikipedia.py --full-download --limit 0 --output-dir data/simple-full

# Build the larger 50,000-article test corpus separately:
python3 scripts/download_wikipedia.py --limit 50000 --output-dir data/large
SEARCH_ADDR=127.0.0.1:3017 cargo run --release -p web-ui -- data/large/documents.jsonl

# For testing beyond 100,000 documents:
python3 scripts/download_wikipedia.py --limit 150000 --output-dir data/large-150k
SEARCH_ADDR=127.0.0.1:3017 cargo run --release -p web-ui -- data/large-150k/documents.jsonl

# Or choose a smaller sample:
python3 scripts/download_wikipedia.py --limit 500 --output-dir data/small

# With a JSONL file served on port 3017, classic search is also available.
curl 'http://127.0.0.1:3017/api/search?q=astronomy'
cargo test --workspace
# The strict check currently reports existing engine warnings. See the lint notes.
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

Queries run sequentially on a dedicated Monoio worker behind the Axum server.
Pass a plain JSONL file for RAM mode or a built index directory for **disk postings
and full compressed articles**. Disk mode opens the directory once and reads
posting blocks lazily. Results use DocId order. Timeline tracks distinguish
logical cursors from OS threads. Classic ranked search at `/search` needs RAM
mode. Its `/api/search` endpoint returns HTTP 501 in disk mode.

`POST /api/query` accepts `script`, `level` (`profile`, `trace`, `full`),
`result_limit` (1–1,000,000, default 100,000), and `batch_size` (1–4,096,
default 32). `GET /api/playground` describes the corpus. Runs store at most
300,000 trace records and check a 30-second
execution budget between batches. Result caps stop consumption (with one extra
lookahead document), and the UI marks truncation. The queue holds eight jobs.
Results (50 per page), observed IDs (200) and events (70) have
first/previous/next/last and direct page controls.
Filtering resets pagination. `POST /api/query` returns only a run ID, plan,
counts, timings, and aggregated node statistics. The browser holds fetched pages,
not complete results or traces. The server retains at most three runs, expiring
after 30 minutes, with a 512 MiB retention accounting budget (including a
conservative multiplier for parsed traces; not a hard RSS cap). Old runs may be
evicted sooner. Expired/evicted run URLs return HTTP 410 with a rerun message.

`GET /api/runs/{id}/{results|events|storage}` takes a zero-based `page`,
optional bounded `size`, and `q` filter. Events accept `physical`; storage requires
`physical` and optionally accepts `through` (event sequence).
`GET /api/runs/{id}/timeline` uses an unpaginated viewport API with `execution_only`, `mode`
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

## Rebuild the bilingual source from local dumps

Use the two pinned Wikimedia archives `{enwiki,frwiki}-20261001-pages-articles-multistream.xml.bz2`
in `$ARCHIVES`. Pick a new `$WORK` path on a volume with room for both
the stream and the index. Allow about 400 GiB for a full rebuild.
If the checkout is on a non-executable volume, set `CARGO_TARGET_DIR` to
private executable scratch before building.
The [extractor](scripts/combined_wikipedia.py) verifies sizes, SHA-1s and
counts. Keep `download_wikipedia.py` and `output_paths.py` beside it.
It writes one compressed stream and `combined-source.json`.
Kept pages get sequential IDs in EN then FR order, preserving the wiki and
original page ID in metadata. Use the same format for article experiments.

```bash
set -euo pipefail
cargo build --release --locked -p web-ui
ui=${CARGO_TARGET_DIR:-target}/release/web-ui
python3 scripts/combined_wikipedia.py "$ARCHIVES" "$WORK"
"$ui" --build-index "$WORK/documents.jsonl.zst" "$WORK/index"
SEARCH_ADDR=127.0.0.1:3000 SEARCH_AUX_TERMS=content:the,content:of \
  SEARCH_AUX_MEMORY_MIB=128 SEARCH_AUX_MIN_DF=0.5 SEARCH_AUX_TIMEOUT_SECS=180 \
  SEARCH_AUX_MAX_WORK=100000000 "$ui" "$WORK/index"
```

Acquisition, extraction, index build and serving run separately. For native
EN IDs and the RAM-capped probe see the [Lucene workflow](benchmarks/lucene/README.md#full-english-wikipedia-run).

## Build and reopen a disk corpus

```sh
# English Wikipedia (not Simple English), separate from previous corpora:
python3 scripts/download_wikipedia.py --wiki enwiki --limit 200000 --no-sample --output-dir /hdd/search-engine/enwiki-200k
cargo run --release -p web-ui -- --build-index /hdd/search-engine/enwiki-200k/documents.jsonl /hdd/search-engine/enwiki-200k/index-unicode-v1
SEARCH_ADDR=127.0.0.1:3017 cargo run --release -p web-ui -- /hdd/search-engine/enwiki-200k/index-unicode-v1
```

Use new destinations outside published trees. The Rust builders reserve
directories with a `manifest.json` for reading, including through symlinks.
Keep block files, passage indexes and nested experiments in a separate
working directory. Use a private directory with no concurrent renames.

The builder streams JSONL or JSONL compressed
with zstd (`.zst`), spills posting runs at
250,000 token/document pairs, then performs merges with fan-in limited to 64.
Merge inputs use 1 MiB buffers to reduce seeks on HDD storage such as `/hdd/`.
The data directory is configurable; the executable can remain on the SSD.
It writes `title-N.bin` and `content-N.bin` shards, `documents.zst`, a sorted
`documents.idx` and finally a version 5 completion manifest. Shards roll over
at a 64 MiB directory budget. Opening checks the manifest and analyzer,
binds the shards per field and loads the term and document directories.
It needs no source JSONL. Posting payloads and article bodies stay on disk.

For an interrupted merge, `web-ui --resume-index DIR PLAN.json` takes a
complete document store and sorted, newline-terminated spill runs from that
same build. The plan names the source, wiki, analyzer, document count and
the `title` and `content` lists of local `FIELD-source-*.run` files. Recovery
checks ordering and document IDs. Only the experimenter can establish that
the selected runs cover every term. It keeps supplied files and refuses
symlinks for run inputs or occupied output names. Retry a failed merge in
a fresh directory with the same inputs. Publication uses a same-directory
hard link for the final manifest.

The document store groups complete JSON records in independent zstd frames
targeting 256 KiB. A larger record gets its own frame up to 16 MiB. The engine
caches the last decoded frame. Page and raw-text requests read documents on the
HTTP blocking pool, outside Boolean execution. Ordinary pagination reads just
the selected page. A title filter can inspect every returned ID. The browser
shows a prefix of the text. `GET /api/documents/{id}/raw` returns the full
original text as UTF-8 plain text.

An earlier storage experiment used 200,000 English Wikipedia articles from the
2026-10-01 dump: 5,770,591,939 bytes of source JSONL and about 39 GiB of index
files (97,761 title terms and 9,570,677 content terms; one title shard and eight
content shards). A disk-backed `load(CONTENT, "the", NONE)` returned 198,136
matches with a 599-byte initial API response; pages are fetched separately.
The source currently contains raw MediaWiki markup, including templates and
references; this is not a cleaned article-text corpus.

Those historical sizes predate the current compressed format. The
[combined index check](docs/miracl-audit.md#local-snapshot) records the
current English and French snapshot.
A streaming sample cannot verify the complete source archive checksum; the
source manifest records that explicitly.

## Disk storage

The low-level posting writer and loader in `engine::index` can be exercised
directly on Monoio.

```sh
# The destination must not already exist.
cargo run -p engine --example disk_index -- /tmp/example-index.bin
```

`DiskIndexWriter::append(key, ids)` takes a slice, vector or array of strictly
increasing `NonZeroU32` IDs. Materialize iterators one term at a time. The
corpus merge reuses its existing per-term buffer. The example uses the raw
writer. The corpus builder uses the existing
compressed writer, which packs lists of up to 32 IDs consecutively and uses
4 KiB SIMD pages for longer lists. Posting format **v4** stores block maxima
separately from the key directory. The writer publishes the header last.
See [the format](crates/engine/src/index/format.rs) and
[the corpus builder](crates/engine/src/corpus/disk.rs).

`engine::index::loader::open()` loads an `InvertedIndex` mapping each term
to a source. Use `index.get(term)` and ask the source for `num_docs()` or
`num_blocks()`. Sources retain the file and load blocks lazily through the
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

Keys are UTF-8 strings up to 1 MiB. A shard's directory and maxima regions
each have a 256 MiB validation limit. Opening validates metadata and trusts
the posting payloads. Keep completed files immutable. Merge recovery is a
separate offline operation on saved runs in an incomplete directory.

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

Each JSONL line has `id`, `title`, `url`, `text`, and optional `metadata`.
The single-wiki extractor uses the Wikipedia page ID. The combined English
and French corpus assigns sequential IDs and preserves the original identity
in `metadata.source_wiki` and `metadata.source_page_id`. Classic search returns
the metadata object.

- `last_edited_at`: ISO 8601 UTC timestamp of the latest revision **in the dump**.
- `revision_id`, `parent_revision_id`: IDs of that revision and its parent.
- `content_model`, `content_format`: typically `wikitext` and `text/x-wiki`.
- `text_sha1`: the text hash as stored by MediaWiki (base 36).

Unavailable fields are `null`. Older JSONL without metadata still loads.
This current-revision dump does not provide a separate page creation date;
obtaining creation times requires revision history or another metadata source.
The dump date in the source URL is not a page creation or edit timestamp.

**Text retains the original MediaWiki markup.** Indexing and display prefixes
include it. Classic search uses OR matching, logarithmic term frequency, inverse
document frequency and a title boost. Boolean queries specify their own operators.
Neither mode supports stemming or positional phrase queries.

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

Run `cargo run --release -p engine --example learned_bench -- NEW_DIR [TOKENS_BIN]`
to compare raw, delta and learned lists in memory. Use a fresh directory
outside snapshots. The optional [Lucene export](benchmarks/lucene/README.md)
adds ten real lists to the synthetic ones. Each run reads that export again
so a stale `postings.json` cannot stand in for a different input.

### Batched intersections and RAM skip indexes

The DocId executor uses `BatchedAnd` for LeftFirst and RightFirst. It reads up to
256 candidates from the driving child and probes the other with `advance_batch`.
Buffers are reused; misses can move the next driver seek forward. Pending reads,
short batches, non-consuming seeks, and independent shared-subquery cursors are
preserved. The generic `And` still supports non-Clone document steps using its
scalar implementation; Leapfrog is unchanged. `advance_batch` on leaf cursors
currently loops over scalar seeks, which now benefit from the skip index.

Opening v4 posting files builds shared RAM S+ trees from stored block maxima.
A seek finds the first block whose maximum reaches the target, skipping earlier
blocks without reading them.
