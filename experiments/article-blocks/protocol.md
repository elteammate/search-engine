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

## Decision after the bounded pilot

The first whole-process comparison was volatile. Identical warm passes of
the published binary ranged from 136 to 696 ms for 96 questions. Switching
to serial, adjacent pairs in two persistent processes with order alternating
by query and pass reduced exposure to this variation. Use this pairing for
both subsequent pilots and the full run. Keep one warm-up per process,
exclude it and retain all further observations.

The [first paired pilot](pilot.json) and [repeat with Linux I/O counts](pilot-io.json)
on the unchanged 60k sample each used eight measured passes per arm.
Both reduced median fixed-policy question time by about 8% and adaptive
time by 15–16%. Both grouped median difference intervals exclude zero.
Alias median intervals included zero. The repeat avoided 4.04 MB of
38.31 MB covered by indexed lists on fixed questions and 8.02 MB on
adaptive. The ordered results and exact counts matched on all 488 pilot
requests. Another 936 paired comparisons under three different BM25
settings agreed with the full-list scorer. These results justify testing
the same directory on the full snapshot, without enabling it by default.

Before scaling, `df -h` reported 3.0 TiB free on the dedicated HDD,
21 GiB free on the project partition and 17 GiB in the /tmp overlay.
The pilot wrote 2,515,469 bytes for 4,386,808 postings, scanning 2.02M
keys. Its build took 1.91 s after opening the index (1.43 CPU s including
open). At 167.19× the pages and 47.07× the dictionary keys, a simple
page-count projection gives about 733M selected postings, 3.67 GB of
input posting payloads, 421 MB of compressed metadata and 239 CPU s.
The fixed ceiling on tables for 10,031,579 pages is exactly
`ceil(10031579/64) × 24 × 256` = 963,035,136 bytes. Allow several minutes
for variable HDD access. Require 64 GiB free, cap the one-process build
at 4,900 MiB address space and 900 CPU s. Create one new file in the
dedicated HDD experiment folder. No original coordinate or forward
records are rewritten.

## Separate stress check after freezing the implementation

The measured program is `ba88301`. While running the direct comparison
we saw a much higher count of small reads. To check the limits of this
approach, add a separate **single-word** control, outside the original
panel. Use the first four terms and every eighth term by descending DF
of the 256 in the full directory, including numbers and wiki markup
tokens. No query or relevance labels are involved. Use the same 50-page
learned search, one warm-up and four balanced repeats. Keep all 36
cases and report their coverage and any regressions separately. Do not
select a different search policy on those results.

## Disabled-path safeguard

In the first direct run the two unindexed questions slowed down. To
check this outside the very small subset, time the published binary
against the candidate **without** a directory on all 96 questions,
96 aliases, 24 filtered questions and both exact phrase panels. Use
four warm passes. In addition to the original difference of p50s and
p95s, compute the nearest-rank median across queries of the percentage
change in each query's time. Bootstrap that median with the same group
resampling. This shows systematic small regressions across very
different query costs.

The first warm pass on `ba88301` showed a slowdown in the full-list
scoring loop. Inspection of the release code showed an out-of-line
call to the new shared admission method for every admitted row,
including immediately pruned rows. Test inlining that method on the
pilot before taking an implementation change further. Keep all scoring
decisions, layouts, panels and the default policy fixed. If the cost
is corrected, repeat the full comparisons with the corrected version.
The single-word stress set stays outside this decision.

For the 36 words, additionally group by actual mean TF, the sum of full
title and body frequencies divided by the number of matching articles.
Use the independent v2 byte audit. Fix intervals [1,2), [2,5), [5,10)
and [10,∞) before timing this panel. Keep DF slices as well. These are
descriptive controls on frequent vocabulary only.

## Additional grouped validation check

The 96-question timing panel informed several traversal changes. Check
generalization on **all** 3,222 v2 validation strings in file order with
the final `3744f69` engine, with no further implementation selection.
These groups were previously used to calibrate ranking. Here the
outcomes are exactness and speed. Exclude the frozen test. Use the
retained ordered v2 pools and final hits from five modes for exactness.
Also compare the published and accelerated CLIs directly, with the
50-page learned policy and any-word minimum. Use the same balanced
pairing, one warm-up and four subsequent passes. Report the observed
workload and its alias, topical, title, language and DF slices. Keep
different queries from each connected group together in the bootstrap.
This panel contains many more aliases than the timing pilot.

The saved learned run took about 133 s for one pass. Budget 3,600 CPU s
and 4,900 MiB of address space per process for the two sequentially
queried CLIs, with logs in the same HDD work directory. Require 10 GiB
of available memory before the pair. Run separately from all other
measurements. No relevance, label or retrieval-policy comparisons.
