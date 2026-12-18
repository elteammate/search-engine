# Research search engine cleanup

The cleanup removed **1,222 source lines (4.2%)** from `7341557` to `9201f88`.
Ranked IDs, order, scores and quality matched on the frozen EN/FR panels.
The [demo launchers](../README.md), controls, scoring rules, candidate
budgets and published snapshots are unchanged.

## Main paths and line counts

I mapped the paths and dependencies and froze the baseline before ranking
cuts by expected removal and ease of future edits. Machine-specific orchestration
came first (350–450 lines), then posting and read adapters (250–350) and
repeated planner, merge and server logic (150–250).

| Scope | Before | After | Net | What changed or stays useful |
| --- | ---: | ---: | ---: | --- |
| [Acquisition](../scripts/combined_wikipedia.py) | 794 | 332 | −462 | Stream local EN then FR dumps into one JSONL corpus. |
| [Corpus and build](../crates/engine/src/corpus/disk.rs) | 1,223 | 1,207 | −16 | Analyze RAM documents once. Share the bounded merge across compaction, final shards and recovery. |
| [Index and storage](../crates/engine/src/index/ii.rs) | 4,975 | 4,498 | −477 | Map terms directly to sources. Share page reads, posting encoding, seeks and union refills. Keep all three codecs, block maxima, batching and read hints for measured comparisons. |
| [Query](../crates/engine/src/query/plan/mod.rs) | 2,595 | 2,456 | −139 | Centralize planner choices and cursor counts. Validate before rewrites. Preserve independent cursors and optional complements. |
| [Shared engine code](../crates/engine/src/tokenizer.rs) | 176 | 284 | +108 | Share [publication](../crates/engine/src/publication.rs) and [integer decoding](../crates/engine/src/varint.rs). Skip redundant normalization only for ASCII or confirmed NFKC input. |
| [Articles](../crates/engine/src/article/search.rs) | 4,296 | 4,242 | −54 | Keep compact dictionaries, the short position decoder, [opt-in blocks](../crates/engine/src/article/blocks/scan.rs) and ordinary fallback. Check whole fields for phrases. Filter and backfill before reranking up to 50. |
| [Passage ranking](../crates/engine/src/ranking/pipeline.rs) | 1,871 | 1,833 | −38 | Share tree traversal and derive fusion evidence from consumed ranks. Keep top-100 lexical, dense, quorum, fusion and ablation comparisons. |
| [Engine CLI](../crates/engine/src/bin/article.rs) | 489 | 482 | −7 | Share article JSONL handling with interactive flushing. |
| [Rust web UI and CLI](../crates/web-ui/src/main.rs) | 1,536 | 1,414 | −122 | Share assets, errors and raw text handling. Use [typed traces](../crates/web-ui/src/playground/sessions.rs). Keep session limits, export and ranked loopback binding. |
| [Experiment scripts](../scripts/ranking/common.py) | 6,397 | 6,376 | −21 | Share [article](../scripts/article/collection.py) and passage batch clients. Retain model, split and source checks. |
| [Script output checks](../scripts/output_paths.py) | 0 | 56 | +56 | Refuse writes inside snapshots and publish completed reports without replacement. |
| [Engine examples](../crates/engine/examples/learned_bench.rs) | 1,648 | 1,629 | −19 | Use the RAM cursor in codec comparisons. |
| [Lucene harness](../benchmarks/lucene/random_load.py) | 602 | 571 | −31 | Share launch and measurement across thread and process tests. |
| [Tracing](../crates/engine/src/tracing/mod.rs) and [browser assets](../crates/web-ui/static) | 2,200 | 2,200 | 0 | Keep recording levels and controls. |
| **Source** | **28,802** | **27,580** | **−1,222** | **1,194 fewer nonblank lines.** |
| Tests | 10,855 | 11,317 | +462 | Includes inline test code and smoke scripts. |
| Markdown | 6,404 | 6,705 | +301 | Includes this report. |
| Cargo manifests and lock | 1,305 | 1,297 | −8 | Removed unused `bytemuck`. No new crate. |

Counts include blanks and comments. Source excludes tests, data and local
timing drivers. Monoio owns file I/O, Tokio and Axum serve HTTP, Rhai runs
scripts and pinned Unicode crates define the analyzer. Models run in Rust.

### Retired behavior

- The one-off full-dump proxy, downloader, retry/status service, automatic build and public launch are gone. Supply [pinned local archives](../README.md#rebuild-the-bilingual-source-from-local-dumps). Sample downloads and the [English Lucene path](../benchmarks/lucene/README.md#full-english-wikipedia-run) remain.
- Extraction, report and benchmark commands refuse occupied outputs. Use fresh private paths outside snapshots, with existing parents, hard links and no concurrent renames. Prefixes before `..` must exist. Keep `scripts/output_paths.py` with the scripts. Packaging needs Python 3. `learned_bench` rereads token exports.
- Planned pauses resume. For ambiguous crash leftovers, keep the files, [recover separately](article-snapshot.md#reproduction-and-recovery) and restart interrupted fits from verified pools. Use unique, sorted v5 runs in regular files from one build, newline terminated with live IDs. Recovery retains inputs and cannot infer missing terms.
- Rust callers of the single-variant posting wrappers, asynchronous skip adapters or iterator append API must use term maps, resident maxima and per-term slices. `web-ui` rejects stray arguments. Use `./--name` for flag-like filenames.

## Paired search

Baseline → candidate on i7-13700KF, 32 GiB RAM and HDD. Same release flags,
requests, limits, CPU placement and warmups. Alternating order, one workload
at a time, no cache flushes. Pooled percentiles and completions per wall second
exclude startup and warmup. HTTP includes loopback and JSON. One client or
worker unless marked c2. Descriptive 95% intervals resample pairs 10,000 times.

| Workload | Per release | p50 ms | p95 ms | Queries/s |
| --- | ---: | ---: | ---: | ---: |
| v5 disk, c1 | 6,144 | 5.667 → 5.560 | 37.553 → 31.145 | 98.81 → 107.18 |
| v5 disk, c2 | 12,288 | 5.666 → 5.548 | 37.647 → 31.019 | 196.31 → 213.50 |
| v5 rare and limited, c1 | 1,200,000 | 0.002201 → 0.002118 | 0.004532 → 0.004371 | 405,716 → 416,905 |
| v5 fixture, c1 eight cores in turn | 921,600 | 0.004735 → 0.004222 | 0.053439 → 0.043793 | 92,159 → 107,494 |
| Article HTTP, ordinary | 8,784 | 122.73 → 116.87 | 371.39 → 348.09 | 6.90 → 7.32 |
| Article HTTP, blocks | 10,736 | 29.54 → 27.72 | 122.14 → 115.68 | 24.49 → 25.63 |
| Dates and phrases, ordinary | 2,496 | 41.37 → 37.77 | 274.51 → 258.65 | 13.12 → 13.89 |
| Dates and phrases, blocks | 2,496 | 25.97 → 25.10 | 104.43 → 98.34 | 27.78 → 29.52 |
| Passage HTTP c1, shared cores | 202,752 | 3.123 → 3.111 | 7.571 → 7.505 | 280.6 → 282.4 |
| Passage HTTP c2, shared cores | 202,752 | 3.656 → 3.700 | 8.173 → 8.193 | 481.2 → 475.4 |
| Passage HTTP c2, two cores | 405,504 | 3.5477 → 3.4814 | 9.5097 → 9.4440 | 475.5 → 482.5 |
| Passage CLI c1, same core | 73,728 | 0.6797 → 0.6777 | 1.8757 → 1.8601 | 1,327.7 → 1,338.4 |
| Workbench disk | 8,960 | 0.515 → 0.494 | 1.675 → 1.116 | 1,398 → 1,672 |
| Disk with complements | 8,960 | 0.561 → 0.529 | 1.515 → 1.021 | 1,366 → 1,631 |
| Workbench RAM | 8,960 | 0.501 → 0.477 | 1.648 → 1.079 | 1,430 → 1,723 |
| Classic RAM, 16 launch pairs | 102,400 | 0.3167 → 0.2846 | 0.4055 → 0.3809 | 3,168 → 3,407 |

- **Boolean** mixes 12 Lucene cases and four French queries, from rare loads to wide unions. Six pairs used 64 rounds after four warmups with batches of 256. In 16 more pairs across eight cores, throughput rose 8.9% (+8.6 to +9.1%). The rare title median rose 1.7% there and fell 7.7% in isolation.
- **Article HTTP** used the published 488-request plan including aliases, adaptive admission, dates and exact phrases. Throughput rose 6.1% (+4.3 to +8.1%) ordinary and 4.6% (+1.5 to +8.2%) with blocks. The last 12 ordinary and 16 block pairs recorded zero physical reads and major faults. Those pairs gained 4.8% and 4.1%. Block title and ordinary body phrase medians rose 10.3% and 8.2% in the mix, then fell 2.1% and 6.8% in 24 filter pairs.
- **Article CLI** alternated releases per query over four validation passes. Engine p50/p95 changed from 13.82/206.63 to 13.26/197.45 ms ordinary and 8.05/68.48 to 7.71/66.55 ms with blocks. Both improved p95 by 4.2% on 36 high-frequency terms.
- **Passage HTTP** used 128 validation questions, 11 methods and three rounds. The first eight shared-core pairs gained 13.7% at c1 and 0.4% at c2. The table shows the next 48 pairs. Rotating across three placements gave +4.9% and −4.9%, with c2 p95 up 2.1%. On two cores, 96 more c2 passes gave +1.5% (−2.1 to +4.9%). Two copies of the baseline differed by 3.6%. I found no reliable overall change.

## Build and storage

| Documents/s unless stated | Pairs | Before | After |
| --- | ---: | ---: | ---: |
| v5 disk, 3k | 8 | 267 | 279 |
| v2 sidecar, 3k | 8 | 383 | 397 |
| v2 sidecar, 60k pilot | 4 | 4,312 | 4,651 |
| Block directory, 60k | 12 | 124,971 | 124,764 |
| v5 recovery, 3k wiki / 48k synthetic | 6 each | 769 / 78,951 | 802 / 78,038 |
| Passage EN / FR on eight cores | 48 each | 15,636 / 17,356 | 19,471 / 18,344 |
| Raw / delta / learned, million IDs/s | 96 each | 11.54 / 12.76 / 8.90 | 12.04 / 13.44 / 8.59 |
| Local XML, full | 1 | 2,938 | 4,342 |
| v5 disk, full | 2 | 1,223 | 1,338 |
| v2 sidecar, full | 4 | 3,937 | 4,279 |
| v2 full with pauses | 1 | 3,836 | 4,177 |
| Block directory, full, all | 8 | 305,257 | 414,546 |
| Block directory, full, zero physical reads | 7 | 485,321 | 503,211 |

The fixture has 1,500 pages per language. Full builds used 10,031,579
documents, matching hashes, identical limits and fresh HDD paths. Both offline
XML workflows reproduced the source receipt and 28,754,242,230 compressed
bytes. Sampled peak output fell from 52.9 to 26.8 GiB. Disk builds gained
9.4% across both orders on one core. Article builds gained 8.7% (+5.8 to
+12.5%) with three workers and 192 MiB runs. The paused run includes restarts
across 24 source and eight merge stages. All 104 disk index files, 1,779
sidecar files and 26 copies of the block file matched the publications byte for byte.
Unequal disk reads skewed the first block pair. The other seven averaged
20.67 → 19.94 s including opening.

Raw writes varied (−4.4% then +4.3%) as did learned (+0.8% then −3.4%,
both paired intervals include zero). All codecs matched across 2,103,141
IDs. Coalesced raw scan times fell 9.318 → 8.670 ms per million IDs in 128 pairs.
With matching warmup, million-ID RAM intersections fell 4.650 → 3.438 ms and
unions 1.545 → 1.405 ms. Simple loads rose 0.381 → 0.411 ms in the short example
and took 0.470 → 0.468 ms in 48 pairs of 256 traversals. Profiled 100k limits
rose 52.0 → 53.5 µs with per-ID checksum barriers and took 35.8 → 36.0 µs with
one barrier per batch. The four cursor loops had matching instruction sequences.

## Exact results

I reproduced the published training and validation protocols and verified split,
model, pool and prediction hashes. The held-out data served only for verification.
Both releases and the publications agree on every row.

| Task and split | Queries | nDCG@10 | RR@10 | Recall |
| --- | ---: | ---: | ---: | ---: |
| Learned articles, validation | 3,222 | .439135 | .409802 | .639770 @50 |
| Learned articles, test | 3,433 | .479718 | .453566 | .672579 @50 |
| Passage union blend, validation | 609 | .535425 | .517402 | .926008 @100 |
| Passage union blend, test | 590 | .511165 | .507044 | .911851 @100 |

Articles average EN/FR topical and alias cells with proxy labels. Passages
average the two languages on the selected MIRACL pool. Judgments are incomplete.
The fixed article pools had 158,551 validation and 169,926 test candidates.
All six retrieval modes, 21 evaluations, 10,000 bootstrap draws, 43 passage
methods and 4,811,412 passage hits agreed. IDs, scores, features and work
counters matched, including 10,446 article and 472,889 passage ties.

The block audit matched pre-rerank and final lists, filter counts and work
counters. Learned search skipped 6,811,161,194 of 8,611,809,261 validation
postings, using the accelerator on 1,015 of 3,222 queries. The filter audit
backfilled 15, 29 and 17 pages in its three nonzero cases. I also checked 336
sparse-ID cases in both modes over CLI and HTTP, 256 generated Boolean plans
against an independent evaluator and all 14,008 pages of 1,476 passage plans
against the published demo.

## Checks and reproduction

I corrected slower frequent terms, classic search, intersections, unions, raw
scans and a 3.1% article build loss on `b980dd6`. The updated analyzer matched
the full algorithm on all 1,112,064 Unicode scalars alone and in two contexts.

Debug and release each passed 193 Rust tests. Four example tests, 31 Python
tests, five protocol checks, three quorum tests, Node navigation, formatting,
docs, smoke tests and both Lucene load modes passed. The deep check decoded
4,116,471,962 postings. A fresh block file matched all 418,070,076 bytes.
Chrome on loopback verified copies of both demo launchers with the rebuilt
release, date and phrase filters, hybrid reranking, Full trace paging and
classic search. The workbench favicon still returns 404. Strict workspace
Clippy fails on existing diagnostics (16 warnings, previously 23). I did
not test downloads, controlled cold cache or overload.

The local archive includes pre-edit `baseline.sha256`, `freeze/metrics-full.json`,
sources, binaries and raw results. Keep sibling `replay-7341557-5RbBnEm7` for
the inputs. See `reproduction/{README,TABLES}.md` for controls, timings and
full commands. These checks use Python 3.12 from the cleanup checkout.

```bash
set -euo pipefail
run=/hdd/search-engine/research-storage-cleanup-20261214/engine-qa-7341557-WOfGPj83
p=$run/reproduction
(cd "$p" && echo '7f6b9e6a8453007737d7cabc25d35deae244dab707f816137232316d592857a3  SHA256SUMS' | sha256sum -c -)
python3 "$p/replay.py" verify
python3 "$p/replay.py" quality
python3 "$p/drivers/count.py" HEAD
python3 "$p/replay.py" fixed oracle matrix pages   # loopback
python3 "$p/replay.py" small repeat               # bilingual fixture
python3 "$p/replay.py" build                      # indexing pilots
```

To try the measured UI here, use the same `p` and `run` as above. Pick one
server at a time and stop with Ctrl+C. For block skipping append
`--blocks "$h/followup-81PP5W1h/full.ab1"` to the article command.

```bash
(cd "$p" && sha256sum --quiet -c SHA256SUMS)
ui="$(mktemp -d /tmp/research-web-XXXXXXXX)/web-ui"
install -m 700 "$p/bin/candidate/web-ui" "$ui"
export SEARCH_ADDR=127.0.0.1:0 TOKIO_WORKER_THREADS=2 MALLOC_ARENA_MAX=2
h=/hdd/search-engine/ranking-scale-20261213
"$ui" --articles "$h/articles-v2" --model "$p/source/experiments/article-v2/models"
"$ui" --rank-demo /work/search-engine/data/ranking-demo-v1/bundle
"$ui" "$run/fixture/index"
```

For clean builds, use separate exports, Rust 1.100.1, cached crates, private
executable `CARGO_TARGET_DIR` paths and
`cargo build --release --workspace --bins --examples --locked --offline`.
For fresh experiment manifests use Git checkouts and the [passage](ranking-reproduction.md),
[article](article-reproduction.md) and [block](article-block-replay.md) recipes.
Keep original source pins when checking published packages.
