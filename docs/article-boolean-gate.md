# Boolean coverage-score gate (opt-in)

The original learned article quorum predicts one number **from the query alone**:
a minimum number of distinct analyzed words. It cannot distinguish a title hit or
a rare-word hit from a common-word hit when the total count is the same. The new
gate is separate from the full 37-feature L2 reranker. It uses query constants and
per-article shallow membership, available from the inverted index before
lexical scoring. The existing OR and scalar adaptive policies are unchanged.

## Why not OR the largest MonoForest coefficients?

[Kuralenok, Ershov and Labutin, *MonoForest framework for tree ensemble analysis*,
NeurIPS 2019](https://proceedings.neurips.cc/paper/2019/file/1b9a80606d74d3da6db2f1274557e644-Paper.pdf)
describe transforming a tree ensemble into a polynomial of Boolean split
conditions. For the numeric model, write

```
S(x) = b + Σ_M c_M ∧(x_i > θ_i, for every split in M).
```

The coefficients can have either sign. OR of the largest positive monomials is
neither necessary nor sufficient for `S(x) ≥ τ`: smaller monomials can add up
to a qualifying score, and negative monomials can cancel a large positive.
OR-ing a selected set of positive monomials is a **necessary** condition only
if the intercept plus *all omitted positive weights* is strictly below τ
(a conservative bound that ignores negative terms and correlations).
This can need many terms, and then admits nearly everything.

The selected count gate has 350 nonzero polynomial terms including its bias
(179 positive nonconstant, 170 negative nonconstant); CatBoost-native
MonoForest and independent subset-inversion coefficient checks agree to
2.1e-17, and predictions agree to 1.7e-16. At threshold 0.0375 the top-eight
positive monomial OR retained only 31.68% of score-qualified judged test
rows; the top 32 retained 99.2% of *all* rows including below-threshold ones.
Top 64 admitted all 9,352 numeric rows. The generic omitted-positive
guarantee requires 132 of 179 terms, not a handful. These are offline
measurements on the 476 test queries not used in the first pilot, not
measurements of index work.

A more useful related retrieval primitive is the weighted AND threshold
(WAND), introduced by [Broder et al., CIKM 2003](https://doi.org/10.1145/956863.956944).
Here it motivates threshold predicates over postings; this implementation
does not claim document-at-a-time WAND skipping.

## The selected exact Boolean program

A small CatBoost ensemble is trained on the 177,508 numeric training judgments
from the combined 180k-row train split. It predicts the pFound grade weight
as a regression score, not a calibrated probability. The final selected
model has 64 depth-four symmetric trees; the validation-winning count-only
feature subset is:

* query distinct-word count, total IDF and maximum IDF (constants for a query);
* document matched-word count and fraction;
* whether any maximum-IDF query term is matched;
* number of query words present in the document's title.

No rank, TF, stored positions, body-only presence, document text, future pool
statistics, or label enters the gate. The rarest atom is the OR of terms tied
for maximum query IDF; OOV words still count in query statistics but cannot
satisfy a posting predicate.

For a fixed query let `k` be the matched count, `t` the title count with
`0 ≤ t ≤ k`, and `r` whether a rarest query term matched. Every score
input is determined by the feasible triple `(k,t,r)`. The compiler:

1. Specializes the boosted model to this query.
2. Enumerates only feasible triples in the lexical OR set, evaluates the
   **actual** numeric model, and accepts exactly those with score ≥ threshold.
   At 24 words there are at most 648 triples, not 3^24 field assignments.
3. Combines consecutive accepted title counts and coalesces matching
   intervals across matched-word counts and both rarest states.
4. Produces an OR of conjunctions of match-count/title-count/rarest predicates.
   Count cutoffs are evaluated 64 documents at a time using posting bitsets
   and a k-of-n bitset DP. The model is not evaluated per candidate.

Because this is a direct threshold test, it holds with negative interactions
and nonmonotone trees. Explicit threshold ties use the same f64 comparison
as the numeric Rust model.

### Bounded formula or exact refinement

The request accepts `gate_threshold` (finite f64) and `gate_clauses`
(1–128). Default threshold 0.0375, cap 32. If a full exact formula exceeds the
cap, the general compiler partitions the space into intervals using native
numeric split conditions. Compatibility with tree leaves gives a conservative
upper and lower score bound; correlations are relaxed rather than guessed.
It discards only proven negatives, certifies only proven positives, and
retains unresolved cubes in the conservative upper envelope. Compiler work
and tree shape are independently bounded.

Two opt-in policies appear in the UI:

* **Boolean score gate (exact)** (`boolean_native_hybrid`): accept certified
  positives, reject proven negatives, and check the numeric shallow model
  only for unresolved candidates. Exact score cutoff even if the formula
  cannot fit the cap. The inspector reports how many rows needed refinement.
* **Boolean score gate (bounded)** (`boolean_native`): bounded conservative
  Boolean formula only; unresolved cubes are included, so this may admit
  below-threshold rows but never excludes a row satisfying the shallow score.

Offline API also supports `boolean_exact` (direct, cached numeric evaluation
of every match), `boolean_native_strict` (certified cubes only; can lose
score-qualified candidates), and the initial word-literal research modes
`boolean` / `boolean_strict`. These strict/research modes are not UI options.

The weighted-coverage model used during development is retained separately in
`experiments/article-boolean-gate-v1/weighted-alternative/`. Its native weighted
IDF threshold atoms compile to exact minimal positive-subset DNF when compact
(the weighted subclauses have their own cap); complex predicates use a bounded
lazy exact weighted-sum fallback. It is **not** the installed count-only model.

The guarantee is about the **shallow coverage model threshold**, not relevance,
not the entire full L2 ensemble, and not preservation of all final top-k
results. A changed L1 candidate pool changes L2 input features as well. An
exact threshold can legitimately produce no results for a very high cutoff.

## Search path and request

The existing ranker model directory may contain `boolean-gate.json` and
`boolean-settings.json`; both are optional as a pair. Without them the
legacy behavior is unchanged. The model loading checks the feature schema and
bounds gate tree count and depth. The model is separate from `ranker.json` and
`quorum.json`, which remain the incumbent.

Example:

```json
{"query":"Tour Eiffel","ranking":"learned","limit":10,"quorum":"boolean_native_hybrid","gate_threshold":0.0375,"gate_clauses":32}
```

This goes through the existing article search and inspect endpoints/CLI.
The inspector reports actual OR clause tests, certificate state, formula cap,
weighted fallback and refinement counts, compilation time, and before/after
union admission. Query words and IDF are visible in the same trace.

With full posting lists, membership is accumulated during the existing
ordered scan; formula admission happens before BM25/early-position scoring.
The ungated scan is separately specialized and does not construct membership
matrices. In the optional block index, the formula is evaluated on shallow
membership/title masks before deep coordinate payload reads. The full production
snapshot used in the replay has **no block directory enabled**; the replay
therefore measures scoring admission and latency, not reduced postings read.
Full-list and block paths agree on real fixture results.

## Reproduce

Use `scripts/article/fit_boolean_gate.py` with the verified combined campaign
evaluation directory. It compares 13 compact variants on training and validation
only; the validation-winning count-only model export is deterministic. Real-index
validation selected a slightly more conservative installed threshold than the
calibrated judged-label cutoff (0.042534728323656554). The replay protocol,
selection, test score audit, MonoForest polynomial/parity, and compact result
summaries are under `experiments/article-boolean-gate-v1/`.

```sh
python scripts/article/fit_boolean_gate.py \
  --campaign /path/to/verified-wave2-evaluation \
  --output /path/to/new-gate-files --threshold .0375 --clauses 32
```

Copy just the exported `boolean-gate.json` and `boolean-settings.json` beside
the incumbent article model files to enable the feature. The ranker and
scalar gate are unchanged. Default routing stays OR. No deployed service is
restarted by building or fitting this experiment.

### What the inspector actually showed

On the full EN/FR snapshot, the query `Tour Eiffel` has 630,585 distinct
union-matched pages. The rarest query term is `eiffel`. The installed
gate at threshold 0.0375 generated the following two certified clauses:

```
(k ≤ 1 AND t = 0 AND eiffel matched)
OR
(k ≥ 2 AND eiffel matched)
```

Exactly 9,313 pages met that score cutoff. Unlike a scalar minimum,
two single-word matches are treated differently, and title membership
also changes the decision. This unconstrained learned gate is not
monotonic: the title-only rare-word case is not certified here. That is a
learned-model limitation, not an index bug, and a reason to keep the gate
opt-in. With clause cap 1, the hybrid still returns the same exact search
result by refining the unresolved matches. On `pain` the formula is
simply the OR of matches (no filtering). On a longer weather-origin query
the exact formula has 9 clauses and cap 1 needs much more refinement.
These are actual same-execution HTTP inspector traces, including compilation
stage, before/after counts, and exact fallback, in
[http-smoke.json](../experiments/article-boolean-gate-v1/http-smoke.json).

To reproduce the untouched-test replay using the same archived full L1 pools:

```sh
python scripts/article/replay_boolean_gate.py test /path/to/new-replay \
  --data /path/to/combined-labels.jsonl --archive /path/to/final-retrieval \
  --index /path/to/articles-v2 --article /path/to/release/article \
  --model-dir experiments/article-graded-v1/models \
  --policies experiments/article-boolean-gate-v1/policies-final-test.json \
  --exclude-selection experiments/article-boolean-gate-v1/word-clause-pilot-manifest.json \
  --stratum-size 9999
python scripts/article/summarize_boolean_gate.py /path/to/new-replay /path/to/combined-labels.jsonl
python scripts/article/boolean_gate_diagnostics.py /path/to/new-replay /path/to/combined-labels.jsonl
```

The raw replay and exact input artifacts remain outside Git; the compact
result summaries and reproducible scripts are tracked.
