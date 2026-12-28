# English and French passage experiment v1

[Interpretation and limitations](../../docs/ranking.md) ·
[Feature dictionary](../../docs/ranking-methods.md) ·
[Replay commands](../../docs/ranking-reproduction.md)

The unit of relevance is an original MIRACL training passage for a question
in its language. This experiment uses a restricted corpus and a grouped
internal holdout. It does not evaluate current articles.

## Provenance

- [freeze.json](freeze.json) pins the model, configuration, source,
  binary, input and calibration hashes plus the comparisons. It records
  code revision `4a3efa7`. The decision manifest and selected models
  were committed at `e18aab0` before the first test scores.
- [models](models) contains the selected numeric models and settings.
  Reproduction regenerates the projections, compressed snapshots and six
  additional ablations. The local `data/ranking-demo-v1` package retains
  the original inputs, complete calibration curve, candidate manifests,
  per-query evidence and timing trials outside Git.
- The evidence archives use one JSON object per question. `runs` holds
  local ordered IDs, scores, a pool digest and the parent run for each
  reranking. `scores` holds per-method metrics. Map local IDs through
  `data/{en,fr}/ids.jsonl` within the package.
- `scripts/rank_report.py` regenerates the tab-separated files below.
  `NA` indicates an inapplicable measure. The script checks that each
  timed first page agrees with its archived offline order and scores.

## Tables

| File | Contents |
| --- | --- |
| [test.tsv](results/test.tsv) | All 43 methods on the 590 questions in the retired test |
| [validation.tsv](results/validation.tsv) | The same comparisons on 609 validation questions |
| [lexical-grid.tsv](results/lexical-grid.tsv) | Staged L1 selection on validation |
| [paired.tsv](results/paired.tsv) | Test deltas A minus B, group intervals, wins, ties and losses. Holm applies to primary macro tests. |
| [length.tsv](results/length.tsv) | Test gate behavior by distinct query word count |
| [known.tsv](results/known.tsv) | Separate synthetic title and shortened-name lookups |
| [latency.tsv](results/latency.tsv) | Client and stage milliseconds per build, language and method on validation |
| [latency-paired.tsv](results/latency-paired.tsv) | Differences of client percentiles with paired intervals. `current` means final, `old` means the pre-optimization build. |
| [deadlines-validation.tsv](results/deadlines-validation.tsv) | Retrospective common client deadlines. `timed_ndcg10` assigns zero to late responses. |

`macro` averages the two language means. `both` in timing tables pools
equal sample counts. `shortfall` and `empty` are query fractions.
`admitted` is the count before lexical ordering. `gained` and `lost`
count judged positives relative to the corresponding lexical top 100.
`dense_only`, `lexical_only` and `shared` count known positives in the
consumed source prefixes. `duplicates` counts repeated source contributions.
The raw union spends 100 reads including duplicates. The refilled union
spends up to 100 distinct candidates.

`l2_full` uses only the learned margin. `blend_full` adds 0.2 times the
margin to the within-pool relative lexical score. `gate_budget` targets
the fixed half rule's mean admissions on validation. `gate_recall` targets
its recall. `gate_exact` enforces its per-query count. `gate_union_blend`
is the complete learned gate, lexical, dense, fusion and reranking path.
`blend` and `l2` in the timing files abbreviate the full variants.
