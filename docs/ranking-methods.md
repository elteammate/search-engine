# Passage ranking methods

[Results](ranking.md) · [Commands](ranking-reproduction.md) ·
[Frozen decisions](../experiments/ranking-v1/freeze.json)

## Corpus, supervision and grouping

This is a small original-passage experiment motivated by the
[article alignment audit](miracl-audit.md). The [MIRACL paper](https://aclanthology.org/2023.tacl-1.63/)
describes monolingual retrieval with pooled, native-speaker judgments.
The [corpus card](https://huggingface.co/datasets/miracl/miracl-corpus/blob/main/README.md)
describes the plain text passages and `X#Y` keys. Wiki and `X` identify the
original parent, `Y` is an ordinal. No mapping to current page IDs enters
training or scoring. The source dumps date from 2019 for EN and 2022 for FR.

[prepare.py](../scripts/ranking/prepare.py) reads the English and French
training topics and binary qrels at [official revision 5be20db](https://huggingface.co/datasets/miracl/miracl/tree/5be20db9509754dadad47689368639fcec739c00).
The passage text comes from the public rows API for the
[repacked train records](https://huggingface.co/datasets/crystina-z/miracl),
served at `9b453f1e93e8d385b583c46c6b7b0843ddfea296`. Fetching checks
`X-Revision`, page size, row index, truncation flags and response limits.
Preparation checks all 4,006 query IDs and texts, all 40,842 (query,
passage, grade) associations and agreement on repeated passage text.
The [input hashes](../scripts/ranking/expected-inputs.json) cover the final
text, local ID map, grouping edges and split rows.

The search universe is **all distinct passages in the corresponding public
training pools**, including the judged negatives. It contains 26,746 EN
and 11,069 FR passages. Every query searches the same language-wide
collection, never just its own assessment set. Documents from all local
splits enter unsupervised corpus statistics and projection fitting. This is
transductive and pool-biased. The collection was selected by earlier
retrieval and assessment. It lacks millions of potential distractors.
The question runs do not use a target title, URL or ID as a ranking feature.

The [proposal](evaluation.md) reserved official dev for later use. To keep
this pilot bounded and leave that set available, we used local **70/15/15**
buckets within official train. The split builder saw labels to enforce
separation. No fitting step reads the test query file. No model selection
uses test results.

| Language | Train queries / groups | Validation queries / groups | Test queries / groups | Test positives / judgments |
| --- | ---: | ---: | ---: | ---: |
| English | 1,996 / 1,621 | 445 / 364 | 422 / 337 | 1,149 / 4,324 |
| French | 811 / 736 | 164 / 151 | 168 / 153 | 368 / 1,680 |
| Combined | 2,807 / 2,334 | 609 / 513 | 590 / 486 | 1,517 / 6,004 |

- Normalize for grouping with NFKC, case fold, NFKC and joined Unicode word
  runs. Connect exact normalized questions, question word-set Jaccard ≥ .85,
  positive passages from the same language and parent, and equal normalized
  positive titles across either language. Retain the transitive closure.
  Group totals account for cross-language components. Grouping shared
  positive parents is deliberately conservative and may combine distinct
  needs. Translated names and paraphrases can still escape these rules.
- Let `H` be SHA-256 of the UTF-8 compact JSON array of the supplied
  strings, without ASCII escaping. Each topic key is
  `H("miracl","train",language,qid)`. Group IDs use
  `H("group-v1", *sorted(topic_keys))`. Use the first 16 hex digits of
  `H("split-v1",group)` modulo 100. Allocate 0–69 to training, 70–84 to
  validation and 85–99 to test. Keep the components of the four earlier
  probes in training. The run checks disjointness and expected input hashes.
- Assign local IDs from 1 in order of `H("passage-v1",language,docid)`.
  Keep a map to original opaque passage IDs. Use ascending local ID for
  all score ties. The analyzer is `uax29-17-nfkc-18-casefold-16-v1`.
  It normalizes Unicode and preserves accents, repeated words and stopwords.
  Ranking limits queries to 4,096 UTF-8 bytes and 64 tokens.

## Engine and compressed index

[RankIndex](../crates/engine/src/ranking/storage.rs) builds bounded snapshots
from plain JSONL using the existing engine `Document`. It sorts unique
nonzero IDs, analyzes title and text separately and retains the original
records. The limit is 100,000 documents, 128 MiB of input, 16 MiB per
record and 512 MiB of decoded payload. The destination must be a new file.

`SERANK01` precedes a checksummed zstd level-3 frame. It stores the
analyzer identity, documents, field lengths and a lexicographic term
directory. Each term stream has unsigned LEB128 row gaps, title and body
frequencies, then position gaps within each field. Rows and positions
start at one on disk. Opening validates IDs, bounds, counts and gaps.
The engine materializes per-term row, TF and offset headers in memory and
decodes compressed positions on demand. The dense file is separate.

| Collection | Term-document postings | Positions | Gap stream bytes | Fixed-width reference bytes | Entire .rank bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| EN | 2,087,247 | 3,312,059 | 10,607,979 | 38,295,200 | 16,752,449 |
| FR | 669,522 | 967,683 | 3,291,499 | 11,904,996 | 5,401,960 |

The streams use 5.04 bytes per posting combined, 72.3% less than
`4 × (3 × postings + positions)` for the same integers. This comparison
excludes dictionaries, documents, headers and outer compression on both
sides. It establishes a space saving for the encoding. We did not measure a
speedup over an uncompressed engine. Direct token-scan, exact decoded
positions and malformed-stream tests cover the codec.

## L0 admission and L1 order

[Query preparation and ranking](../crates/engine/src/ranking/mod.rs) use
the OR of title and body matches over distinct query words. Missing words
still count toward the quorum. A fixed rule requires at least
`max(min_terms, ceil(min_fraction × distinct_words))`, with `min_terms=1`
by default. The learned alternatives use this same OR universe. There is
no early document-ID cutoff. Every admitted document is scored before
exact top-k selection, with a budget of 100 for the experiment.

For field `f`, `N` is the number of documents including empty fields,
`df` counts documents containing the term in that field, `tf` is the
field frequency, and `L` and `avgL` are token counts. Each distinct
word contributes once to BM25.

```text
idf = ln(1 + (N - df + 0.5) / (df + 0.5))
field_score = sum(idf × tf × (k1 + 1) / (tf + k1 × (1 - b + b × L / avgL)))
L1 = sum_over_fields(weight × (field_score + p × exact + w × compactness))
```

A missing field hit or a field with mean length zero contributes zero.
Within a field, `exact` requires the full sequence in order at adjacent
positions. `compactness` is query length divided by the shortest inclusive
span containing the complete query multiset. Repeated words need separate
occurrences. Both features are zero on single words, missing words or
insufficient occurrences. Cross-field occurrences cannot form a phrase.

[lexical.py](../scripts/ranking/lexical.py) maximizes validation macro
nDCG@10 in stages, keeping the first candidate on ties. Body-only BM25
starts with `k1=1.2, b=.75` and sweeps `{.6,1.2,1.8} × {0,.5,.75,1}`.
It selects the starting point. With body weight 1, title weight .5 wins
over 1, 2 and 4. For `(p,w)` compare (0,0), (1,0), (0,1), (1,1),
(2,2), (4,4). Keep (4,4). Test controls also isolate (4,0) and (0,4).
The ordering controls share OR eligibility across both fields, so a
title-only match can have zero body score. `count` orders by distinct
matches without field or frequency weighting.

## Supervised models

The [training code](../scripts/ranking/trees.py) uses CPU CatBoost for
both stages. Each model has 64 symmetric trees, maximum depth 4, learning
rate .12, leaf L2 penalty 3, 32 borders, seed 4001, no bootstrap, zero
random strength, one thread, fixed iterations and no early stopping.
Models are shared across languages. The exporter stores only the ordered
feature names, numeric splits, leaves, scale and bias. [Rust inference](../crates/engine/src/ranking/trees.rs)
compares float32 features to float32 thresholds with strict greater-than.
The first split sets the least significant leaf bit. Leaf sums and margins
use float64. No Python interpreter is needed for serving.

### Boosted quorum

[quorum.py](../scripts/ranking/quorum.py) fits Logloss on judged pairs
in the OR set. It used 20,291 examples with 5,517 positives for English
and 7,981 examples with 1,608 positives for French. Each language has equal
mass, each represented question within it has equal mass, and each
present class within a question has equal mass. Unjudged pairs receive no
training label. The threshold applies to the raw model margin.

All [11 gate inputs](../crates/engine/src/ranking/quorum.rs) are available
from the analyzed query and field presence, before BM25 or decoding positions.
For coverage, `idf` uses document frequency in the union of the two fields.

| Columns in wire order | Meaning |
| --- | --- |
| `distinct_words`, `matched_words`, `word_fraction` | Distinct words, matched distinct words, and matched / total |
| `query_idf`, `matched_idf`, `idf_fraction` | Sum of word importances in query and match, and their matched fraction |
| `strongest_idf`, `rarest_present` | Highest matched IDF and a flag for matching any word of maximum query IDF |
| `title_words`, `body_words`, `title_idf` | Distinct matches in each field and sum of union IDFs for title matches |

Zero denominators and absent matches yield zero. The same presence
sets in one query give identical predictions. The margin is never added
to the rank score. The validation sweep uses all 3,141 unique cuts in
`[-10,10]` at .01 increments plus `[-.3,.3]` at .0005 increments. The
finer grid followed a coarse validation sweep. The full curve is in
`quorum-report.json` in the local package.

- Minimize absolute difference in macro mean M from the fixed half rule,
  preferring higher recall, then the earlier cut. This selected −.159.
- Minimize absolute difference in macro admission recall from fixed half,
  preferring fewer admissions, then the earlier cut. This selected −.1.
- For the exact-count control, take as many high-margin matches as the
  fixed half rule would admit for that query, then apply the same L1.
- The by-length control chooses the strictest fraction in 0, .1, …, 1
  retaining 97% of validation OR admission recall in each pooled band.
  It chose .3 at ≤3 distinct words, .2 at 4–6 and .2 at ≥7.

### Pairwise L2 and ablations

[rerank.py](../scripts/ranking/rerank.py) saves the ungated L1 top 100 and
a hash of sorted IDs for every training query. No label can inject an item.
No learned upstream model supplies these training pools, so generating
out-of-fold gate predictions is unnecessary. Using predictions from a learned
upstream model for future training would require a grouped out-of-fold run.

Of 280,615 retrieved training candidates, 26,113 had judgments. Among
13,887,280 possible within-query unordered pairs, 115,073 had both labels.
The 40,910 usable positive-negative pairs (0.295% of all pairs) came from
1,913 EN and 741 FR queries. Exclude 83 EN and 70 FR queries without a
usable pair from **fitting only**. PairLogit weights each pair by the inverse
of the number of usable pairs for its query and the number of usable queries
in its language, then normalizes weights to mean one. This gives equal
question mass within each language and equal language mass overall.

[The 31 features](../crates/engine/src/ranking/rerank.rs) use these five
families. Counts refer to the fixed snapshot and the current query.
Every feature can be computed at serving time.

| Family | Columns | Definition and cost |
| --- | --- | --- |
| `l1_` (3) | `score`, `reciprocal_rank`, `relative` | Recompute L1 on the supplied IDs, sort by score then ID. Raw score, reciprocal one-based rank and score / best in this pool. Includes the L1 positional work. |
| `coverage_` (8) | `words`, `hits`, `word_fraction`, `total_idf`, `idf`, `idf_fraction`, `max_idf`, `rarest` | First eight gate quantities above. Computed from term matches without reading positions. |
| `title_` (6) | `bm25`, `length`, `hits`, `tf`, `idf`, `density` | Unweighted title BM25, field length in tokens, number of distinct query words present, sum of their frequencies, sum of their union IDFs, and frequency sum / length. Field headers suffice. |
| `body_` (5) | `bm25`, `length`, `hits`, `tf`, `density` | Same quantities for body without the IDF sum. |
| `position_` (9) | `{title,body}_{phrase,window,pairs,near}`, `first_body` | Full-query exact flag and compactness per field. Fraction of consecutive query pairs found adjacent in order, and fraction within eight token positions either way. Reciprocal of earliest one-based body match. Decodes positions for the candidate. |

Repeated words in a pair require distinct positions. A missing match,
empty denominator or undefined window gives zero. Each candidate retains
its actual length. An entirely unmatched dense result gets zero lexical
score and a deterministic rank within its pool. Dense and union pools are
a distribution shift for a model trained on lexical pools. Its features
include neither cosine, fusion rank, query/target IDs nor assessment metadata.

Fit the full model, an L1-score-only control and five variants omitting
one family each. Hold the schema and training budget fixed. Zero masked
columns before fitting and check that the exported trees never split on
them. Stable score ties use ascending ID. Because raw L2 reduced validation
judgment coverage, we also assessed `relative + weight × margin` on
validation with weights 0, .025, .05, .1, .15, .2, .3, .5 and 1. Maximizing
macro nDCG@10 selected .2. Use the same .2 for every blend and reranker
ablation. This extra analysis was motivated by validation results.

The runner checks raw margins against CatBoost on 6,056 gate examples
and 60,900 validation candidates per L2 model. Maximum absolute errors
were 2.23e−16 or less for the gate and 8.89e−16 or less for L2.
Rust and Python agreed on all 609 blended validation orders. The final
evaluation additionally hashes snapshot, language, query ID and sorted
candidate IDs and checks identical membership across each rerank.

## Dense and hybrid controls

[dense.py](../scripts/ranking/dense.py) uses the Rust term matrix without
truncating passage text. Per language keep terms in 2 to `floor(N/2)`
documents. That left 53,096 EN and 31,459 FR terms. Give nonzero counts
weight `(1 + ln(2 × title_tf + body_tf)) × (1 + ln((N+1)/(df+1)))`.
L2-normalize the rows. Use randomized truncated SVD with 128 components,
16 extra projection columns, four power iterations, float32 arithmetic and
PCG64 seed 4001. Canonicalize the axis signs. Normalize each document's
projection onto the learned right singular vectors. No query, qrel, pretrained
embedding or GPU is used for this step.

[Rust cosine retrieval](../crates/engine/src/ranking/dense.rs) uses
`(1 + ln(query_tf)) × idf` for present vocabulary words, projects and
normalizes, then scores every nonzero document exactly. An empty projection
returns an empty list. The `SERDENS1` files bind row order and content to the
snapshot with a mismatch check. The manifest also records SHA-256. The
files are 41,693,773 bytes for EN and 22,285,677 for FR. Six validation
probes gave the same 600 top-100 IDs in aggregate as an independent
float64 matrix product, with maximum score difference under 3.7e−7.

[Fusion](../crates/engine/src/ranking/fusion.rs) reads lexical rank 1,
dense rank 1, lexical rank 2, and so on. Score a distinct ID by summing
`1/(60 + one-based rank)` over consumed sources. The raw control stops
after 100 total reads. The unique control continues to 100 distinct IDs.
If one source runs out, the other may fill the remaining slots. Counts
include every duplicate read. Any downstream L2 operates only on that
pool. The complete chain uses the mean-count threshold before lexical
scoring, the independent dense stream, unique fusion, then the blend.

## Scoring and interpretation

[The archived run definitions](../scripts/ranking/runs.py) compare
known positives against every system on the same questions. The offline
gate probes supply only IDs to an observer that records admission. They
do not affect the scorer. nDCG@10 uses binary gain discounted by
`1/log2(rank+1)`, with an ideal ranking over **all judged positives**.
Recall@100 divides retrieved judged positives by all judged positives.
MRR@10 averages reciprocal first-positive rank through 10, zero otherwise.
Judged fractions use a fixed slot denominator. Report underfilled and empty
lists, with zero retrieval gain on a rejected query. Every question in these
splits has a positive judgment.

Unknowns get no gain under the standard pooled convention. They never
become negative training labels. The condensed sensitivity drops unknowns
within the returned pool before applying the same ideal denominator.
The oracle moves all recovered known positives to the front. Neither adds
a missed positive. [The independent audit](../scripts/ranking/audit.py)
recomputes the main metrics with the official qrels and the passage ID map.

[Paired estimates](../scripts/ranking/estimates.py) resample whole groups
with replacement 10,000 times using NumPy PCG64 seed 4001 and common draws
for all systems. Each draw recomputes language-specific query means and
then their unweighted mean. Intervals are the 2.5th and 97.5th percentiles
of paired differences. Wins/ties/losses count queries. Lower M wins for
candidate counts. A two-sided sign randomization test flips all differences
in a group together for 10,000 draws with plus-one correction. Holm adjusts
the ten primary macro tests. Confidence intervals are pointwise. Secondary
contrasts and small slices are descriptive.

[Known-item diagnostics](../scripts/ranking/known.py) use parents appearing
in the assessed split, including negative judgments, excluding any parent
seen in earlier splits' judgments within that language. Sort by
`H("title-probe-v1",language,X)` and cap at 100 per family per language.
Exclude seen query text, invalid lengths and normalized collisions in
the collection. In the shortened family, remove a single trailing
parenthetical qualifier and exclude ambiguous bases. The target is any
passage under that parent. These derived lookups are separate from the
human passage judgments. No redirect set or current-page relevance is
inferred from them.
