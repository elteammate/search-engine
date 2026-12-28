# Exact posting-block skips on the shared article index

The experiment targets the **ordered lexical pool entering L2**. The
question is how much coordinate I/O can be removed at the *same* ranking,
minimum match, filters and budget. The reference is the published
`f5d8f2d` CLI with its existing row bound, heap, early positions and
coordinate retention. The article snapshot, both fitted models and
the existing demo launcher remain unchanged.

[Protocol and pilot decision](../experiments/article-blocks/protocol.md) ·
[Original article scorer](article-methods.md) ·
[Quorum interpretation](quorum-monoforest.md) ·
[Reproduction commands](article-block-replay.md)

**Keep the directory opt-in.** In the [grouped validation replay](#grouped-validation-workload)
median warm latency fell from **10.12 to 6.75 ms** and p95 from
**201.25 to 51.41 ms**, with the same ordered pool, final scores and
non-timing counters. The directory
helped most on queries containing frequent words. Only 1,015 of 3,222
queries used it. Activation adds about 953 MiB of tables, exact phrase
filters still need the original traversal and some individual searches
slowed down. Many small reads make physical HDD behavior with a cold
cache an open question.

Jump to [measurements](#results-on-10031579-articles),
[frequency slices](#language-and-frequency) or
[payload and kernel I/O](#saved-work-and-the-cost-of-small-reads).

## Method

[Ding and Suel's Block-Max work](https://research.engineering.nyu.edu/~suel/papers/bmw.pdf)
motivates consulting small local upper bounds before reading compressed
postings. Here the shallow directory uses **aligned ranges of 64 article
rows**, including empty ranges. The traversal uses score-ordered prefixes
to rule out rows and visits the remaining rows in increasing document
order. It does not implement the paper's specific WAND pivot sequence.

### Sidecar and validity

[Storage code](../crates/engine/src/article/blocks/store.rs)

* The builder streams adjacent FST offsets. A span too small for the
  required number of postings cannot qualify. Only possible matches need
  a header read. Keep the first 256 terms by decreasing DF then ascending
  word, with at least 3% prevalence. Decode each selected posting list once.
  This selection uses the collection alone.
* Each 24-byte little-endian entry stores two 64-bit masks (any hit and
  title hit), the cumulative 32-bit end in the v2 payload and two 16-bit
  maximum field frequencies. A saturated maximum means unbounded.
  Per-term metadata stores the list's location, DF and original payload
  length. The directory never stores fitted scores, query terms from a
  benchmark or copied positions. The 10M-page original postings stay
  in place. We use the masks to establish absolute rows, consuming the
  original delta even when the preceding span was skipped.
* A checksummed zstd stream contains the `ARTBLK01` header, length-prefixed
  JSON and fixed-size entries. The builder uses exclusive creation and
  checks the source before finishing the stream. An incomplete file is
  unusable. Build into a fresh name. No overwrite or snapshot lock.
* The directory is for a **trusted, immutable local snapshot**. Verify the
  analyzer, format version, row count, and each open segment's Unix
  device, inode, length and nanosecond change time. Check the FST lookup,
  source posting header, span and mask invariants, cumulative DF, payload
  end and frame integrity before installing. Recompute EN prevalence from
  the hit masks and the current edition directory, including mixed-order
  fixtures. This binding deliberately rejects a copied or replaced file.
  It is an integrity check against mistakes and storage errors, without
  cryptographic authentication of an adversarial replacement. Do not edit
  a live snapshot. The CLI and HTTP service warn and scan full lists on
  failed activation. The strict `check-blocks` command fails instead.
* Activation is opt-in. Without a selected term, use ordinary retrieval.
  The audit-pool exporter stays on the full lists for its complete match
  histogram and requested document probes. These are independent of the
  search endpoint's work counters.

### Score proof

[Shallow and deep scans](../crates/engine/src/article/blocks/scan.rs) ·
[Shared score, heap and reranker](../crates/engine/src/article/search.rs)

1. A batch covers at most 4,096 rows. Ordinary lists provide decoded
   coordinates directly. Indexed lists supply exact membership masks and
   their original DF before any coordinate read. The same query features
   and fitted gate compute the minimum. OR, AND or a descending bitset
   recurrence computes the rows that match at least that many distinct
   words. Apply edition and inclusive last-edit-day eligibility, including
   the requested handling of missing dates, before setting any cutoff.
   At activation, build one bit mask for EN, one for missing days and 27
   for the bits of YYYYMMDD per 64 rows from the **current** page table.
   For a lower bound, process day bits from low to high. Start with all
   ones. AND in a mask when the bound bit is one, OR it in otherwise.
   Exclude days at least one above the upper endpoint. Handle undated
   pages separately and always intersect with real posting hits.
2. For nonnegative `k1` and `b` between zero and one, a field's BM25
   factor increases with TF and decreases with length. Use the stored TF
   maximum and zero length as an upper bound, or `k1 + 1` for an unbounded
   frequency. Combined-field BM25 uses the sum of field maxima. Separate
   fields use twice the title plus the body. Multiply by global IDF.
   No old score is reused when parameters change.
3. An ordered adjacent pair contributes at most half the smaller IDF in
   the body and twice that in the title. Charge this ceiling to one
   required endpoint, once per occurrence in the query, including self
   pairs. A missing endpoint precludes that field bonus. Capped offsets
   remain an early-position signal. Exact phrase acceptance uses the
   original complete text.
4. For a particular row, take the last matched word in a permutation
   ordered by increasing global ceiling. Its nonnegative earlier hits
   can contribute no more than that prefix's sum. Retain all hits of
   words whose prefix may reach the heap cutoff. The title-free test uses
   the original mask bound. The title test includes local field maxima
   and both possible pair bonuses. The cutoff is the value of the worst
   retained eligible article at batch start. It can only increase.
5. For a surviving row, use its **actual** matching set in the global
   bound. The extra title allowance is twice the single-field bound
   restricted to words in that title. For combined-field BM25 there is
   no extra allowance. If this row needs a frequent list, tighten again
   with the row's real lengths, TFs for decoded lists, block TF maxima for
   the others and the actual title mask. For the body, a nonzero maximum
   can overstate membership. Count each positional bonus only if both
   endpoints could occur in that field. Each of these tests is sufficient
   to reject a row independently.
6. No skipping by score before the heap fills. Allow a relative `1e-10`
   rounding guard on the nonnegative bounds with at most 24 terms and
   23 pairs. Only a **strictly smaller** ceiling loses. Exact ties go to
   the original scorer and ascending original document ID. The bound
   never uses L2 output. Fetch a term's block only when a surviving row
   hits that term. Coalesce contiguous selected spans into positional
   reads and decode those spans completely.
7. Preserve the old `postings` (sum of full list DFs) and `scored`
   (all eligible admissions). A skipped title-free row whose original
   bound already loses counts in `pruned`. A skipped title row never
   does. If **only** the tighter local test removes a title-free row, the
   original counter may depend on earlier winners in this batch. Save its
   mask and retest the old bound for counting at its original position,
   without opening its coordinates. In a batch with no surviving rows the
   cutoff cannot change, so there is nothing to recount. Survivors use
   the shared per-row bound against the current heap, then the same score
   addition order, heap, coordinate retention, feature construction and
   L2. The additional trace reports traversal work separately.
8. Phrase and exclusion requests always
   use full traversal. An unverified page cannot establish a cutoff.
   The existing forward checks can continue to backfill at arbitrary depth.

## Measurement design

The [replay commands](article-block-replay.md) use only previously
collected data. No rebuild of the passage or article index. No changes
to the gate, L2, length normalizers, query words or pool size. None of
the timing scripts loads the frozen test panel or selects on relevance.

* Take 48 English and 48 French **training** questions from the old
  MIRACL-based timing panel. Use only the strings. Separately sample
  48+48 training aliases from different article groups. The fixed
  hash order is the original [replay sampler](../scripts/article/replay.py).
  The terms can match either edition. These are balanced stress panels,
  not estimates of production traffic.
* Run the learned ranker over 50 eligible articles with the default
  any-word gate. Repeat the questions with adaptive and half-match
  minima. Apply edition and inclusive 2024-01-01 through 2026-07-01
  edit days to the first 12 questions per language. Use the same filter
  on 16 EN/FR entity pairs. Use the existing exact title and body
  controls on those entities, counting a shared query string once.
* The [audit](../scripts/blocks/bench.py) compares each `audit-search`
  pre-L2 list with the published `early` ordering, then checks the
  complete reranked response against the published `learned` response.
  Compare the full ordered list of (row ID, binary64 score) pairs and
  all final hit fields, analyzed words and non-timing counters. Different
  BM25 parameters use the new full-list audit as the reference. The old
  binary cannot change those constants. Audit output is separate from
  timed CLI requests and the public search API.
* Time persistent, separately loaded processes on the shared host.
  Issue requests serially in adjacent pairs, alternating which goes first
  across queries and repeats. Exclude one pass per process. For each query
  take the median of the remaining passes per arm, then nearest-rank p50
  and p95 across queries. Each interval is a 95% percentile interval on
  the **difference of percentiles**, resampling 10,000 paired sets of
  whole groups with seed 4123. EN/FR versions of the same entity stay
  together. These intervals describe query variation conditional on
  these runs. They exclude between-run host load, implementation
  selection and multiple-comparison uncertainty.
* CLI times include lookup through L2 and result construction, excluding
  pipe transport and JSON. Loopback times include a fresh connection,
  JSON and client decoding. Neither includes service startup or rendering.
  The caller compares every timed result hash against the audit.
  Separate panels reuse requests. Never add them up as independent
  samples.

### Interpreting I/O

One block is a **nonempty term × 64-row range** in the auxiliary directory.
A selected block is read and decoded in full. Several adjacent blocks
can share one file read. Skipped counts subtract the selected blocks,
their postings and the corresponding payload lengths. For all terms
together, count each distinct query list once, including unaccelerated
lists at full length. Exclude headers, skip tables, filter-only lists,
additional seeks, forward text and directory loading. The original
traversal reads complete query lists. The trace describes unique payload
coverage, independent of kernel caching.

Linux `/proc/PID/io` in the paired CLI run gives a second measurement.
Subtract the JSONL request from `rchar` and one stdin read from `syscr`.
These measure actual process reads including headers and any forward
work. `read_bytes` is storage I/O charged by the kernel, which can include
readahead. Page cache hits, reads by other processes and readahead prevent
a one-to-one conversion between skipped bytes and physical traffic.

## Results on 10,031,579 articles

### Grouped validation workload

The earlier 96-question panel informed the implementation. After fixing
the engine, we replayed all 3,222 grouped validation queries with the
same CLI pairing and any-word learned ranking. None of their complete
token sequences occurred among the 260 earlier input strings. Different
strings can share words or subject matter. This is a timing check. The
ranking models were previously calibrated on these groups. The frozen
test was excluded.

The [full paired report](../experiments/article-blocks/grouped-cli.json)
uses the median of four warm timings per arm per query. The intervals
below are for the change in the indicated percentile in milliseconds.
“Using blocks” counts queries with any directory term. Title means a
lookup by article title, without an exact phrase filter. Groups may
span rows of this table.

| Slice | Queries / groups | Using blocks | p50 old → new | Δ p50 interval | p95 old → new | Δ p95 interval |
|---|---:|---:|---:|---:|---:|---:|
| All | 3,222 / 2,603 | 1,015 | 10.12 → 6.75 | [−4.80, −2.63] | 201.25 → 51.41 | [−163.23, −139.06] |
| Alias | 2,403 / 2,376 | 594 | 6.50 → 4.89 | [−2.17, −0.88] | 140.27 → 36.83 | [−109.82, −95.22] |
| Topical | 248 / 227 | 244 | 185.24 → 34.85 | [−163.28, −138.24] | 392.40 → 106.34 | [−318.44, −250.78] |
| Title | 571 / 568 | 177 | 14.29 → 9.78 | [−8.78, −2.65] | 162.61 → 53.28 | [−125.26, −91.59] |
| English | 1,642 / 1,329 | 480 | 13.07 → 8.91 | [−6.62, −3.06] | 243.89 → 55.33 | [−203.91, −162.78] |
| French | 1,580 / 1,277 | 535 | 7.08 → 5.27 | [−3.14, −0.83] | 166.10 → 44.35 | [−130.29, −102.93] |
| No indexed term | 2,207 / 1,839 | 0 | 2.67 → 2.64 | [−0.10, +0.02] | 38.69 → 38.10 | [−3.76, +1.50] |
| Indexed term | 1,015 / 887 | 1,015 | 105.85 → 16.55 | [−95.71, −80.57] | 296.83 → 71.29 | [−258.57, −203.24] |

All 16,110 pairs, including warm-up, matched the audited result hashes.
Under the default gate the accelerator helped most on topical questions.
There were 2,551 lower per-query medians. Of 1,015 queries using blocks,
1,010 improved. The remaining five had both positive and negative
differences across passes. Among the 2,207 queries without a directory
term, the paired intervals include zero. The large improvement at p95
reflects faster expensive queries. The median within-query change across
the entire mix was only −2.755% [−2.995%, −2.581%].

Each pass covered 8,611,809,261 logical postings. The selected engine
read and decoded **1,711,130 blocks** and skipped **242,282,493**.
Across all lists that meant decoding 1,800,648,067 postings, skipping
6,811,161,194 and reading 9,048,793,301 of 45,288,463,033 payload
bytes (80.02% saved). The kernel saw 45,333,862,179 → 9,084,492,175
process read bytes and **23,637 → 1,192,788** read calls per pass.
Neither process incurred a storage charge in the four measured passes.

The [first validation pass](../experiments/article-blocks/initial.tsv)
was asymmetric. The preceding exactness run had exercised the accelerated
traversal. Only the published process incurred storage reads, 471,142,400
bytes on 76 queries, including 42 when it ran first. Its initial p50/p95
was 10.62/226.62 ms versus 6.83/56.40 ms. The two processes shared the
page cache, so those figures cannot establish relative cold performance.

### Fixed timing panels against the published CLI

[Four-pass paired measurements](../experiments/article-blocks/cli.json).
All values in ms. The intervals cover the change **with minus without**
acceleration. “Faster” counts requests with a lower per-query median.
Each line uses the same ranking, filters and candidate cap in both arms.

| Panel | Faster | p50 old → new | Δ p50 interval | p95 old → new | Δ p95 interval |
|---|---:|---:|---:|---:|---:|
| Questions, any word | 96/96 | 168.27 → 26.72 | [−170.97, −118.31] | 392.78 → 76.43 | [−368.51, −268.41] |
| Questions, adaptive | 95/96 | 167.58 → 31.69 | [−161.83, −113.20] | 361.62 → 87.84 | [−334.43, −230.66] |
| Questions, half | 95/96 | 152.53 → 27.87 | [−158.94, −109.43] | 388.10 → 68.31 | [−357.22, −262.38] |
| Questions, edition + dates | 23/24 | 175.45 → 27.48 | [−194.87, −112.04] | 379.11 → 50.72 | [−372.80, −208.91] |
| Aliases | 69/96 | 10.31 → 7.76 | [−8.49, +0.08] | 129.89 → 51.03 | [−194.97, −32.94] |
| Entities, edition + dates | 19/32 | 19.47 → 15.83 | [−12.55, +0.91] | 105.73 → 49.98 | [−73.56, −2.87] |
| Exact title | 16/24 | 13.87 → 13.23 | [−0.98, +0.79] | 90.51 → 91.68 | [−0.47, +1.17] |
| Exact body | 8/24 | 61.76 → 60.94 | [−6.06, +20.68] | 169.06 → 168.23 | [−54.82, +13.29] |

**Coverage explains much of the difference.** All 94 questions and 22
aliases touching an indexed term improved under the default policy.
For those 22 aliases p50 fell from 83.33 to 15.17 ms. For the 74 aliases
using ordinary retrieval it went from 4.34 to 4.25 ms with a paired
interval of [−1.15, +0.75]. Only three of the 32 filtered entity
requests used the directory.

Neither exact phrase panel showed a clear change at p50 or p95.
For the 24 body requests both arms traversed every query list and
performed all 1,304 forward reads. Five requests filled a pool of 50
by inspecting more than 50 candidates. The deepest checked 100. The
24 exact title requests checked 1,078 candidates and read no bodies.

### Browser API over loopback

[Two measured passes](../experiments/article-blocks/http.json) after one
warm-up per arm. Both processes answered 488 requests per pass. Each of
the 2,928 paired-run POST responses agreed with the published CLI on
every result field, term and non-timing counter. The same services also
agreed on a stored page's source text and rejected empty queries,
invalid minimums, invalid dates and an attempt to pass a block option
in a request. Intervals and times below are in ms.

| Panel | Faster | p50 old → new | Δ p50 interval | p95 old → new | Δ p95 interval |
|---|---:|---:|---:|---:|---:|
| Questions, any word | 96/96 | 184.03 → 38.21 | [−171.98, −132.69] | 413.61 → 110.58 | [−333.64, −258.70] |
| Questions, adaptive | 96/96 | 162.03 → 30.43 | [−174.83, −115.54] | 374.94 → 97.13 | [−350.18, −239.82] |
| Questions, half | 96/96 | 156.11 → 29.26 | [−168.86, −110.40] | 403.08 → 70.68 | [−382.68, −276.11] |
| Questions, edition + dates | 24/24 | 182.50 → 30.47 | [−202.39, −118.03] | 398.18 → 75.16 | [−348.87, −203.93] |
| Aliases | 75/96 | 15.73 → 10.91 | [−9.64, −0.41] | 138.74 → 61.55 | [−175.60, −33.75] |
| Entities, edition + dates | 23/32 | 20.69 → 20.09 | [−10.94, +1.26] | 81.54 → 36.84 | [−62.86, +5.67] |
| Exact title | 15/24 | 18.65 → 19.84 | [−3.63, +11.46] | 90.60 → 144.33 | [+4.13, +55.44] |
| Exact body | 15/24 | 111.03 → 88.33 | [−50.54, +9.36] | 203.77 → 219.27 | [−53.88, +55.36] |

The title p95 regression prompted a [separate eight-pass replay](../experiments/article-blocks/phrase-http.json)
of both phrase panels. The same binaries and requests agreed on all
864 POSTs. The earlier title tail increase did not repeat. P95 went
from 91.68 to 92.50 ms [−1.23, +0.82] for titles and from 171.78 to
169.92 ms [−2.41, +2.24] for bodies. P50 went from 14.60 to 13.77 ms
and from 61.93 to 61.51 ms respectively. With 16 entity groups and
no skipping on these requests, there is little evidence for a practical
phrase speedup. These follow-up observations are separate from the
original two-pass estimates.

### Language and frequency

Default gate, learned ranking. Language identifies the query panel.
Maximum DF means the largest document frequency among distinct analyzed
words divided by the combined document count. Intervals and individual
work counts for each slice are in the [CLI report](../experiments/article-blocks/cli.json).
A p95 with fewer than 20 queries is just the maximum.

| Panel | Slice | Using blocks / n | p50 old → new | p95 old → new |
|---|---|---:|---:|---:|
| Questions | EN | 46/48 | 211.01 → 30.01 | 424.42 → 67.59 |
| Questions | FR | 48/48 | 133.08 → 25.48 | 312.04 → 76.43 |
| Questions | 1% to <20% | 1/3 | 55.77 → 49.38 | 75.47 → 55.21 |
| Questions | 20% to <50% | 43/43 | 129.67 → 25.48 | 303.91 → 76.43 |
| Questions | ≥50% | 50/50 | 250.35 → 27.61 | 424.42 → 67.59 |
| Aliases | EN | 9/48 | 14.02 → 10.73 | 156.91 → 66.47 |
| Aliases | FR | 13/48 | 5.40 → 4.47 | 106.10 → 27.96 |
| Aliases | <1% | 0/36 | 0.47 → 0.47 | 4.34 → 4.25 |
| Aliases | 1% to <20% | 2/40 | 16.57 → 15.23 | 54.70 → 66.47 |
| Aliases | 20% to <50% | 17/17 | 72.70 → 14.54 | 138.83 → 48.77 |
| Aliases | ≥50% | 3/3 | 243.74 → 20.88 | 331.99 → 31.74 |

### Frequent single words

This [separate stress check](../experiments/article-blocks/single.json)
uses the first four terms and every eighth down to rank 256 by DF.
It includes dates, numbers and markup. The independent decoder counted
**all** occurrences within each field. Mean TF is the sum of title and
body counts divided by the number of matching pages, without capping at
the number of stored positions. All 36 terms passed the lexical and L2
checks. The table uses the same paired four-pass method.

| Mean TF | Faster | p50 old → new | Δ p50 interval | p95 old → new | Δ p95 interval | Payload saved |
|---|---:|---:|---:|---:|---:|---:|
| All | 34/36 | 39.39 → 7.21 | [−52.88, −27.60] | 135.41 → 101.20 | [−110.18, +102.68] | 87.03% |
| 1 to <2 | 3/4 | 60.77 → 14.93 | [−55.61, +2.44] | 98.76 → 101.20 | [−47.69, +2.44] | 82.34% |
| 2 to <5 | 17/17 | 35.87 → 7.21 | [−31.95, −24.32] | 95.50 → 25.22 | [−83.71, −21.36] | 93.67% |
| 5 to <10 | 10/10 | 39.39 → 6.25 | [−55.63, −24.51] | 103.94 → 62.37 | [−82.25, −31.27] | 93.70% |
| ≥10 | 4/5 | 120.22 → 13.49 | [−121.91, +102.68] | 152.18 → 254.86 | [−121.91, +102.68] | 77.32% |

High DF alone was a poor guide to the benefit. For `a` (8.43M pages)
the scan read 404,773 of 44,570,743 payload bytes and the median went
from 120.22 to 5.49 ms. For `ref` (8.28M pages) it read 41,878,474 of
45,228,006 bytes in 11,789 runs. That term has 207,906,576 body hits
and only 11 title hits. The scan could skip just 13,880 of 156,740
blocks. **All four passes slowed down** and the median rose from
152.18 to 254.86 ms. The other regression was `reflist`, which went
from 98.76 to 101.20 ms with 23,761 runs. Its direction varied by pass.
The directory still skipped 4,705,800 of 5,050,953 blocks overall and
decoded 15,358,829 of 124,457,754 postings. The per-word medians,
field counts, block counts and byte totals are in the linked report.
These 36 selected terms provide a stress test. They cannot estimate
the frequency of slowdowns in normal traffic.

### Saved work and the cost of small reads

Totals for one pass. The block columns describe only the 256 selected
terms. Both posting and byte columns cover the entire query, including
terms outside the directory. See the [trace definitions](#interpreting-io).

| Panel | Blocks read / skipped | Postings decoded / skipped | Payload bytes read / skipped | Saved |
|---|---:|---:|---:|---:|
| Questions | 330,676 / 40,744,946 | 144,140,399 / 1,213,373,875 | 728,721,958 / 6,399,129,313 | 89.78% |
| Adaptive | 371,973 / 40,703,649 | 145,488,542 / 1,212,025,732 | 736,292,663 / 6,391,558,608 | 89.67% |
| Half | 356,536 / 40,719,086 | 145,244,087 / 1,212,270,187 | 734,929,693 / 6,392,921,578 | 89.69% |
| Filtered questions | 64,331 / 9,229,240 | 38,233,484 / 277,585,306 | 196,192,673 / 1,456,145,873 | 88.13% |
| Aliases | 27,991 / 3,717,634 | 40,562,765 / 93,760,485 | 205,264,879 / 499,737,304 | 70.88% |
| Filtered entities | 1,678 / 468,114 | 13,772,694 / 11,666,819 | 69,239,683 / 62,552,614 | 47.46% |
| Title or body, each | 0 / 0 | 17,257,924 / 0 | 89,549,403 / 0 | 0% |

For example, the question panel still reported 1,357,514,274 postings,
595,554,377 admissions and 559,322,247 original row prunes. The new
traversal bypassed coordinates for 590,630,211 admitted rows at the
shallow stage. This overlaps the old prune count. The frequent terms
alone required decoding 13,738,272 of 1,227,112,147 postings and reading
79,845,083 of 6,478,974,396 bytes. The other 648,876,875 payload bytes
came from ordinary lists.

Linux measured **7,131,774,310 → 730,950,549** file bytes per warmed
question pass. Reads rose from **2,041 to 224,605**, including 223,425
runs of selected blocks. No storage bytes were charged to either CLI on
any panel during this warm comparison. A seek-heavy HDD workload with
a cold page cache could have a very different outcome.

[Initial observations](../experiments/article-blocks/initial.tsv) show
the limits of the cold evidence. During the first full comparison, after
building and checking the directory, the published and **first prefix**
implementations incurred 67,338,240 and 65,966,080 storage bytes respectively
on 96 questions. All 34 and 42 charged requests were the **first** arm
of their pair. Initial p50/p95 were 217.32/496.08 and 122.39/310.68 ms.
Some data was already resident. The later implementation faced zero
storage reads even on its initial question pass. No cache flushing,
independent cold replicas, concurrent throughput test or controlled
cold-latency estimate.

### Construction and intermediate comparisons

The [bounded 60,000-page pilot](../experiments/article-blocks/protocol.md)
justified building the same sidecar on the full snapshot. The 3% minimum
and 256-term budget were set before seeing full results. On the full
dictionary the least frequent selected term appeared in 1,629,181 pages
(16.24%). The streamed build covered 758,284,762 postings and
3,827,420,804 bytes of original payload. It wrote **418,070,076 bytes**
(398.7 MiB), 1.76% of the 23,733,289,049 bytes in the 694 v2 serving
files. The external v5 document store is excluded from that denominator.

Opening the snapshot cost 1.25 s. Creating and syncing the directory
took another 67.56 s (about 11.2M selected postings/s including dictionary
selection). The process used 46.68 CPU s, 69.04 s wall and 1,964,432 KiB
peak RSS. It ran once. Subsequent versions used those exact same bytes.
The in-memory term tables occupy 963,035,136 bytes, the newer transient
filter masks 36,364,608 bytes. The combined 999,399,744 bytes (953.1 MiB)
fit within the 1 GiB metadata budget. This excludes the base index,
small map/allocator overhead and request workspace.

With empty stdin, the final article CLI reached 1,886,232 KiB peak RSS
without the directory and 2,866,376 KiB with it. The measurements used
the same fitted model. Opening the directory includes decompression,
validation and construction of the filter masks. One strict check took
1.21 s to open the snapshot and 9.63 s to activate the directory. The
next process opened the snapshot, model and directory and exited in
2.94 s total. A subsequent replay of the documented commands with the
archived binary measured 1.15 s to open the snapshot and 1.50 s to
activate the directory. File residency and host load varied during the
runs. Startup is excluded from the query percentiles.

The [direct comparisons](../experiments/article-blocks/contrasts.tsv)
used paired processes for each row below. Times from different rows
should not be chained because host load and cache residency changed.
All variants saw all 488 audit requests with identical results.

| Added mechanism | Panel | Measured passes per arm | p50 old → new | p95 old → new |
|---|---|---:|---:|---:|
| Prefixes and membership directory | Questions | 2 | 196.64 → 95.24 | 437.98 → 286.48 |
| Surviving rows' exact word and title sets | Questions | 2 | 115.59 → 65.68 | 265.54 → 158.67 |
| Real lengths, sparse TF and pair eligibility | Questions | 4 | 53.58 → 28.18 | 143.01 → 72.43 |
| Edition and date masks | Filtered questions | 4 | 52.84 → 23.59 | 77.57 → 50.78 |
| Published vs masks, before full-list fixes | Questions | 4 | 169.96 → 26.58 | 417.29 → 66.46 |

The first version skipped 44.03% of question payload bytes but needed
4,381,834 read runs. Tighter tests reduced that count to 223,425. The
last change addressed a separate observation. With scalar eligibility
checks on the same 24 questions, adding filters raised scoring time by
a median 25.85 ms despite admitting a median 3.86M fewer pages. The
mask change improved every request in that direct comparison.

### What happens without the directory?

Two unindexed questions slowed down in the first comparison. A direct
full-list control showed why this mattered. Sharing the scorer between
the two traversals had introduced a release-mode function call for every
admitted row. On the question panel 559M of 596M admissions immediately
lost to the old row bound. We tested forcing the compiler to inline
that function, then moving coordinate slicing **after** that bound.
On the pilot these changes saved 3.91% and another 1.55% in direct
paired comparisons on questions. Neither changes the scoring formula.

For each implementation below, compare separately against the published
binary, acceleration **off**, with four measured passes on the original
full snapshot. These are medians of **within-query percentage changes**
in time, a separate statistic from the difference between two p50s.
Intervals use the same group bootstrap. Negative means faster.

| Panel | Shared call | Inlined | Deferred slicing, final [95% interval] |
|---|---:|---:|---:|
| Questions | +6.24% | +.58% | −.13% [−.65, +.10] |
| Aliases | +7.84% | +.47% | −1.28% [−1.83, −.93] |
| Filtered questions | +3.23% | +2.11% | +1.76% [+.82, +2.79] |
| Exact title | −.44% | −.28% | −2.04% [−2.81, −.89] |
| Exact body | +.22% | −.20% | −.26% [−.64, +.28] |

This follow-up addressed the broad regression. A small filtered-request
cost remains when disabled. Those 24 questions went from 176.40/372.45
to 178.75/377.60 ms at p50/p95. See [all direct pairs and interval
estimates](../experiments/article-blocks/contrasts.tsv). The residual is
in the unaccelerated search path. The packaged demo still uses its
original binary.

## Exactness and fallback tests

The [comparison digests](../experiments/article-blocks/checks.json) cover
every intermediate version. The selected build matched `f5d8f2d` for
488 requests on each snapshot, including 21,914 candidate positions
on the pilot and 24,198 on the full index. In both cases 330 requests
skipped some blocks. Every method kept the entire pre-L2 order and
score bits, the full reranked output and the non-timing counts. Exact
forward predicates always ran on the original lists.

The retuned comparison used the same metadata with
`(k1, b_title, b_body)` of (1.9, .1, .95), (0, 1, 0) and (5, .95, .05).
Each setting had 312 requests per snapshot. On all 936 cases per
snapshot the lexical ID/score sequence **changed** from the published
tuning and matched the full-list scorer with that override. All
reranked responses and counts matched their respective new references.
Each setting skipped blocks on 233 requests. No minimum or eligible
count changed across settings. The original row-prune count changed on
276, 279 and 288 of the full-index requests respectively, providing a
check against stale score bounds or stale counter values.

We also checked the [retained validation outputs](../experiments/article-blocks/validation.json).
These include 3,222 queries in 2,603 groups. All **16,110** searches
across the five modes gave the same article IDs, edition and source
IDs, score bits, term sequences and non-timing counters as their
historical runs. For learned ranking, the archived candidate export
supplied the full ordered early-position pool as well. The other four
runs end at lexical scoring. The following counts are per mode.

| Mode | Ordered hits | Eligible pages | Blocks read | Blocks skipped |
|---|---:|---:|---:|---:|
| Learned, any word | 158,551 | 5,821,096,044 | 1,711,130 | 242,282,493 |
| Early positions, adaptive | 158,440 | 1,344,955,040 | 1,777,143 | 242,216,480 |
| Early positions, half | 158,403 | 1,518,611,254 | 1,778,265 | 242,215,358 |
| Combined-field BM25 | 158,551 | 5,821,096,044 | 1,948,297 | 242,045,326 |
| Separate title and body BM25 | 158,551 | 5,821,096,044 | 1,121,300 | 242,872,323 |

The [independent directory audit](../crates/engine/examples/block_audit.rs)
opened the original v2 files read-only. It resolved all 256 FST offsets,
checked the source headers and decoded deltas continuously across byte
cuts with a separate varint reader. The 60k pilot matched on 240,128
entries. On the full run **all 40,126,464 entries** matched, including
36,637,997 nonempty spans and 758,284,762 postings. Both masks and both
field maxima agreed throughout. No real maximum reached the saturation
sentinel. The audit took 28.54 s wall, 12.84 CPU s and 83,824 KiB peak
RSS during concurrent correctness checks. It doesn't require a second
index build.

The optional frequency pass agreed on all of these totals. It found
4,317,046 title and 4,953,126,390 body occurrences of the selected
terms. The single-word report contains the frequency file's SHA-256
and checks the 36 words against this ordering, DF and payload size.

[Engine fixtures](../crates/engine/tests/article.rs) include 8,453 rows
with nonconsecutive IDs, interleaved EN and FR editions, empty ranges,
a partial last block, missing edit days, near-identical articles, a
late winner and a term repeated 65,539 times. Eighty combinations of
ranking, query, limit and tuning compare ordinary and accelerated
search with a third traversal that forces all scoring by adding a no-op
title exclusion. The third traversal bypasses row pruning too. A
separate BM25 case sets `k1=0` so all hits tie at the bound and checks
that every nonempty block is read and smaller document IDs win. A
two-batch case verifies the old prune count when the heap changes
after the shallow pass.

The [mask tests](../crates/engine/src/article/blocks/scan.rs) compare
membership against scalar counts for all valid minima up to 24. They
check the strict comparison at equality and at the next larger float,
including repeated adjacent words. A separate test constructs all 63
nonempty combinations of title and body presence for three terms.
It asks the ordinary scorer to set a cutoff equal to that row's exact
score. The shallow pass must keep it even though only one of the three
lists has been decoded. This passed 567 cases across three scoring
rules and three BM25 settings. The [metadata tests](../crates/engine/src/article/filters.rs)
compare every bit against the scalar filter, spanning leap days, open
bounds, both endpoints and both missing-date policies.

The storage tests reject overwriting, truncation, checksum damage,
wrong magic and a different generation with identical document content.
The [CLI and loopback checks](../scripts/blocks/smoke.py) cover
acceleration disabled, working, missing and truncated. They compare
the real POST response to the published CLI across ranking modes,
minimums, a forward veto, filters and no matches. The public API exposes
activation through metadata. Clients cannot set a sidecar path.

### Compatibility checks

In Chrome we opened the published article launcher, then independently
opened the selected release with the directory enabled on another
temporary loopback port. The first ten links for “Marie Curie” and
“What is the largest asteroid?” agreed in both sessions. The former
showed both editions together. On the experimental server we also
followed **Next** on the asteroid query and used **Apply options**
on “histoire de la musique française” with Français, learned minimum
and edit dates 2024-01-01 to 2026-07-01. Search details showed a
minimum of 3 of 5 words, 9,487,970 postings, 686,975 admissions and
513,866 original row prunes. Across five pages there were 50 distinct
French links, edited between 2024-02-23 and 2026-06-28. All 80
displayed edition/page IDs, dates and matching-word counts from these
three searches agreed with a separate run of the published CLI. The
browser console was clear. No external links were opened.

The [original Boolean CLI/HTTP fixture](../scripts/smoke_web_ui.py)
cross-opened compatible bytes with the published build. On the installed
v5 index a limit of 4,600 MiB of address space was too small to open the
engine. After checking available RAM, one isolated read-only replay with
an 8 GiB ceiling reached 5,129,948 KiB peak RSS. The two bounded title
probes returned rows 97, 1121 and 6665 for `astronomy`, and 7251569
and 8758871 for `ÉLECTROMAGNÉTISME`. This was a smoke check only.

The [separate passage demo](../scripts/smoke_rank_ui.py) matched 68
complete HTTP orderings and 6,641 IDs against its packaged batch engine.
The [article smoke test](../scripts/smoke_articles.py) passed on the
generated fixture and the published snapshot with no block directory.
The optional directory requires an explicit CLI or server flag. No
selector, default policy, label or saved result changed in either demo.

### Final checks

* `cargo fmt --all -- --check`, 185 workspace tests, three standalone
  byte-audit tests, 22 standard Python tests and three numeric tests
  passed. Clippy completed with existing warnings elsewhere in the
  workspace, including the unused `bytemuck` dependency.
* Rebuilding both release programs after the extra test coverage
  produced byte-identical files to the measured pair. Recomputing the
  full paired reports, checks and tables from the retained observations
  also matched byte for byte.
* Both installed demo packages and all 694 files listed in the v2
  serving checksum manifest passed SHA-256 checks. The original v5
  inventory matched on names, inodes, lengths and modification times,
  with hashes for files at most 1 MiB. Large v5 files were not rehashed.
  All 44 original source and input hashes matched at `f5d8f2d`.
* The [replay guide](article-block-replay.md) gives the commands,
  process limits and artifact locations. The HDD run uses about
  541 MiB in total, including logs, earlier binaries and both auxiliary
  files. No indexing or training job is needed to try the measured path.
