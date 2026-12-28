# Article round 2 protocol

Decisions made before any full-snapshot quality result. The second freeze
records the materialized split hashes, model selection and code before the
test replay. The v1 test questions and judgments do not enter this round.

## Tasks and separation

All systems retrieve on the **same 10,031,579-page EN+FR collection**. Its
membership predates question selection. No passage-selected subcollection,
language restriction, gold injection, query ID, source page, source language
hint or answer-derived expansion is used to retrieve or rank. There is one
row per (wiki, source page ID). Both language editions can rank. No passage
scores feed this pipeline.

- **Topical proxy.** Verify the cached v1 train/validation records and the
  pinned official [MIRACL dev files](https://huggingface.co/datasets/miracl/miracl/tree/5be20db9509754dadad47689368639fcec739c00)
  against their [passage text](https://huggingface.co/datasets/crystina-z/miracl).
  The [corpus description](https://huggingface.co/datasets/miracl/miracl-corpus/blob/main/README.md)
  defines X#Y passage IDs and the historical dumps. For each positive require
  the source wiki, hypothesized X as page ID and exact NFC title after
  normalizing underscores and outer spaces. Additionally require the entire
  passage (at least ten words and forty non-space word characters) to occur
  contiguously after conservative wikitext cleanup, NFKC case folding and
  punctuation-insensitive word segmentation. Keep passage IDs, input text
  hashes, revision IDs, offsets, coverage and rejection reasons. This check
  cannot establish unchanged meaning, guarantee rendering or recover moved
  material. Collapse verified positives by article. Report both mapping
  coverage and performance conditional on surviving evidence. Incomplete
  judgments give no credit to some relevant pages. Never map a passage
  negative to an article. Exclude questions without surviving positives.
- **Alias proxy.** Sample literal piped wikilinks from the independent 60k
  pilot, up to eight per source article in deterministic hash order. Keep
  distinct nontrivial displayed labels and targets without fragments or
  namespaces. Resolve exact target titles, using the wiki's uppercase first
  letter and NFC with spaces. Exclude ambiguous normalized aliases among
  sampled links, self-links and overlaps with the topic panel and v1 passage
  titles. Cap at 8,000 per wiki, one source and one target per sampled task.
  Store exact link offsets, hashes and source revision. Link syntax can
  occur inside templates. A link is a weak signal of a navigation intent.
  The intended target need not be obvious or unique from the alias alone.
- **Known title control.** For a hash-selected quarter of the alias targets
  also issue the original title. Keep each pair together. Identical titles
  across wikis are useful collision probes and can denote different entities.
  Report strict target retrieval, alternative edition appearances and both
  returned. Never equate matching numeric IDs across wikis.

Group queries transitively by normalized query or word-set Jaccard ≥ .85,
positive source parent or normalized target title, shared article or source,
anchor family and original v1 training group. Grouping uses even unverified
parents for conservative isolation. Keep original fitting assignments.
Where sources overlap, keep train before validation, then dev, then
anchors, dropping the conflicting rows. Thus topical test is restricted to
disjoint dev components. For anchor-only components, SHA-256 of compact
Unicode JSON [`"article-split-v2"`, group] (first 16 hex digits modulo 100)
uses 0–69 train, 70–84 validation, 85–99 test. Group is the hash of the
`article-group-v2` tag and sorted member UIDs. Exact serialization,
UIDs and filters are in [panel.py](../../scripts/article/panel.py).
Translations, paraphrases and unobserved intents can cross these safeguards.

## Controls, training and selection

Use deterministic top 50 articles with ties by ascending original document
ID. Compare simple merged-field BM25, separate field BM25 and the same
with early-position evidence. For L2 keep the same early-position pool as
its direct baseline. No model may fetch outside this pool. Fit on training
groups only. Missed targets remain misses in evaluation.

- For an admission experiment, use the distinct term counts of verified
  targets, including misses, to train a query-level boosted minimum-match
  predictor. Compare with a fixed half quorum, with the threshold chosen
  on validation to match mean admission count or admission recall. Report
  both actual operating points. This gate is separate from the rank order.
- Use numeric CPU CatBoost pairwise trees. Compare small shallow fits with
  deeper, longer fits. For navigation, prefer the intended target over
  other returned pages. For topical tasks, compare verified evidence with
  unlabeled candidates at reduced weight as a noisy preference. Keep the
  same-title counterpart and plausible unmapped positive pages out of
  contrasts. Missing judgments never become assessed negative labels. Run
  a navigation-only control to test dependence on weak topical supervision.
- Select depth, iteration count and optional mixing with the normalized
  L1 score by validation. Include unmodified L1 as a choice. Use a fixed
  seed. Refit ablations at the selected tree settings, removing groups of
  L1, title, body, early-position or language features. Feature removal
  measures incremental value conditional on the existing candidate pool.
- Primary selection statistic is the equal-weight mean of EN and FR alias
  and topical binary nDCG@10 (four cells, per-query means). Keep the
  easier title control separate. Freeze before running test. Label model
  comparisons and slices exploratory. No tuning on test.

Report binary nDCG@10, reciprocal rank through 10, observed recall at 10
and 50, same-language share and title collisions. Use paired query-group
bootstrap intervals with seed 4123, 10,000 replicates. Include all eligible
queries, including zero hits. These intervals condition on the snapshot,
label construction and split. They do not correct systematic relevance
bias or multiple testing. Summarize latency using p50/p95 on a fixed,
interleaved bilingual training-question panel, separately from quality.
Include cache and timing boundaries, repeated passes, engine phases and
paired uncertainty. No host cache flushing or changes to machine settings.

## Weighting addendum before the first article fit

The original train pools contain 8,565 active aliases, 2,810 active
title queries and just 741 active topical queries. Under per-query mass
of 1, .25 and .20 respectively, topical questions receive 1.57% of total
pair weight. The primary selection metric gives them 50% of the score.
I recorded this additional comparison after collecting the training
counts and seeing lexical validation controls, before fitting any full
article model or running any test system.

Compare two weighting schemes on the same explicit pairs and feature
matrices. The original scheme assigns each active query the above mass.
The second divides each query's mass by the number of active questions
in its language and task cell, so each language contributes equally and
each topical cell receives one fifth the weight of its corresponding
alias cell. Both normalize pair weights to mean one. This reduces the
influence of the abundant sampled links. It also increases sensitivity
to errors in the passage proxy.

For both schemes try the same three depth and iteration settings
(4/64, 6/160, 7/256) and the same five mixtures. Compare all 30 trials
and the lexical baseline using the original validation objective.
Prefer the baseline on ties, then the original per-query scheme, then
the first trial. Apply the winning weighting scheme to all ablations,
recomputing cell counts when subsetting. Measure the effect of weighting
alone at the selected depth and mixture using the already fitted
opposite scheme. Do not tune on ablations or test results.
