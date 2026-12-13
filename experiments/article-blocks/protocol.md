# Exact posting-block experiment

The reference is **optimized** `f5d8f2d`, using the original published
`article` binary, EN+FR article v2 snapshot and model bundle. The
[posting-block paper](https://research.engineering.nyu.edu/~suel/papers/bmw.pdf)
motivates the use of a shallow index of local score bounds before fetching
a compressed block. We will try aligned article ranges with bitmaps to
preserve exact query work counters. This is a variant, without a WAND
pivot or any change in the gate or candidate count.

## Progression

1. Use the existing 60,000-page pilot (deciles of both languages). Build
   only auxiliary metadata for frequent terms, no rewritten payloads.
   Start with 64-row spans, at least 3% document frequency, at most
   256 terms selected by document frequency. Bound uncompressed metadata
   to 1 GiB and work on the HDD. Allow pilot iteration for performance
   and correctness. Record changes and honor the same cap on the full run.
2. Require exact ordered IDs and score bits for the complete lexical pool
   and reranked pages, including ties. Require identical minimum, posting
   count, admitted count, original score-bound pruning count and forward
   counters. Exercise retuned BM25, repeated terms, empty lists, filters
   and backfill. A missing, invalid or stale accelerator must leave a
   working exhaustive traversal of the original coordinates.
3. Scale only if representative pilot cases avoid substantial payload
   reads and show a repeatable warm benefit on a real panel. Estimate
   space and time first. The full job may add metadata alongside the
   snapshot only. Keep the existing demo and default intact.

## Measurements

Use the fixed [training timing panels](../../scripts/article/replay.py)
of 48 EN and 48 FR questions and separately 48 EN and 48 FR aliases.
Use [existing filter controls](../../scripts/article/filter_replay.py)
and additional probes as needed. This is a performance and exactness
experiment, with no use of held-out test queries or selection on
judgments. The primary path is the actual learned search at its published
50-article pool budget and fixed any-word admission. Compare adaptive
requests separately. Include queries with no indexed frequent word in
the overall estimates. Do not trim slow requests.

Warm each process before its measured passes, balance reference and
experimental order, reduce repeats by the per-query median and report
nearest-rank p50/p95. Draw 10,000 paired bootstrap samples with seed
4123 at the independent query/group level. Summarize by language,
term frequency and filter. Report actual bytes and blocks separately
from decoded postings and the logical counts the API exposes. Distinguish
userspace reads, page cache and any observable physical I/O. No cache
eviction, host changes or cold claim from first-process timing alone.
Report build time, disk size, opening and memory costs. Warm gains on a
subset do not justify changing the default.
