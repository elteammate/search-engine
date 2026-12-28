# Graded reranker retraining, 2026-12-27

Completed six CPU CatBoost models, using exactly 78,852 numeric primary training grades
from 4,000 disjoint queries (1,148 training abstentions excluded). No audit
grades, source-positive proxies, validation, or test grades used for fitting.
Same existing 37-feature Rust schema and unchanged quorum. Compared explicit
PairLogit preferences weighted by satisfaction-probability gap and normalized
per query versus RMSE regression of pRel with per-query normalized sample weights.
Three depth/iteration settings (4/96, 6/160, 7/256), lexical blends 0/.03/.10/.30;
validation pFound on common completely judged 20-document pools selected the
best pairwise and regression models, and the overall winner, before test loading.

## Fixed 20-document judged pools

Results on identical 413 validation / 422 test pools. nDCG excludes zero-ideal
pools (411 validation / 420 test). These are conditional on the labeled pool.

| Ranker | Validation pFound | Test pFound | Test nDCG |
|---|---:|---:|---:|
| L1 BM25 | .6950 | .6794 | .7636 |
| Old L2 | .7058 | .7048 | .8094 |
| New regression | .7319 | .7259 | .8606 |
| **New pairwise** | **.7348** | **.7327** | **.8725** |

Winner: depth 7, 256 trees, raw score + .03 * l1_relative, test pFound delta
+.02790 (group bootstrap 95% CI [.02086,.03513]). Both query languages and all
three intent groups improve on these pools. 422,308 explicit unequal-grade
training pairs. See selection.json, results.json, validation-grid.json.

## Original L1 candidate depth (up to 50)

Frozen validation winner applied to archived original candidate list, not
merely the 20 judged docs. Test: 838 newly retrieved top-ten candidate pairs
lack judgments, 94 U, numeric slot coverage 81.36%, vs 98.28% for old L2.
Fully judged common top tens 98/500; paired pFound .76084 -> .78980 there;
not representative of all queries. With shared unknowns assigned consistently,
sharp fixed-list delta bounds over every test query are [+0.01061,+0.08737],
and validation [+0.01242,+0.08308]. These bounds are not confidence intervals
and assume existing numeric grades are correct. The exact full-candidate
pFound remains unknown until labeling new entrants; validation has 801
missing pairs. Preserve test separation; do not use test to tune.

## Deliverables

- [fit_grades.py](../../scripts/article/fit_grades.py), validation-grid.json, selection.json, results.json
- The six native .cbm checkpoints remain in the local experiment archive; models/ and regression/ each contain
  compatible Rust ranker.json, config.json and unchanged quorum.json.
- parity.json: both exports matched native margin predictions on
  10,000 validation rows (maximum error below 2e-15); the actual Rust search CLI
  reproduced archived re-ranked top tens for eight validation queries per model.
- shared-consistent-bounds.json. Reproducible diagnostic scripts and query-level files are in the local experiment archive. No live service replaced; no extra label requests.

CatBoost 1.2.10, NumPy 2.5.4, four CPU threads. The 100k judgment dataset is a
local artifact, not committed to Git. Reproduce in a fresh output directory:

```sh
python scripts/article/fit_grades.py \
  --output /tmp/graded-fit \
  --campaign /hdd/search-engine/terra-label-100k-20261227/evaluation-1798373122 \
  --archive /hdd/search-engine/ranking-scale-20261213/final-retrieval
```

The experiment never mutates the dataset or index. Original run log, native
checkpoints, blinded evidence, receipts and exact diagnostics are preserved in
`/hdd/search-engine/terra-rerank-20261227` and
`/hdd/search-engine/terra-label-100k-20261227` (local only).

## Optional Boolean coverage gate

An independent shallow gate may be loaded from the adjacent `boolean-gate.json`
and `boolean-settings.json`. It does not change the current pairwise L2 ranker
or the scalar adaptive quorum. The two opt-in UI modes compile the shallow
boosted score threshold to a query-specific Boolean formula; the exact mode
refines unresolved cubes. See [method and limitations](../../docs/article-boolean-gate.md)
and [experiment evidence](../article-boolean-gate-v1/README.md).
