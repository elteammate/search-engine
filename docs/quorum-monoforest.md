# What sets the minimum number of matching words?

The published article gate usually admits any matching word. It chose
one on 1,930 of 3,222 grouped validation queries, including **every**
one- and two-word query. Among 3,310 observed targets, 15 matched at
least one word but fell short of the minimum. Seven were in the original
any-word top 50. This is a reason to examine how the gate handles variants
of names and long questions. A wrong gate decision removes the target
before L2 has a chance to score it.

This is an **offline diagnostic** of the full 10,031,579-page EN+FR
snapshot at `f5d8f2d`. The subject is `fit/gate-mean.cbm`, the
13-input query regressor exported to `model/quorum.json`. Each query
gets **one integer** for both editions. A page passes if the count of
distinct requested terms anywhere in its title or body meets it. The
article reranker and the earlier passage experiment play no part here.

[Protocol](../experiments/quorum/protocol.md) ·
[Results and examples](../experiments/quorum/validation.json) ·
[Data, grouping and label provenance](article-methods.md)

For a fast check using just the checkout and standard Python, run
`python3 scripts/quorum/cases.py`. This expands the checked-in
[tree export](../experiments/article-v2/models/quorum.json) and
replays the [12 worked inputs](../experiments/quorum/vectors.json).
It verifies the raw values, active counts and rounded minima. The
outcome column comes from the full-index checks below. To also
evaluate the original leaf arrays directly, run
`python3 scripts/test_quorum.py`.

## Check the polynomial before reading it

The regressor was fit to the smallest matched fraction among a query's
observed positive pages. It has 128 numeric symmetric trees of depth
at most five. [The converter](../scripts/quorum/polynomial.py) uses
CatBoost 1.2.10 `monoforest.to_polynom` and independently computes the
[MonoForest representation of Kuralenok, Ershov and Labutin (2019)](https://proceedings.neurips.cc/paper_files/paper/2019/file/1b9a80606d74d3da6db2f1274557e644-Paper.pdf)
from the Rust tree export.

For each split bit, subtract the leaf value with that bit clear from
the corresponding value with the bit set. Iterate over all bits, least
significant split first. The result at each subset is its indicator
product coefficient. Within a product only the largest strict lower
bound on each feature matters. Combine equal products across trees,
multiply by the scale, add the bias once to the constant. The independent
calculation uses exact rational arithmetic on the exported binary floats
until the final double conversion.

* All coefficients agreed to within 6.67 × 10⁻¹⁶. Native output had
  2,417 distinct products including 30 exact zeros. The intercept is
  0.9272537833926175. There are 206, 863, 888, 375 and 54 nonconstant
  products of degrees one through five. None of the nonzero terms was
  trimmed for the explanation. Of those, 290 never fire on validation.
* For the 3,222 real vectors, the greatest absolute discrepancy between
  the native polynomial sum and either CatBoost's raw margin or the
  published Rust `article predict` output was 1.56 × 10⁻¹⁵ or less.
  Direct CatBoost versus Rust differed by at most 1.12 × 10⁻¹⁶. All
  query features and split thresholds use float32. Accumulation,
  calibration and the following transform use float64.

```text
raw = intercept + sum of the coefficients of satisfied products
n = number of distinct analyzed words
z = (raw + (-0.32999999999999996)) * n
minimum = clamp(floor(z + 0.5), 1, n)
```

There is no sigmoid. Repeated tokens affect some inputs but do not
increase `n`. The polynomial, native and Rust minima agreed on every
query. They matched the saved adaptive minima and the number admitted
from each complete overlap histogram. Thus the same predicate applies
to all 5,821,096,044 query–page overlaps. This last comparison uses
counts, without fetching billions of pages individually.

[Boundary checks](../scripts/quorum/verify.py) used the previous, equal
and next representable float32 at all 212 split thresholds. The 636
vectors had zero minimum discrepancies. Equality stayed on the lower
branch for every split. All 212 upper steps changed the raw output.
These synthetic probes hold the external word count fixed. Temporary
constant gates with the published offset also passed 98 requests through
the unmodified `article search` on the 60k pilot. These included four
exact internal half ties (2, 4, 8, 16 words) rounded upwards, both sides
of each tie and seven forced clips at each extreme. On validation 30 of
2,401 multiword queries were within .01 word of a decision change. The
closest gap was .000705 word. Algebraic equivalence does not guarantee
bitwise equality at an arbitrary new near-tie input.

## Which conditions move the prediction?

Each row below contributes its signed coefficient to `raw` when **all**
comparisons hold and zero otherwise. Its contribution to `z` before
rounding is `n` times that coefficient. The mean includes zeros. Support
counts both queries and connected groups with at least one activation.
The last column removes just this product with no recalibration and counts
different integer minima. These sensitivities overlap.

Use `L` for language confidence, `F` for the sum of document-frequency
fractions, `I` for summed IDF and `C` for mean Unicode character count
per distinct word. For `L`, take the log ratio of EN and FR per-edition
prevalence with 12/N added to both, clamp to [−4,4] per word, then take the
absolute mean. High values can point to either edition. For `I`, IDF is
`ln((N+1)/(df+0.5))`. All four aggregate distinct words. Borders shown
below are shortened. The JSON records float32-roundtrippable values.

| Strict condition | Queries / groups | Active | Mean | Changed minima |
|---|---:|---:|---:|---:|
| L > 2.18255 | 943 / 829 | −.111529 | −.032642 | 244 |
| F > .000002941 and L > 2.18255 | 943 / 829 | +.109080 | +.031925 | 220 |
| L > .052547 | 3,167 / 2,566 | +.026783 | +.026326 | 231 |
| C > 2.55 and L > .553726 | 2,618 / 2,167 | +.024055 | +.019545 | 187 |
| I > 6.66256 and L > .052547 | 2,905 / 2,375 | −.023429 | −.021124 | 104 |
| I > 6.66256 and F > .00139041 and L > .052547 | 2,119 / 1,786 | +.026694 | +.017556 | 230 |

The first two terms fire on exactly the same validation queries. Together
they move the predicted fraction by just −.00245 when active. Reading
only the first would overstate the effect. The last two similarly change
the net sign for queries with more common words. Other active products
still contribute. The report shows the two largest absolute means of
each sign for degrees one to three with at least 100 supporting groups.

**Feature-level attribution is a different statistic.** For equation 8
in the paper we estimate the expectation on validation and credit a
product's entire signed mean to *each* participating feature. For example,
`F` gets +.05674, `C` +.03255, minimum IDF +.02822, `I` −.01891 and
`L` −.00109. Cancellation can hide large local effects. Interactions
count towards multiple features. These figures neither sum to the margin
nor estimate the causal effect of changing a word.

## Which targets are lost?

Validation contains 2,603 connected groups held out of fitting. The original
calibration used validation. This audit describes that operating point.
It makes no new use of the frozen test set. Alias targets are link proxies
and title controls are easy self-lookups. Topical targets have surviving
positive MIRACL passage evidence on the mapped page. Those are incomplete
passage judgments. No passage negative is projected to a page.

The table counts **targets** in the last four columns. `Minimum` is the
query mean. Recall averages the fraction of known targets admitted within
each query, including zero-overlap misses. The cap is the published
early-position lexical top 50 **after** the adaptive gate, before L2.

| Slice | Queries | Minimum | Admission recall | No overlap | Gate rejects | Outside 50 | Inside 50 |
|---|---:|---:|---:|---:|---:|---:|---:|
| All | 3,222 | 1.685 | .97595 | 65 | 15 | 654 | 2,576 |
| EN | 1,642 | 1.713 | .9812 | 25 | 7 | 349 | 1,316 |
| FR | 1,580 | 1.656 | .9705 | 40 | 8 | 305 | 1,260 |
| 1 word | 821 | 1.000 | .9367 | 52 | 0 | 180 | 589 |
| 2 words | 1,098 | 1.000 | .9936 | 7 | 0 | 191 | 900 |
| 3–5 words | 1,033 | 2.357 | .9845 | 6 | 10 | 149 | 889 |
| 6–24 words | 270 | 3.985 | .9907 | 0 | 5 | 134 | 198 |
| Alias | 2,403 | 1.418 | .9700 | 64 | 8 | 494 | 1,837 |
| Topical | 248 | 3.706 | .9778 | 1 | 7 | 160 | 168 |
| Title | 571 | 1.932 | 1.0000 | 0 | 0 | 0 | 571 |

The machine-readable report includes language × length and language ×
task, counts of independent groups, complete minimum histograms, and the
differences from half match. A target omitted by both the adaptive pool
and the any-word pool may still be a genuine gate reject. It just would
not have been recovered by reverting to the any-word pool alone.

### Replayed examples

For these queries the published CLI fetched the original target's title
and body, reanalyzed them and checked the overlap against the stored
probes. It also reproduced the saved ordered adaptive hits and scores.
The JSON includes all 12 examples, revisions, matched words, four largest
active terms and the remaining sum. Selection favors distinct groups and
boundary or failure cases. Ranks are one-based.

| Query and target | z | Matches / minimum | Outcome |
|---|---:|---:|---|
| Winterport, Massachusetts/New Ireland → EN 46954806, Winterport, Maine | 2.641013 | 2 / 3 | Only `winterport` and `new`. Rejected despite any-word rank 1 |
| When did the Nuremberg trials take place? → EN 16606146, Nuremberg Trials bibliography | 3.875644 | 3 / 4 | Rejected despite any-word rank 4 |
| Combien de provinces y a-t-il en Espagne? → FR 1766497, Démographie des provinces en Espagne | 4.873414 | 4 / 5 | Rejected despite any-word rank 3 |
| Version large du SXGA+ → FR 815508, Wide Super Extended Graphics Array+ | 2.506187 | 2 / 3 | Just over the boundary. Rejected despite any-word rank 4 |
| renouvellement voie et ballast → FR 4005270, Renouvellement Voie Ballast | 2.500705 | 4 / 3 | Rank 1 |
| When was Stockholm founded? → EN 25611, Riddarfjärden | 2.499210 | 3 / 2 | Admitted, outside 50 |
| How many people attended the Really Achieving Your Childhood Dreams lecture given by Randy Pausch? → EN 13004078, Randy Pausch | 8.374363 | 13 / 8 | Highest minimum, rank 2 |
| Quels sont les traits d’une personne autistique? → FR 7751434, Fonctionnement de la mémoire de travail dans l'autisme | 2.251593 | 5 / 2 | Low fraction for seven words, rank 32 |
| Canterbury's → EN 3988621, Canterbury cricket team | .600190 | 0 / 1 | No overlap even with any-word search |
| Euro espoirs → FR 567201, Championnat d'Europe de football espoirs | 1.281379 | 1 / 1 | Admitted, outside 50 |

### How two inputs can land on opposite sides of a threshold

The [small replay](../scripts/quorum/cases.py) subtracts two predictions.
Shared active products and the intercept cancel. Sum the coefficients
for products active only on the first query, and the negated coefficients
for those active only on the second. The two signed columns below group
these differences by sign. They are changes in raw predicted fraction,
before the common offset and each query's own word count.

| First minus second | Switched products | Positive | Negative | Net |
|---|---:|---:|---:|---:|
| Randy Pausch question minus French traits question | 362 | +1.482303 | −1.245668 | +.236635 |
| French ballast query minus Stockholm question | 294 | +1.356663 | −1.356290 | +.000374 |

The first pair differs in both raw score and length. The 15-word
question has a calibrated fraction of .558291. The seven-word question
has .321656. For the second pair both lengths are four. The raw values
are .955176 and .954803, just above and below the .955 threshold for
requiring three words. In this case the large positive and negative
sums leave only .00149 of a word between the predictions. The two
queries differ in multiple features. This decomposition does not
isolate a language effect.

### Would easing the gate recover a rejected page?

The [rejection replay](../experiments/quorum/rejections.json) checks
all 15 nonzero-overlap losses, from 15 distinct validation groups.
The published binary retrieved and analyzed each target revision and
replayed each adaptive query. We then issued 41 distinct fixed-minimum
requests across those queries, keeping the early-position scoring and
top 50 fixed. We tested the predicted integer, one less, the target's
actual overlap and one. Some settings coincide. The predicted integer
reproduced every adaptive pool and score. Every admission count matched
the stored histogram.

Reducing the minimum by one returned **seven** targets. These were the
same seven present under any-word admission. For example, on
“Quelle entreprise George Soros possède-t-il?” the French article
*Soros Fund Management* matches three words. At four it was ineligible,
at three it ranked 11th, and at one it ranked 14th. The other eight
missed the top 50 even with the minimum set to their exact overlap.
For “Coupe du Sultan Qaboos”, the page *Coupe d'Oman de football*
matched only one word. Both three and two excluded it. At one, the
lexical cap removed it. The query-specific overlap control uses
hindsight about a known target. It is useful for attributing loss and
is unavailable for a new query.

### A decision with a small margin

For **Version large du SXGA+** the French target contains `large` and
`sxga`. The gate asks for three distinct words. With four requested
words the change from two to three occurs at a raw prediction of about
.955. The four largest active products illustrate why cancellations
matter. As above, `I` is the sum of IDFs and `F` the sum of DF fractions.

| Condition | Queries / groups | This query | Validation mean |
|---|---:|---:|---:|
| I > 14.5641212 and F > .000002940714 | 928 / 827 | +.064836 | +.018674 |
| I > 14.5641212 | 940 / 837 | −.063374 | −.018489 |
| I > 15.2045107 and F > .000002940714 | 838 / 753 | +.049132 | +.012779 |
| I > 15.2045107 | 847 / 761 | −.045133 | −.011865 |

Using the unrounded coefficients, these four add **+.005462**. The
other 289 active products add +.023831. Together with the .927254
intercept that gives .956547, or 2.506187 words after calibration.
Omitting just these four with everything else fixed gives 2.484340 and
the page would pass. This calculation describes one prediction. Changing
the query itself could change many other products and the overlap.

## Reproduce locally

Run at the repository root with the **numeric environment only** from
[the article replay instructions](article-reproduction.md#preparing-a-fresh-replay).
It sets `PY`, the cached Python path and the thread limits. Use the
existing full snapshot, pilot, native gate, train/validation pools and
published binary. No rebuild, fitting or HTTP service is needed.

```bash
set -euo pipefail
H=/hdd/search-engine/ranking-scale-20261213
B=data/article-demo-v2/release/article
REPLAY_HOME=${REPLAY_HOME:-/hdd/search-engine}
df -h "$REPLAY_HOME" /tmp .
D=$(mktemp -d "$REPLAY_HOME/diagnostics-XXXXXXXX")
python3 scripts/test_quorum.py
python3 scripts/article/measure.py --memory-mib 3800 --cpu-seconds 900 \
  "$PY" scripts/quorum/explain.py "$H" "$B" "$D/verified" --all-rejections
cmp "$D/verified/validation.json" experiments/quorum/validation.json
cmp "$D/verified/rejections.json" experiments/quorum/rejections.json
cmp "$D/verified/vectors.json" experiments/quorum/vectors.json
sha256sum "$D"/verified/*.json
```

The full replay including the portable vectors is in
`$H/followup-81PP5W1h/gate-examples`. It took 23.38 s and reached
2,003,924 KiB peak RSS. Its rejection table agreed with the earlier
`reject-proof` run. All three runs including the first representative
run in `verified` produced byte-identical coefficient, support and
validation files. The complete
coefficient file `polynomial.json` has
SHA-256 `9187e18dd8b3bfb684c4c79f1063cc0ab226905b32062341c06fddc23a9b0f5b`.
The per-term report `support.json` has
`667fba094ce7727b31a0e3eee9ddcb38d8e6017ac643b63c8d4be46b18411247`.
The [loader](../scripts/quorum/gate.py) checks the existing binary,
snapshot manifest, selected model, panel and feature hashes. It accepts
only train and validation. Files open exclusively to avoid replacing
earlier results.

## Separate pruning experiment

**Keep the tree predictor.** The question here is whether we can use
fewer monomials at similar work. The prespecified half-size polynomial
lost one more known target, and direct polynomial evaluation was slower
than the deployed compact symmetric trees. No pruned gate was published.

Following section 5 of the [paper](https://proceedings.neurips.cc/paper_files/paper/2019/file/1b9a80606d74d3da6db2f1274557e644-Paper.pdf),
[the reduction script](../scripts/quorum/prune.py) orders nonzero products
by squared coefficient times firing rate on **15,189 training queries**.
Equal values use the canonical split tuple. Keep the intercept and round
prefix sizes up. No refitting. For each prefix also find the closest
mean admitted count to the original by binary search over a scalar
offset in [−1,1]. Pick the nearer side of the discrete step and move to
the interior of that interval of unchanged decisions. The only validation
inputs for this calibration are the margins, word counts and complete
overlap histograms. Labels do not select the prefix or the offset.

[All slices and paired intervals](../experiments/quorum/comparison.json) ·
[Timing results](../experiments/quorum/cost.json)

| Products kept | Offset | Raised / lowered minima | Lost / recovered targets | Pages admitted per query | Admission recall |
|---|---:|---:|---:|---:|---:|
| Tree or 2,386 | −.330000 | 0 / 0 | 0 / 0 | 417,428.6 | .975947 |
| 1,790 | −.330000 | 7 / 8 | 0 / 1 | 419,710.4 | .976257 |
| 1,790 matched | −.328503 | 15 / 4 | 0 / 0 | 417,444.1 | .975947 |
| 1,193 | −.330000 | 28 / 33 | 1 / 1 | 427,974.3 | .976102 |
| 1,193 matched | −.321579 | 50 / 13 | 1 / 0 | 417,469.8 | .975791 |
| 597 | −.330000 | 121 / 37 | 4 / 1 | 406,267.1 | .975403 |
| 597 matched | −.337957 | 108 / 70 | 4 / 1 | 417,437.4 | .975403 |

Every query carries equal weight here. The matched half changed 63
minima and added 23,970,149 admissions on some requests while saving
23,837,377 on others. The mean work difference was +41.21 pages
(+.0099%, paired 95% interval −5,334 to +6,086). The corresponding
recall difference was −.000155 [−.000470, 0]. Different denominators
within a query explain why gaining one target and losing another need
not cancel. A single additional lost positive is weak evidence.

For the original **equal-weight average over the four language ×
alias/topical cells**, matched half versus tree gives .973121 versus
.974268 recall, difference −.001147 [−.003827, 0]. Those cells average
700,770 versus 707,355 admissions. Matching the actual query mix does not
match each cell. All reported intervals resample paired connected groups
10,000 times with seed 4123, conditional on the observed labels, fitted
predictors and offsets. They do not account for calibration uncertainty,
missing evidence or model selection.

### Actual cost

[The release-mode Rust example](../crates/engine/examples/quorum_cost.rs)
validated all three sets of minima and replayed real full-index retrieval
for the original tree and the preselected matched half. Every measured
admission count matched the histogram. All original result lists and the
unchanged-minimum replays matched saved ordered IDs and score bits.

| Predictor | Gate alone, µs | Warm gate + lexical search p50 / p95, ms |
|---|---:|---:|
| Published trees | .630 | 8.036 / 168.346 |
| Full polynomial | 4.635 | — |
| Half, work matched | 2.819 | 8.093 / 167.422 |

Gate time is the median of 15 whole-validation per-call averages with
rotating order. The polynomial simply tests each conjunction and sums
active weights. Different implementations could have different costs.
The retrieval timer includes the gate operating on the same cached
13 inputs, then the actual query lookup, original posting traversal,
early-position scoring, heap and 50-result construction. It excludes
computing those cached features, L2 and HTTP. No cached result pages.
Each query had a warm-up and two timed passes per arm in alternating
ABBA/BAAB order. Use the per-query median, then nearest-rank
percentiles. Half minus tree gave +.057 ms [−.217, +.160] at p50 and
−.924 ms [−5.515, +3.962] at p95. Both intervals include zero.
The complete serial run took 591 s with 1.98 GiB peak RSS.

Using `H`, `PY`, `D` and `B` above and the private cached Cargo setup
in [the article guide](article-reproduction.md#preparing-a-fresh-replay),
run the following. The original cost executable was built with the
pre-block-search engine. Leave the accelerator disabled for this replay.

```bash
"$PY" scripts/quorum/check.py
python3 scripts/article/measure.py --memory-mib 3900 --cpu-seconds 900 \
  "$PY" scripts/quorum/prune.py "$H" "$B" "$D/reduction"
cmp "$D/reduction/comparison.json" experiments/quorum/comparison.json
cargo build --locked --offline --release -p engine --example quorum_cost
python3 scripts/article/measure.py --memory-mib 4300 --cpu-seconds 2700 \
  "$CARGO_TARGET_DIR/release/examples/quorum_cost" "$H/articles-v2" "$H/model" \
  "$D/reduction/timing.json" > "$D/reduction/elapsed.jsonl"
"$PY" scripts/quorum/cost.py "$H/panels" "$D/reduction"
```

The local timing input, raw observations and process log live under
`$H/followup-81PP5W1h/reduction`. Timing will vary on a shared host.
