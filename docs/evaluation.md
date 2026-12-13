# Evaluation plan for English and French Wikipedia

This document records the original proposal. The [first ranked experiment](ranking.md)
uses a bounded passage collection and internal grouped splits of MIRACL train.
The [methods](ranking-methods.md) explain the adjustments. The [Boolean contract](engine-foundation.md)
remains the correctness baseline.
The [whole-article study](article-methods.md) uses a fixed bilingual
corpus independent of the questions. It reports sampled link targets and
verified positive passage evidence separately. Human relevance judgments
for the current full articles remain an open evaluation task.
Build the lexical controls first, then evaluate the learned gate, reranker
and hybrid system. Profile and optimize only after measuring a bottleneck.

## Match the judgment to the task

| Task | Evidence and unit | Primary readout |
| --- | --- | --- |
| Known item, canonical title | A target identified by wiki, source page ID and dump. Keep exact-title lookups as a diagnostic slice. | Hit@1 and MRR@10 |
| Known item, alias | Verify redirects, spelling variants or independently supplied names against an entity and acceptable target set. Record the source of each alias. | Hit@1 and MRR@10 separately from titles |
| Topical article search | Language-matched human judgments of the **whole current article** against a written information need. Allow multiple useful pages. | nDCG@10 and judged-positive Recall@100 |
| Original MIRACL | Human binary judgments on the original language's passages. Keep the released passage IDs. | [MIRACL nDCG@10 and Recall@100](https://aclanthology.org/2023.tacl-1.63.pdf) |
| Possible future snippet task | Within fixed parent pages, annotate answer-bearing spans against exact revisions and a versioned text extraction. | Evidence Hit@k, span overlap and separate end-to-end evidence recall |

The extractor drops redirects. Obtain a dated redirect table or verify aliases
independently before claiming alias coverage. Keep ambiguous names in a
separate slice with an explicit multiple-target policy. Title-derived queries
do not establish topical relevance. The UI's fixed text prefixes have no
evidence labels. The [MIRACL audit](miracl-audit.md) documents the gap between
old passage evidence and current article identity. Publish any provisional
mapped-positive results separately, with drift and coverage denominators.

## Freeze the splits

1. Freeze corpus receipt and manifest hashes, analyzer, extraction rules,
   eligibility by language, question sources and revisions. Key documents by
   snapshot, wiki and source page ID, retaining the local ID for replay.
   Key topics by dataset, original split, language and verbatim query ID.
   Use `unsplit` for new topics that have no original split.
2. Before inspecting system scores, connect equivalent queries in a graph.
   Start with exact and normalized text (NFKC, full case fold, NFKC, collapse
   whitespace, preserve accents). Connect aliases and title variants of a
   target, translations, template variants and reviewed paraphrases of the
   same need. Use stable entity links for known items across languages.
   Flag high token overlap for review. Save the edge list and reasons. Shared
   relevance to one broad page alone is insufficient to merge topical needs.
3. Assign entire connected components. Define `H(*parts)` as the lowercase
   SHA-256 hex digest of `json.dumps(list(parts), ensure_ascii=False, separators=(",", ":")).encode("utf-8")`.
   All input parts are strings. Compute `topic = H(dataset, split, language, qid)`,
   `g = H("group-v1", *sorted(unique_topic_hashes))` and
   `bucket = int(H("split-v1", g)[:16], 16) % 100`.
   For new article needs use 0–69 train, 70–84 validation and 85–99 sealed
   test. Write a frozen assignment manifest, hash it, check group disjointness
   and report realized counts by language, task and group. Do not redraw for
   a better system result.
4. For MIRACL use **official train only** for local development. Use buckets
   0–79 for fitting and 80–99 for validation. Force inspected audit groups
   into training and log those overrides. Reserve the complete official dev
   set as a one-use **local** test, distinct from a blind leaderboard.
   Have a split steward isolate duplicates of held-out topics from training
   and validation, including across benchmarks. Quarantine any test group
   contaminated by earlier manual inspection and report it. Keep official
   test data untouched.
5. Keep test topics, pools, labels and diagnostics out of development. Freeze
   the run list, metrics, operating points and model artifacts before the
   steward generates final pools, obtains blinded judgments and scores once.
   If results drive changes, reserve new test data for the next claim.

Fit normalization and model weights and mine negatives inside training
groups. For learned upstream stages, assign training
groups to five folds by `int(H("fold-v1", g)[:16], 16) % 5` and generate each
fold's candidates and features using the other four. Choose configurations on
validation only, including feature sets and thresholds. Freeze the final
training policy before test. Corpus-only document frequencies and
length statistics may use the fixed searchable corpus. Exclude topic IDs,
labels, mapping success, position in an assessment pool, future revisions and
post-query observations from features. Log pretrained model IDs, revisions,
training data disclosures and possible benchmark contamination.

## Build a reproducible judgment pool

- For each run save Git revision, binary and configuration hashes, corpus and
  split IDs, model/tokenizer revisions, seeds, thread count, filters, limits
  and tie rules. Log ordered unique IDs, component ranks, scores, cutoffs,
  failures and elapsed times per query. Use descending score then ascending
  stable document key for ties. Preserve raw results and label versions.
- For a bounded article pilot, predeclare the contributing systems and cap
  the number of queries by the human review budget. Union each system's top
  10, then sample up to two more from each of ranks 11–50 and 51–100 per
  system by ascending `H("depth-v1", topic, doc_key)`. Add verified targets
  for judgment only. Deduplicate by query and canonical page. Record sources,
  original ranks and selection rules in a private pool manifest. Never insert
  a missed relevant page into a system's candidate set.
- Mix candidates in `H("blind-v1", topic, doc_key)` order. Show the need,
  language, title and same revision of the article to assessors. Hide engine,
  score, position, pool origin and prior judgments. Use **2** for a direct,
  substantial answer, **1** for useful partial coverage, **0** for an assessed
  irrelevant page and **U** for unknown or unassessable. Keep “unseen” distinct
  from “assessed but uncertain”. Pilot the rubric on training examples.
- Record source dataset/version, original unit and label, target revision,
  mapping path, assessor pseudonym, method, rubric version, timestamp,
  rationale/evidence and adjudication. Double-judge a deterministic 10% per
  language and task plus borderline cases. Report agreement before resolving
  conflicts, including a confusion matrix and weighted kappa on the random
  overlap. Use an independent human for disagreements. Keep any future
  machine suggestions separate and reserve blinded human spot-checks.
- Use only appropriately judged pairs for supervised losses and hard
  negatives. Unjudged candidates remain unknown. Count the fraction of
  candidate pairs with usable labels and queries without a training pair.
  If evidence is too sparse, acquire more judgments or defer training.
  Pool a new system's novel results blindly before claiming superiority.
  Check relative performance with each system's unique pool contributions
  removed to diagnose [pool bias](https://www.nist.gov/publications/bias-and-limits-pooling-large-collections).

## Controlled comparisons

Use a monolingual eligible collection per query for the main comparison.
Apply the same language filter before taking the top candidates in every run.
Record wrong-language hits separately in a mixed-index stress test. Fix the
query analyzer, fields, page version, eligibility, tie key and treatment of
empty queries. Let `M` be the number admitted by matching before ranking.
Let `B` be the maximum unique candidates passed to a reranker, initially
100. Report actual counts and shortfalls. The current Boolean workbench
returns a DocId prefix. Its display cap would bias a relevance pool toward
early documents.

### L1 lexical ordering controls

Start with a fixed permissive L0 match (any distinct analyzed query word in
title or body). Score the same eligible IDs for every ordering control.
Include a simple matched-term count. For untuned body BM25 use `k1=1.2`,
`b=0.75` and `idf=ln(1+(N-df+0.5)/(df+0.5))`, following
[Lucene's documented defaults and IDF](https://lucene.apache.org/core/10_3_1/core/org/apache/lucene/search/similarities/BM25Similarity.html).
Sum over distinct query terms using
`idf * tf * (k1+1) / (tf + k1*(1-b+b*length/avg_length))`. Use field-specific
statistics from the eligible snapshot, with zero contribution for absent
terms. Record token counts, field lengths and empty-field handling. The
current RAM TF–IDF-style score is a separate reference on compatible inputs.

1. Compare untuned and validation-tuned body BM25. A small fixed grid is
   `k1 ∈ {0.6, 1.2, 1.8}` and `b ∈ {0, 0.5, 0.75, 1}`. Freeze one selection
   metric (topical validation macro nDCG@10) and break ties in favor of the
   untuned setting, then grid order. Use one shared pair across languages
   first. Report the full grid and label any language-specific tuning separately.
2. Isolate title-only, body-only and body plus weighted title, sweeping
   `w_title ∈ {0.5, 1, 2, 4}` on validation. Hold field statistics and body
   settings fixed. Add ordered exact phrase and unordered minimum covering
   window features individually and together, using within-field positions,
   fixed normalization and explicit repeated-word and missing-term rules.
3. Treat future posting compression as a correctness and cost experiment.
   Compare decoded IDs, frequencies, positions, scores and top-k order to
   an uncompressed reference. Report bytes per posting, total index bytes
   and measured latency. Separate any lossy scoring changes from codec effects.
   Current DocId storage alone does not provide these ranking features.

### L0 matching and learned quorum

Compare OR, AND and fixed minimum-match gates over distinct words (`m` of `n`,
including `ceil(0.5n)` and `ceil(0.75n)`). Tune a by-length fixed rule as a
stronger control. Then test a boosted tree gate using only features available
before L1, such as query length, matched count and fraction, matched IDF mass
and rarest-term coverage. Train on judged training pairs and use its threshold
for admission only. Keep the downstream L1 scorer fixed.

Sweep thresholds on validation. Freeze both a **matched candidate budget**
(e.g. mean `M` within 5%, also show p95) and a **matched recall** comparison
(e.g. admitted-positive recall within one percentage point). At the first
point compare recall, at the second compare work, candidate count and latency.
Show the entire recall/cost curve and Recall@B after the same L1. Report
unattainable matches and shifts on test. Include one-word queries, zero
matches, gate evaluation cost and results by query length. A strict gate can
save scoring work while losing the only useful result.

### L2 and hybrid

- Freeze a per-query L1 top-`B` list. Save the ordered list and hash the
  sorted unique IDs with topic and snapshot. Assert equality of membership
  for L1, L2 and every L2 ablation. No refetch, positive injection or
  independent candidate selection. Reranking cannot improve candidate recall.
  Report the oracle nDCG@10 ceiling from the available judged candidates.
- Fit a query-grouped ranker on training pairs or lists only. Publish a feature
  dictionary with definition, units, provenance, missing values, normalization,
  availability at inference and cost. Include L1 score/rank, field-specific
  term frequencies and lengths, BM25 components, coverage and ordered/unordered
  proximity. Compare L1, a score-only learned control, the full model and
  retrained leave-one-family-out variants at equal tuning budgets. Record
  objective, weights, seeds, hyperparameters and stopping rule.
- Compare lexical-only, dense-only and a deduplicated union over the same page
  universe. Pin the embedding model, text truncation, similarity, ANN settings
  and seeds. Give each single system `B` candidates. Start the union with
  `B/2` from each, alternate next unseen results to fill gaps and charge every
  extra retrieval. Freeze a fusion rule such as sum of `1/(60+rank)` over
  available lists, then apply the same frozen reranker for a second comparison.
  Report overlap, unique relevant contributions and incremental cost.
  Also cap total raw retrieval at `B` across both sources (duplicates count),
  and compare at matched measured latency. Keep these three budgets distinct.

## Report outcomes and uncertainty

Score every frozen query. For pages use gains `2^grade−1` and discount
`1/log2(rank+1)` for nDCG@10. Construct the ideal list from **all** judged
positives for the query. Recall counts distinct known positives of grade ≥1.
For interoperability, give unknowns zero gain in the conventional pooled
score and separately report Judged@10, Judged@B, unjudged counts and a
judged-only sensitivity analysis such as bpref where explicit negatives
exist. This convention supplies no negative training evidence. See
[Buckley and Voorhees](https://www.nist.gov/publications/retrieval-evaluation-incomplete-information)
and [ir-measures](https://ir-measur.es/en/latest/measures.html). Keep the
original benchmark's binary scoring convention for MIRACL.

Report per-language and per-task query means, an equal-language macro mean
and counts by language, task, query length, rarity, alias type and mapping
status. Log zero hits, underfilled lists, errors, timeouts and unmapped topics.
Assign zero to failed retrievals with known positives. Where the relevance
denominator is zero, report the count and conditional score alongside a
zero-filled all-query sensitivity result. Never hide coverage changes by
altering the query set per system.

For each primary contrast publish paired deltas, wins/ties/losses and 95%
percentile intervals. Resample **whole query groups** with replacement
10,000 times using PCG64 with seed 4001 and record the library version.
Use identical draws for all
systems, keep translations together, and recompute language means and the
macro score in each draw. Report sparse slices as descriptive. If testing
multiple contrasts, predeclare the primary ones and use a groupwise paired
randomization test with Holm correction. See [Smucker, Allan and Carterette](https://ciir-publications.cs.umass.edu/getpdf.php?id=744).

For later latency trials pin release build, host, storage, thread count,
concurrency, query order seed, recording level, cap, batch and response size.
Interleave systems in balanced order per query over repeated rounds. Separate
startup, first access and warmed runs. Do not flush shared OS caches or call
a restart cold storage. Measure queue, build, plan, execution, ranking,
document fetch and client end-to-end time through the first result page.
The current worker's total excludes queue and row reads. Report p50/p95/p99
with sample counts, throughput, timeout rate and memory/bytes read when
available. Pair runs within query and round and bootstrap **differences of
percentiles** by group, retaining repeats together. Flag unstable tails and
censoring. Investigate only layers with measured impact.
