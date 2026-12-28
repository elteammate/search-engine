# Ranked articles on the combined Wikipedia index

Start `./data/article-demo-v2/run` and open its printed loopback URL.
The browser defaults to the trained model with any-word admission.
It searches both languages in a single request. The [CLI and API guide](article-reproduction.md)
includes examples, exact experiment commands and the offline verification procedure.

**The 10,031,579-page sidecar is published and verified.** At a cap of 50
eligible articles per query the trained model raised balanced proxy
nDCG@10 from 0.3659 to 0.4797. Most of the gain came from link labels.
For an exact title, the **Fields + early positions** option scored higher
in both editions. See the [quality breakdown](#held-out-quality),
[latency measurements](#latency) and [operating limits](#limits-and-local-artifacts).

## Collection and evidence

The [side-by-side build](article-snapshot.md) took 43 min 21 s at
3,857 pages/s, with a peak RSS of 1.35 GiB. The existing 59.90 GB v5
index remained in place. Serving adds 23.73 GB on the HDD. Retaining
all sorted runs and checkpoints brings the addition to 56.03 GB.
Both passes of the deep check covered all 4,116,471,962 postings.
The [source check](article-snapshot.md#completed-side-by-side-build)
sampled actual tokens. It did not reanalyze every source for the audit.

The index shares the original October 2026 forward records. Each result
has a distinct (wiki, page ID) identity. A single
global vocabulary and score cutoff serve both languages. The model
reorders up to 50 eligible articles. It cannot recover a target
outside those 50. This run scores pages directly. There is no
passage-to-page expansion, dense article index or snippet extraction.

Quality is **exploratory**. The corpus includes every page in the existing
store and its membership was chosen independently of the judgments.
Judgment coverage is narrow. The held-out
panel has 3,433 queries in 2,748 connected groups.

* 2,432 displayed link labels stand in for navigational requests.
  The intended link target can be ambiguous outside its source.
* 359 topical questions use surviving [MIRACL dev passage evidence](https://huggingface.co/datasets/miracl/miracl/tree/5be20db9509754dadad47689368639fcec739c00).
  Of 1,142 questions, 486 had a positive passage whose parent ID,
  title and full normalized text were verified in the current revision.
  Group isolation retained 187 EN and 172 FR questions. Across all
  dev questions 891 query/page pairs have conflicting passage grades.
  Only surviving positives receive credit. No historical negative
  passage is used as a negative page judgment.
* 642 exact-title controls use the same split as the related alias.
  They are kept separate from the selection metric.

The primary score is mean binary nDCG@10 with equal weight on EN alias,
FR alias, EN topical and FR topical. Each question contributes equally
within its cell. Unobserved relevance earns zero measured gain. Paired
95% intervals resample connected groups 10,000 times, seed 4123. These
intervals cannot account for selection bias, label errors or the many
comparisons. See the [protocol](../experiments/article-v2/protocol.md),
[coverage audit](article-methods.md) and [split counts](../experiments/article-v2/splits.json).

## Model selection

The 15,189 training queries produced 749,294 candidates. Only 12,116
queries in 9,796 groups had both an observed target and a contrast in
the pool. Their 591,173 explicit preferences train CPU CatBoost PairLogit.
The alternatives are unlabeled and may themselves be relevant.
The separate quorum regressor uses all training queries, including
target misses.

On 3,222 validation queries, the lexical pool scored 0.3357. The
best per-query models at depths 4, 6 and 7 scored 0.4256, 0.4371 and
0.4391. Equalizing the contributions of the two languages within each
task increased topical mass from 1.57% to 13.79%. The best of these
reweighted models scored 0.4323. Of the 30 grid settings, validation
selected depth 7, 256 trees and a pure model margin. The tree inputs
still include first-stage scores and ranks. The [complete grid](../experiments/article-v2/selection.json),
[validation tables](../experiments/article-v2/validation.md) and
[freeze](../experiments/article-v2/freeze.json) document the choice.


## Held-out quality

The [complete held-out report](../experiments/article-v2/test.md)
includes scores by language and task, ablations, operating points and
intervals. Each method gets up to 50 distinct articles. The first
three methods choose their own top 50. Only the last two rows below
have exactly the same candidates.

| Order | nDCG@10 | RR@10 | Observed recall@10 | Observed recall@50 |
| --- | ---: | ---: | ---: | ---: |
| Merged-field BM25 | 0.2841 | 0.2437 | 0.4426 | 0.6242 |
| Title and body BM25 | 0.3615 | 0.3196 | 0.5312 | 0.6678 |
| Fields with early positions | 0.3659 | 0.3249 | 0.5349 | 0.6726 |
| Trained reranker | **0.4797** | **0.4536** | **0.6049** | 0.6726 |

Separating fields gained 0.0774 nDCG@10 [0.0600, 0.0950]. The early
position bonus alone gained 0.0044 [−0.0009, 0.0096]. Reranking added
**0.1138 [0.1020, 0.1260]** over the early order, with large
differences by task.

| Task | Queries | Early | Reranked | Paired change in nDCG@10, 95% interval |
| --- | ---: | ---: | ---: | ---: |
| English link label | 1,203 | 0.4051 | 0.5759 | +0.1708 [0.1552, 0.1866] |
| French link label | 1,229 | 0.3724 | 0.5655 | +0.1931 [0.1766, 0.2100] |
| English topical | 187 | 0.4101 | 0.4329 | +0.0228 [−0.0027, 0.0503] |
| French topical | 172 | 0.2760 | 0.3445 | +0.0685 [0.0372, 0.1019] |
| English title | 354 | 0.9497 | 0.9198 | −0.0299 [−0.0509, −0.0086] |
| French title | 288 | 0.9363 | 0.8969 | −0.0394 [−0.0639, −0.0156] |

The strongest evidence is for navigating by sampled link labels. Even
that task has substantial noise. Only 85 of 128 sampled labels retained
a marker through the [markup cleanup check](article-methods.md#source-spot-checks).
English topical improvement is uncertain. **Exact-title lookups got
worse in both languages.** The UI keeps the lexical choices available.
No special case was added after seeing the held-out scores.

Across all 3,433 queries, 294 gained an observed target in the first ten
and 33 lost one. On 57 queries no target shared even one query word.
On another 638, the early pool missed every observed target despite
some word overlap. The 136 topical misses outside the pool account
for 38% of that slice. Better ranking within the same 50 cannot fix those.

### Training controls and checks

* The deeper, longer fit beat depth 4 by 0.0231 [0.0164, 0.0300].
  It beat the quarter-sample fit by 0.0111 [0.0049, 0.0176] and the
  navigation-only fit by 0.0136 [0.0072, 0.0204]. The gap over
  alternative pair weights was 0.0058 [−0.0003, 0.0119].
* Dropping title features cost 0.0378, body features 0.0406,
  early-position features 0.0100 and language features 0.0083.
  Suppressing explicit L1 inputs scored slightly higher than the full
  fit, with a full-minus-control difference of −0.0024 [−0.0091,
  0.0040]. The early candidates were fixed throughout. The reported
  model stays the one selected by validation.
* The [repeat fit](../experiments/article-v2/parity.json) reproduced
  all 15 numeric predictors. Rust margins differed from CatBoost's by
  at most 3.56 × 10⁻¹⁵ on 158,551 validation candidates. Online orders
  matched the offline model on all 3,433 test queries and 169,926
  candidates. Recomputing the test report produced identical JSON.
  A [separate standard-library check](../experiments/article-v2/recount.json)
  verified the 242,770 distinct returned page identities, six orders'
  result counts, L2 pool retention and all 210 point estimates from
  1,019,498 test result rows.

### Admission and duplicate entities

The learned minimum match changes admission before L1 scoring.
It is an optional control. The main comparison above uses any-word
admission throughout. The validation setting closest to fixed half
admitted 707,355 versus 705,995 pages per query on the four-cell mean.
It did not exactly match on held-out data.

| Gate | Held-out mean admitted | Observed admission recall | Early nDCG@10 |
| --- | ---: | ---: | ---: |
| At least one | 3,610,144 | 0.9878 | 0.3659 |
| Fixed half | 676,702 | 0.9688 | 0.3654 |
| Boosted, validation count match | 631,083 | 0.9721 | 0.3674 |
| Boosted, validation recall match | 612,666 | 0.9686 | Histogram only |

Relative to half, the served learned gate admitted 45,620 fewer pages
[9,353, 84,352] with recall change +0.0033 [0.0000, 0.0077].
It admitted more on French topical questions, 875,655 versus 552,619.
The threshold changed on just 403 queries, all with at least three
distinct words. The nDCG@10 difference of +0.0020 [0.0002, 0.0047]
is small. These counts include rows subsequently skipped by a score
bound. The gate still traverses the relevant posting lists.

Each result is a distinct wiki page. On the full query mix the share of
the top ten from the query's source edition rose from 81.0% to 83.2%.
Both languages appeared in 47.3% of reranked top tens. Among 490 queries
with a same-title counterpart in the other edition, both appeared in
54.9% of reranked top tens versus 58.2% with early order. Same spelling
alone does not prove the two pages describe the same entity.

In the [separate identity probes](../experiments/article-v2/entity-results.json),
both editions reached the first ten for 7 of 8 shared names under each
order. For the 16 queries using a translated name, reranking put the
corresponding edition in the top ten 16 times and both editions just
twice. These are deliberately familiar subjects. The engine neither
translates a query nor collapses pages across wikis.

## Latency

The [paired replay](../experiments/article-v2/latency.json) used 96 real
questions from MIRACL train and separately 96 training link labels. Each
panel had 48 queries per language from distinct groups. The initial
whole-article implementation at `68d3d84` is the exhaustive reference.
The previous milestone `b7da20a` had no ranked full-article endpoint.
Both lexical engines produced identical ordered IDs and scores on both
panels. Every run requested 50 results.

| Request and measurement | Combined p50 / p95, ms | English | French |
| --- | ---: | ---: | ---: |
| Question, exhaustive lexical | 445.7 / 1,081.9 | 552.5 / 1,211.7 | 352.1 / 816.3 |
| Question, optimized lexical | 167.7 / 425.6 | 207.3 / 429.8 | 141.4 / 304.1 |
| Question, reranked | 176.5 / 373.2 | 261.9 / 425.1 | 165.7 / 296.3 |
| Question, reranked over loopback | **178.3 / 411.0** | 237.5 / 435.7 | 143.7 / 299.5 |
| Link label, exhaustive lexical | 20.4 / 195.6 | 25.6 / 283.9 | 10.8 / 182.7 |
| Link label, optimized lexical | 6.7 / 144.1 | 8.0 / 154.4 | 5.2 / 129.3 |
| Link label, reranked | **7.0 / 95.6** | 8.8 / 158.0 | 4.4 / 92.8 |

I excluded the first pass of each process and took the median of the two
warm measurements per query. The exhaustive and optimized question runs
were in ABBA order. Paired bootstrap intervals use 10,000 query draws.
Lexical time fell on all 96 questions. Median savings were 278 ms [226, 309]
and p95 savings were 656 ms [543, 794]. On link labels 72 of 96 were
faster, with median savings of 13.7 ms [5.5, 26.7].

The loopback row measures a fresh connection, HTTP POST and JSON parsing.
All 288 responses matched the CLI's ordered IDs and scores. On those very
requests the engine measured 177.4 / 410.3 ms. Opening the service took
1.28 s with warm files. Its peak RSS was 2.03 GiB. All other rows measure
inside the engine. Neither timer includes browser rendering.

The measured median for question reranking rose by 8.8 ms [1.3, 32.5]
compared with optimized lexical retrieval. The lower p95 is inconclusive
(−52.4 ms [−74.5, 15.5]). Direct feature and final ranking timers had
medians of just 0.13 and 0.10 ms. First-stage scoring still dominated,
at 159 ms median. These are separate trials on a shared host.

Merged BM25 took 175.4 / 432.2 ms on the question panel. With early
scoring, fixed half took 152.4 / 376.5 ms and the adaptive gate took
152.1 / 358.3 ms. The median difference was −0.2 ms [−16.5, 23.7]
and the p95 difference −18.1 ms [−89.8, 29.9]. There is no clear
latency gain from the learned gate. Each policy still read a median
11.7 million postings per question.

### Cost of exact eligibility

The [filter replays](../experiments/article-v2/filter-rounds.json)
use familiar subjects outside the evaluation, requesting the entire
50-place reranked pool. Counts refer to one pass. Time summarizes
two measured passes after warm-up.

| Constraint | Queries | Hits | Checked for phrases | Body reads | Warm p50 / p95, ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| Title phrase | 24 | 1,069 | 1,078 | 0 | 24.8 / 91.8 |
| Body phrase | 24 | 1,200 | 1,304 | 1,304 | 102.0 / 216.1 |
| Edition and edit days | 32 | 1,600 | 0 | 0 | 35.7 / 91.1 |

Five body queries needed more than 50 checks to fill their lists.
The first body pass took **973 / 1,355 ms** at p50 / p95. Earlier
checks could have warmed some records. No cache eviction was attempted,
so the first pass cannot establish cold-cache performance.
Forward eligibility alone took 908 ms at the median of that pass.
Expect large variation with disk locality, phrase frequency and the
number of rejected candidates.

### Which changes paid off

On the 60,000-page pilot, [processing postings in small row windows](../experiments/article-v2/pilot-blocks.json)
reduced the lexical p50 from 2.48 to 1.75 ms. Separately, [keeping
coordinates for the current top 50](../experiments/article-v2/pilot-features.json)
reduced the candidate export p50 from 3.37 to 2.47 ms with identical
feature vectors.
The [first full replay](../experiments/article-v2/decoder.json) still spent most
of its time traversing lists. I kept each subsequent change only after a
controlled comparison with matching ordered hits and scores. Each row
below comes from its own trial on a shared host. The time differences
are not additive.

| Change | Scope | Before → after p50, ms | Before → after p95, ms |
| --- | --- | ---: | ---: |
| [Inline coordinate decoding and avoid a second large buffer](../experiments/article-v2/decoder.json) | 96 questions, full engine timer | 430 → 317 | 1,112 → 794 |
| [Skip arithmetic under a conservative bound](../experiments/article-v2/bounds.json) | 96 questions, full engine timer | 325 → 228 | 785 → 524 |
| [Decode short gaps with two-byte lookahead](../experiments/article-v2/gaps.json) | 96 questions, full engine timer | 221 → 189 | 485 → 387 |
| [Bypass metadata checks on unfiltered rows](../experiments/article-v2/gaps.json) | 96 questions, full engine timer | 189 → 170 | 387 → 390 |
| [Use complete forward titles](../experiments/article-v2/forward.json) | 24 title constraints, eligibility timer only | 1.805 → 0.020 | 2.576 → 0.065 |

The last unfiltered change helped 82 of 96 queries. Its p95 difference
is inconclusive. The score bound skipped arithmetic for 559,322,247
of 595,554,377 admissions in that measurement. All matching lists
still contribute to the counts. On the 60,000-page pilot,
[four deliberately difficult exclusions](../experiments/article-v2/veto.json)
needed 10 body fetches after the contradiction prechecks, down from
224. These targeted checks do not estimate performance for arbitrary filters.
A [separate equivalence run](../experiments/article-v2/equivalence.json)
matched all non-timing data for 1,383,350 rows across the two training
and validation pools and three validation controls.

## What the running service did

The [forward-record check](../experiments/article-v2/filter-audit.json)
compared five full-index searches with a separate eligibility test on
the original records. All 214 returned articles were eligible. The
194 results in the unfiltered top 100 matched the reference order and
scores exactly. For the other 20, the audit confirmed eligibility and
that they ranked below the original cutoff. The reranker preserved
every eligible candidate set. The **Nelson Mandela** body exclusion
rejected enough pages to require 149 checks for 50 eligible results.
Twenty-nine of the 50 came from below the original top 50.
The **Apollo 11** edition and date filter brought in 17 deeper results
without a body read.

In Chrome, the packaged demo showed both editions of **Marie Curie**
in the first ten results. I opened the stored wikitext from the
first page and paged to results 11–20. With French, both date endpoints
set to 2026-09-22, missing dates allowed, title phrase **Marie Curie**,
title exclusion **film** and learned admission, the browser returned
the French biography (frwiki 4493780). It checked two titles without
a body read. Reloading the URL preserved the form and result, including
at 390 px width. There were no console warnings or errors.

With a 4.5 GiB process cap I also sent two overlapping 24-word requests
to a private server. One traversed 110,399,798 postings and returned 50
articles with all words. The other received HTTP 429. A subsequent
search succeeded. The server rejected a 25th word, a 2,049-byte query
and a learned limit of 51 with HTTP 400.

The [regression commands](article-reproduction.md#regression-checks)
compare CLI and HTTP responses and exercise a small isolated collection.
Those fixtures cover undated pages, late phrases beyond the third
appearance, restart, version errors and backfill. The original Boolean
workbench passed its comparison against `b7da20a`, including opening
each other's v5 fixtures. On the existing full Boolean index the bounded
smoke returned three titles for **astronomy** and two for
**ÉLECTROMAGNÉTISME**. That read-only check ran at `955baf2` before
the final article-only optimizations. The v1 passage regression verified
68 complete HTTP orders with 6,641 IDs against the final web binary.

The workspace passed 178 Rust tests, 14 Python tests and the Node
navigation test. The toy training pipeline ran separately. Formatting,
JavaScript syntax, ShellCheck and strict web Clippy passed. Workspace
Clippy still emits pre-existing engine warnings. I replayed the guide's
CLI and HTTP examples with the local bundle and verified the SHA-256
list for all 694 sidecar serving files.

## Limits and local artifacts

* The historical judgments describe passages. No new human whole-page
  labels were collected. The topical slice favors stable text and easily
  mapped titles. The link sampler favors unambiguous literal links
  observed in a 60,000-page pilot. Neither is a traffic sample.
* Raw wikitext includes references and templates. Dates are the latest
  stored revision's UTC calendar day. All full-snapshot rows have dates.
  Only fixtures can check missing dates here. The [date audit](article-snapshot.md#date-coverage)
  found 460,741 English pages with stored revisions after the date in
  the dump filename.
* The first three positions in each field are early evidence. Exact
  phrase predicates operate on complete forward fields. A restrictive
  condition can require deep backfill and expensive random reads.
  The local server admits one blocking search or source request at a time.
  Latencies are single-client observations, without a host cache flush.
* The [v1 demo](ranking.md) keeps its own passage collections, models
  and UI. Its corpus used judgment pools from all its local splits.
  Its results are conditional on those collections. The old test
  queries and grades played no role in the new fit or selection.
* The working directory is `/hdd/search-engine/ranking-scale-20261213`.
  `articles-v2` is the published snapshot and includes the retained
  sorted runs. `serving.sha256` covers all its serving files.
  `panels` and `miracl-dev` contain the input evidence.
  `retrieval` and `reference-fit` are the earlier comparison runs.
  `final-retrieval`, `fit` and `model` hold the final batches and models.
  `results` contains the aggregate JSON and raw timing replays.
  `final-logs` and the top-level logs record resource limits and exits.
  `bin` and `tooling` are checksummed archives. This HDD is mounted
  noexec, so use the local launcher or a private target to run binaries.
* The first training candidate job stopped after 3,700 queries and
  resumed from the last complete batch. The optimized engine repeated
  retrieval from scratch. The second fit resumed four ablations from
  the saved selection. All numeric parameters matched across
  both fits. The snapshot can be opened directly. [Build recovery](article-snapshot.md#reproduction-and-recovery)
  and [batch replay](article-reproduction.md#retrieval-fitting-and-freeze)
  describe the two restart procedures.
