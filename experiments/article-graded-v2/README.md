# Graded reranking, second labeling wave (2026-12-28)

Retrained both CatBoost objectives from scratch on the verified combined campaigns:
180,000 train, 10,000 original validation, 10,000 original test query/article pairs.
Training uses 177,508 numerical grades (2,492 abstentions removed; 8,999 of 9,000
query groups have numerical rows) and exactly 957,777 unequal-grade comparisons.
The previous campaign used 78,852 numeric grades and 422,308 comparisons, so
this is approximately 2.25x numerical rows and 2.27x pairwise supervision.
No audit grades or holdout grades enter model fitting. Training-only new queries
are disjoint from the earlier train and holdout groups. No new judgment calls.

Same 37-feature Rust schema, unchanged quorum and 50-document L1 budget, seed,
learning rate, weights, and three settings (depth/iterations 4/96, 6/160,
7/256) for both regression and PairLogit. Four lexical score blends per fit.
PairLogit uses explicit pRel-gap weighted unequal pairs normalized per query;
regression uses pRel targets and per-query normalized sample weights.
Selection by validation pFound on 413 completely judged 20-document pools,
recorded to selection.json before test loading. Both new winners use depth 7,
256 trees, zero lexical blend. The validation-preferred model is wave2 pairwise
by a tiny margin, not evidence of a robust increase. The live incumbent is
wave1 pairwise with a .03 lexical blend. No live or repository changes.

## Fixed judged 20-document pools

| Model | Validation pFound@10 (413) | Test pFound@10 (422) | Test nDCG@10 |
|---|---:|---:|---:|
| L1 score | .69501 | .67943 | .76359 |
| Old proxy L2 | .70581 | .70478 | .80939 |
| Wave1 regression | .73193 | .72588 | .86056 |
| Wave1 pairwise (incumbent) | .73483 | .73268 | .87253 |
| Wave2 regression | .73360 | .72919 | .86701 |
| Wave2 pairwise (validation winner) | .73536 | .73152 | .87264 |

Test pairwise delta versus wave1 pairwise = -.00117, group bootstrap 95%
interval [-.00381,+.00139]. Regression improves over wave1 regression by
+.00330, interval [+.00098,+.00587], but remains below pairwise. There is no
convincing improvement in the best ranker. These metrics are conditional on
the original 20 judged candidates; nDCG excludes zero-ideal pools.
The new candidate pool and query mix changed along with training quantity
(wave2 has heavier alias sampling and fewer topical queries), so this is not
an isolated dataset-size ablation or evidence of saturation in all domains.

## Full archived L1 top 50

Fixed lists, all 500 original held-out test queries. Wave2 pairwise top ten
has 810 missing labels and 91 U (81.98% numeric slot coverage vs old pairwise's
81.36%). Pairwise models share 77 wholly judged top tens, old .79015 vs new
.79023; that subset is not representative. Across all 500 the sharp pFound
delta bounds relative to the wave1 incumbent are [-.03283,+.02967]; the
bounds relative to the old proxy L2 are [+.01109,+.08417]. Relative to
wave1 regression, wave2 regression bounds are [-.02260,+.03722].
Bounds consistently assign each shared unknown document's relevance across
the two lists; they are deterministic, not confidence intervals. Exact
full-candidate pFound is unknown without new labels. No additional labeling.

## Reproducibility

- Combined data: the locally available, verified dataset is not stored in Git. Its
  provenance and SHA-256 are recorded in campaign-wave-source-manifest.json.
- Source: train.py, verify.py, bounds.py, compare_full.py. Existing
  model export used unchanged from /work/search-engine/scripts/ranking/trees.py.
  CatBoost 1.2.10, NumPy 2.5.4, Python 3.14.6; 4 CPU threads, no model API calls.
- Six native .cbm checkpoints and query-level outputs remain in the local
  experiment archive, not Git. Compact validation-grid.json, selection.json,
  results.json, additional-comparisons.json and bounds reports are tracked.
- models/ and regression/: exported ranker.json, config.json, quorum.json and label.txt.
  Rust predict parity measured 10,000 validation rows per model (max errors
  2.665e-15 and 2.220e-16); eight actual search CLI queries per model exactly
  reproduced the expected top tens on the original bilingual full index.
  See parity.json. The installed model was not modified.
- Training and verification ended with exit 0 at 01:20:13 UTC, about 153 s
  after launch. All-model full50 diagnostic finished with exit 0 at 01:20:42.
  Main report references allmodels-full50-summary.json for fully matched
  pair-specific subsets; results.json's matched counts are three-way.

Recommendation: retain wave1 as live default until stronger evidence warrants
replacement; keep both wave2 candidate models for follow-up testing. The
wave2 pairwise model won validation, but its advantage and test loss are too
small to establish practical improvement, and full50 missing-label bounds
are inconclusive versus the incumbent.

### Try a frozen model without changing the default

From the repository root, pass either this experiment's `models` (pairwise)
or `regression` directory to the existing CLI:

```sh
printf '%s\n' '{"query":"Paris","ranking":"learned","limit":10}' |
  ./data/article-graded-v1/release/article search \
    /hdd/search-engine/ranking-scale-20261213/articles-v2 \
    --model experiments/article-graded-v2/models
```

The previous default launcher and live service are not changed. For an
independent browser session (local, ephemeral port) on the same prepared
snapshot, run:

```sh
SEARCH_ADDR=127.0.0.1:0 TOKIO_WORKER_THREADS=2 MALLOC_ARENA_MAX=2 \
  ./data/article-graded-v1/release/web-ui --articles \
    /hdd/search-engine/ranking-scale-20261213/articles-v2 \
    --model experiments/article-graded-v2/models
```

### Repeat the fit and diagnostics

The portable command below assumes the verified campaigns, original candidate
archives, wave1 native checkpoints and compatible Python environment exist
locally. The CLI takes path arguments; these paths illustrate the sandbox
layout. This never overwrites a nonempty training output directory.

```sh
E=experiments/article-graded-v2
OUT=/tmp/graded-wave2-fit
CAMPAIGN=/hdd/search-engine/terra-label-100k-wave2-20261227/evaluation-1798416997
ARCHIVE=/hdd/search-engine/ranking-scale-20261213/final-retrieval
PREVIOUS=/hdd/search-engine/terra-rerank-20261227
python "$E/train.py" --output "$OUT" --campaign "$CAMPAIGN" \
  --archive "$ARCHIVE" --previous-run "$PREVIOUS"
python "$E/verify.py" --output "$OUT" --campaign "$CAMPAIGN" \
  --archive "$ARCHIVE" --previous-run "$PREVIOUS" \
  --binary ./data/article-graded-v1/release/article \
  --index /hdd/search-engine/ranking-scale-20261213/articles-v2
python "$E/bounds.py" --output "$OUT" --campaign "$CAMPAIGN" \
  --archive "$ARCHIVE" --previous-run "$PREVIOUS"
python "$E/compare_full.py" --output "$OUT" --campaign "$CAMPAIGN" \
  --archive "$ARCHIVE" --previous-run "$PREVIOUS"
```

Original outputs and exact execution logs are in
`/hdd/search-engine/terra-rerank-wave2-20261228`.
