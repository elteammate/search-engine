# AND_NOT and common-term complement experiment

Measured 2026-10-26 with one low-priority CPU job, no GPU use, and all index/log
artifacts under `/hdd/search-engine/benchmarks/and-not-20261026/`. The matcher
training workload was left running. Executables/build products stayed on SSD.
A final measured run used 11,904 KiB peak RSS, 0.041 seconds of CPU time, and
0.192 seconds wall time (including HDD work), at nice priority 15.

## Method

`cargo run --release -p engine --example and_not_bench -- /hdd/search-engine/benchmarks/NEW_RUN`

The example creates a NEW directory and never overwrites an index. It uses 96,552
live documents with sparse IDs and deletion gaps; the negative term occurs in
95,586 documents (99%), leaving 966 complement postings. Baseline and prototype
postings use the existing learned disk codec. Query counts and ID checksums agree.
There is one warm-up and seven measured trials, with alternating execution order
for the disk comparison. These are warm-page-cache medians, not cold HDD latency
or full-Wikipedia predictions. No production index was rebuilt.

## Results

| Positive query | Results | Normal difference, µs | Disk complement intersection, µs | Prepared production cache, µs |
| --- | ---: | ---: | ---: | ---: |
| Rare: every 997th live doc | 1 | 14.11 | 3.36 | 2.54 |
| Common: every second live doc | 966 | 618.37 | 45.02 | 69.12 |
| All live docs | 966 | 928.27 | 78.06 | 102.54 |
| Almost identical to negative | 1 | 897.90 | 77.02 | 76.39 |
| Same term on both sides | 0 | 0.11 | 76.11 | 0.09 |

The final cache path is about 5.6× faster for the rare query and 9–12× faster for
broad/nearly identical inputs in this small workload. The exact contradiction is
best resolved by canonical planning; production cache selection preserves that fold.

The standalone compressed inverse file costs 8,258 additional bytes. Creating
its vector by binary-searching the universe took 1,238 µs; writing/syncing the
extra HDD index took 85,205 µs. The final in-memory cache prepares with monotonic
probes in 805 µs and retains 390,072 bytes: 386,208 for the explicit live universe
and 3,864 for the inverse DocIds. Metadata and allocator overhead are additional.
Its build cost is repaid quickly by repeated broad exclusions here, while creating
an HDD index for a single query would be a poor tradeoff.

## Decision and usage

Keep the bounded **opt-in in-memory snapshot cache**, alongside ordinary directed
difference. Do not automatically write complements for common terms or build them
inside query execution. The query workbench does not prepare them automatically.
An application can prepare selected terms once when opening an immutable snapshot:

```rust,ignore
let report = catalog.prepare_complements(
    live_doc_ids, // actual sorted unique live IDs, never 1..max_doc_id
    [("content".into(), "the".into())],
    engine::query::complement::ComplementOptions::default(),
).await?;
```

Defaults cap retained DocId arrays at 16 MiB including the shared universe, accept
at most 32 selected terms, and require 90% frequency. This is deliberately too
small to assume that every full-corpus universe fits. Raise it only with an
appropriate memory budget and measured benefit. Errors leave the old cache intact;
terms that do not meet frequency or space limits fall back to ordinary difference.

Preparing a snapshot also restricts all query results to that explicit live set,
before root limits. Borrowing prevents catalog/index mutation under a bound plan;
replacing a catalog field invalidates the cache. Additions/deletions require a new
live snapshot and preparation, so stale complements cannot silently survive rebinds.
Tests cover sparse IDs, excluded/deleted IDs, newly live docs, limits and byte caps.

## Storage and compatibility

New corpus indexes default to `/hdd/search-engine/index-unicode-v1`. Manifests now
require corpus version 5 plus the pinned analyzer identity; old corpus indexes
require an explicit new-directory rebuild. The low-level posting format is still
v2. No full-corpus rebuild, push, deployment or service restart was performed.

87 existing local index/token/companion files (7,324,337 bytes) were copied to
`/hdd/search-engine/legacy-index-files-20261026/` and SHA-256 verified against the
preserved originals. `verified-copy.json` records each source, destination, size
and digest. The historical `/mnt/E/search-engine/enwiki-full-20261001/index-simd-v4-zstd`
path recorded in an old report is absent in this environment, so its 43 GB index
was not migrated or regenerated. Legacy corpus versions remain legacy after copying.

## Validation

`cargo test --workspace -j 1` passed 140 Rust tests including doctests. The existing
UI navigation suite passed 4 tests, JavaScript syntax checking passed, and the
existing downloader suite passed 2 tests. `cargo check --workspace --examples -j 1`
passed. Coverage includes cancellation/Pending, non-consuming seek/peek, negative
EOF, near-identical lists, deterministic canonical forms and 4,096 generated
rewrite equivalence checks against a direct document-set model. End-to-end disk
reopening also verifies Unicode normalization across ingestion and query paths.

The environment has an executable SSD temporary directory and a non-executable
HDD; Rust doctests use the SSD for generated executables. Benchmark index data,
logs, resource measurements and the isolated implementation patch are on HDD.
