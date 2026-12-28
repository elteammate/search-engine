# Query-specialized Boolean score gate

**Result:** the count-only shallow boosting model compiles to an exact,
compact Boolean formula on every one of the 476 untouched test queries.
This is a verified alternative to the scalar adaptive minimum, **not a
demonstrated quality improvement**. Existing defaults and the incumbent
graded pairwise reranker remain in place. The optional gate files are adjacent
to the [incumbent model](../article-graded-v1/models/). For the algorithm,
threshold semantics, formulas, and reproduction see
[the method document](../../docs/article-boolean-gate.md).

## Supervision and validation selection

Use the verified first and second labeling waves combined: 180k training
query–article records (177,508 numeric grades, 9,000 training query IDs), 10k
original validation records, and 10k original test records. Abstentions excluded
from score fitting. Weights normalize per query; grade targets are
`[0, .07, .14, .41, .61]`. No ranking, position, TF, or page-body features in
the shallow model. A prior reranker comparison selected the first-wave
pairwise ranker as incumbent; it is deliberately fixed here.

The [13-gate validation grid](validation.json) compared small full,
monotone, count-only and monotone-count regression ensembles. Choose the
fewest retained judged validation rows while retaining >=98% of grade>=2
and >=99% grade4 (tie smaller depth × iterations). The count-only,
64-tree depth-four model retained 86.428% of judged validation rows at
its calibrated cutoff 0.0425347283 (98.047% useful recall, 99.481% grade4).
The portable fitting script reproduced the export byte-for-byte.

A separate 48-query real-index validation replay stratified by language and
query length and cycled query kinds within each stratum. Threshold/size
grids were run on these same requests only. Among count-only cap-32
thresholds preserving at least adaptive's known-useful and known-source-positive
recall@50, with zero empty queries, choose minimum actual OR admissions.
The winner was **0.0375, cap 32**, with exact refinement of any unresolved
formula cells. See [frozen decision](final-selection.json). No test outcomes
entered this cutoff selection.

Validation 48, chosen gate versus scalar adaptive:

| Policy | Admitted / OR | Known useful recall@50 | Known source-positive recall@50 |
|---|---:|---:|---:|
| Fixed OR | 100% | 100% | 100% |
| Scalar adaptive | 17.11% | 98.02% | 100% |
| Count Boolean, 0.0375 | 51.13% | 98.68% | 100% |

The selected cutoff is conservative. Higher trial cutoffs admitted fewer
pages but lost additional known useful and source-positive rows. The weighted
coverage model and word-literal compiler were studied first, and their
reports remain archived; they are not silently mixed into the count-only
model selection.

## Real-index test (476 previously untouched queries)

The first 24 exploratory test queries used for the word-clause prototype were
excluded. On the remaining 476 original test queries (463 source groups),
replay the same 10,031,579-page EN/FR article snapshot, fixed incumbent ranker,
same L1 top-50 budget, and final top-10. Every archived fixed-OR L1 pool matched
exactly. A warm fixed-OR request preceded each query; policy order shuffled
per query. One full-index process, no new labels, no production block directory.
The hybrid's admission decisions on 23,758 archived non-tie candidate rows
agree with the numeric gate on the same shallow features.

| Policy | L1 gate-admitted / OR | Known useful recall@50 | Source-positive recall@50 | Median / p95 warm ms |
|---|---:|---:|---:|---:|
| Fixed OR | 100% | 100% | 100% | 42.3 / 255.9 |
| Scalar adaptive | 21.87% | 98.65% | 99.50% | 38.7 / 225.5 |
| Count Boolean exact, cap 32 | 31.75% | 98.77% | 99.25% | 48.0 / 262.9 |
| Count Boolean bounded upper, cap 8 | 31.81% | 98.77% | 99.25% | 46.4 / 284.6 |

The cap-32 formula is **exact on all 476 queries**, median 3 clauses (mean
3.22, p95 7, maximum 10). Median compilation is 0.028 ms, p95 0.074 ms,
maximum 0.108 ms; **zero scalar refinements** are required. Cap 8 is exact
on 467/476; the other 9 use a conservative upper envelope (not an exact
score guarantee). Neither uses weighted scalar atoms. No empty result
queries in these four arms. The hybrid admitted 430.87M of 1,357.26M
union-matched pages across all queries; adaptive admitted 296.87M. After
the pre-existing lexical score-bound pruning, 30.21M hybrid, 22.84M adaptive,
and 82.38M fixed rows remained. All arms traversed the same 2,235.38M logical
postings; these are **not** claims of posting IO reductions. The optional
block path applies the gate before deep payload decoding and has fixture
equivalence tests only.

Source-positive and useful recall refer to known judged rows in the *frozen
20-article archive pools*, not corpus-wide recall. The hybrid recovered 37
known useful rows that adaptive missed and lost 33 adaptive retained: net
+4/3177; grouped-bootstrap 95% CI for the difference is [-0.68, +1.00]
percentage points. Source-positive net −1/402 (95% CI [-1.03,+0.52] points).
Thus neither difference is established. See [paired diagnostics](quality-diagnostics.json).

### pFound@10 with incomplete labels

Final top-10 numeric judgment coverage: fixed 81.43%, adaptive 79.22%, hybrid
76.80%, bounded-8 76.82%. New entrants and abstentions remain unknown, not
zero-filled. On the 64 fully numeric matched adaptive/hybrid lists, pFound
is 0.8033469 versus 0.8033480; this restricted subset does not establish
population improvement. Across all 476 test queries, sharp consistent-shared-
unknown bounds for hybrid minus adaptive pFound are [-0.02601,+0.03019];
versus fixed OR [-0.01912,+0.02318]. These are deterministic incomplete-label
bounds, not statistical confidence intervals. No proven pFound advantage.

The direct numeric shallow cutoff on 9,352 numeric judged rows of these test
queries retains 90.69%, with 98.77% grade>=2 and 99.10% grade4 recall.

## MonoForest test

The selected count gate's complete polynomial is [here](monoforest.json).
It has 179 positive, 170 negative nonconstant terms plus the bias; independent
and CatBoost-native coefficient parity is in [parity.json](parity.json).
Simply OR'ing largest positive monomials is not the score threshold: the
top-eight OR missed 5,794 of 8,481 score-qualified test judgments (31.68%
threshold recall); top-32 admitted 99.2% of all numeric rows, and top-64
admitted all. Generic omitted-positive-mass guarantee needs 132 terms.
See [score audit](final-score-audit.json). Instead, enumerate feasible
count/title/rarest states for this query and merge exact threshold results
into small Boolean clauses: this preserves cancellation and sums of small
positive terms.

## Verification and deployment

Existing OR/adaptive modes unchanged. Separate opt-in exact-hybrid and
bounded conservative modes use the same article API and inspector.
Tests exhaustively enumerate shallow membership states for signed synthetic
ensembles, nonmonotone count-only models, threshold/equality and OOV cases;
exercise full-list/block real fixture equivalence, phrase filters, exact
refinement, optional model loading, invalid inputs, and inspector rendering.
The full snapshot replay is separately recorded in
[final-test-summary.json](final-test-summary.json) and
[final-test-manifest.json](final-test-manifest.json).

This experiment evaluates Terra's synthetic/LLM-judged relevance, not human
search logs. Candidate pools are incomplete, and fixed source groups and
ranker are essential controls. The exact formula is a score-model guarantee,
not a guarantee of global relevance or full L2 score.

The optional data launcher is `data/article-boolean-v1/run` (in this
sandbox). It verifies its binary/model/index-manifest digests and defaults to
a loopback ephemeral port. The current port-3000 service was **not restarted**
or modified. Existing launcher `data/article-graded-v1/run` remains intact.

### Separate paired latency verification

Replay a stratified 48-query subset of the 476 held-out queries with two warm
repeats in shuffled/reversed policy order, single process, no concurrent
build or model fit. This subset overrepresents longer queries relative to
the overall test and is **not** an additional independent quality benchmark.

| Policy | Median / p95 ms |
|---|---:|
| Fixed OR | 111.2 / 443.0 |
| Scalar adaptive | 91.9 / 401.2 |
| Exact compiled Boolean (cap 32) | 96.6 / 427.9 |
| Bounded Boolean (cap 8) | 113.0 / 430.6 |
| Direct numeric threshold | 176.2 / 591.4 |

Compiled cap-32 matches direct numeric threshold L1 pool order and final
result IDs for **all 48**. Paired per-query median direct/compiled latency
ratio is 1.335× (not a ratio of aggregate medians). The corresponding
compiled/fixed paired median is 1.109×. See
[paired summary](paired-latency-summary.json) and [manifest](paired-latency-manifest.json).
There is real overhead versus adaptive on typical queries, but the formula
is cheaper than repeatedly evaluating a boosted threshold on membership
patterns.

The full-snapshot HTTP smoke compared exact compiled, direct numeric, and
cap-1 exact-refined results for three real queries, including exact hit
scores; all agreed. It also verified the actual inspector compilation stage,
model defaults, and invalid input handling. See [HTTP trace](http-smoke.json).
