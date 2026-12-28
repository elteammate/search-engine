# Whole-article ranking and evaluation

This path uses [snapshot v2](article-snapshot.md) and its shared English/French
vocabulary. The [predeclared protocol](../experiments/article-v2/protocol.md)
defines the question families and evidence rules. The v1 passage experiment
stays separate. Its corpus was assembled from the union of all local judgment
pools. A gain on that experiment is conditional on a small selected collection
and cannot establish full-Wikipedia article quality.

## Evidence and split audit

The [input protocol](../experiments/article-v2/protocol.md) describes
the [official passage judgments](https://huggingface.co/datasets/miracl/miracl/tree/5be20db9509754dadad47689368639fcec739c00)
and the two independent navigation controls. The [mapping report](../experiments/article-v2/alignment.json)
counts positive passage judgments per question. It tests the historical
page ID hypothesis against both the current title and the entire
normalized passage in the local forward record. The cutoff for drift is
the [historical dump date](https://huggingface.co/datasets/miracl/miracl-corpus/blob/main/README.md)
for each language, 2019-02-01 for English and 2022-03-01 for French.

| Input | Questions | Positive passages | ID and title matched | Of those edited later | Whole passages found | Questions covered |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| EN train | 1,996 | 5,529 | 5,007 | 5,006 | 1,009 | 713 |
| FR train | 811 | 1,625 | 1,573 | 1,564 | 769 | 504 |
| EN validation | 445 | 1,221 | 1,110 | 1,109 | 205 | 141 |
| FR validation | 164 | 328 | 317 | 314 | 165 | 109 |
| EN dev | 799 | 2,326 | 2,097 | 2,096 | 416 | 276 |
| FR dev | 343 | 731 | 707 | 698 | 295 | 210 |

The public dev questions supply this round's topical test. They were
held out of fitting and model selection.
Across them 891 query/page pairs contain **both** positive and negative
passages. Only surviving positives give page credit. A passage found
in raw text alone can sit inside a comment or template and never counts.
The approximate markup removal may still miss rendered passages or join
unrelated words. Short, changed and unconfirmed evidence is excluded.
If evaluating passage relevance directly, use the historical passage
collection with its original IDs, without this mapping.

The [split manifest](../experiments/article-v2/splits.json) records
checksums, grouping losses, title collisions and counts. Of 1,142 dev
questions, 486 had evidence before group exclusion and 359 survived
both checks. The fitting questions come from the earlier training split
and new navigation proxies. No earlier test questions or grades are
used. The old document table supplies training and validation text and
a conservative exclusion list of all old titles for the link sampler.
The 60,000-page pilot yielded 195,502 English and 89,792 French literal
links before validation, ambiguity filtering and sampling.

| Split | Groups | EN alias | FR alias | EN topical | FR topical | EN title | FR title | Total |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Train | 12,079 | 5,581 | 5,578 | 713 | 504 | 1,402 | 1,411 | 15,189 |
| Validation | 2,603 | 1,212 | 1,191 | 139 | 109 | 291 | 280 | 3,222 |
| Test | 2,748 | 1,203 | 1,229 | 187 | 172 | 354 | 288 | 3,433 |

### Source spot checks

After freezing the model, I [rechecked](../scripts/audit_article_sources.py)
a validation sample selected by the hash of `validation-origin-check-v1`
and each query UID. No system scores entered the sample. Across
[319 original records](../experiments/article-v2/source-audit.json), all
128 sampled links matched their exact source revisions, offsets, literal
text, target titles and page IDs. For 32 topical questions per language,
the first surviving passage by ID still had its original positive grade.
Its full normalized text occurred at the recorded offset of the expected
revision. The same markup cleaner was used for this check.

To estimate one source of navigation noise, I inserted a unique marker
inside the selected label in memory and checked whether it survived
markup cleanup. Only 38 of 64 English and 47 of 64 French markers survived.
Templates, tables and references can hide the occurrence or contain a link
that a renderer would actually display. This test measures the behavior of
the cleanup heuristic. It does not measure actual visibility or human intent.
I kept the original panel and scores unchanged.

### Cross-edition check

There is also a deliberately easy [panel of 16 named subjects](../experiments/article-v2/entities.json).
I chose eight with shared English and French titles and eight with
translated names before fitting. I inspected the local opening text or
infobox for all 32 articles to check the intended identity. The record
contains article, source and revision IDs, the dump text hash and a
hash of the first 50 normalized words after markup cleanup. The probe
issues one query per shared title and both variants of translated names.
It counts the editions present by K, using one combined result list. It
also checks that a (wiki, page ID) never repeats. This is an illustrative
diagnostic outside the quality splits. It does not require disjointness
from fitting or timing subjects and cannot estimate general entity recall.
There is no automatic merging of translations or Wikidata look-up.

## Engine and external interface

`article search SNAPSHOT [--model DIR]` accepts one JSON object per line.
`web-ui --articles SNAPSHOT [--model DIR]` serves the same requests on
`POST /api/articles`. Set `SEARCH_ADDR=127.0.0.1:0` for an ephemeral port.
`GET /api/articles` reports counts and model availability. Titles link to
the live wiki by source page ID. `GET /api/articles/{id}/source` returns
the stored wikitext as plain text. This is a full article view. There is
no snippet score or second language-specific search.

```json
{
  "query": "histoire de France",
  "limit": 10,
  "ranking": "early",
  "quorum": "fixed",
  "minimum_match": 1,
  "filters": {
    "wiki": "frwiki",
    "edited_from": "2024-01-01",
    "edited_to": "2026-10-31",
    "include_missing_dates": false,
    "phrase": "histoire de France",
    "exclude_phrase": "article supprimé",
    "field": "title"
  }
}
```

Only `query` is required. The default is both languages, no date or text
bounds, any distinct word, `early` and ten results. Requests accept 1–100
results within the ranking budget. The model uses 50 candidates. Each text
must have 1–24 words after the existing Unicode analyzer and at most 2,048
UTF-8 bytes. Multiple query occurrences share one term frequency and one
quorum bit, but their sequence affects adjacent-pair evidence. Words absent
from the collection still count toward the minimum. Use `quorum=half` to
require the ceiling of half the distinct words, `adaptive` with the model,
or `fixed` to supply an explicit `minimum_match`. Unknown fields, malformed
dates, impossible minima and reversed ranges are errors.
The browser's **Choose a minimum** option sends the fixed policy with an
integer threshold. Applied options remain visible in the results summary,
including when narrow screens collapse the form. The URL restores a search
on reload. Use **Reset** then **Search** to keep the query and clear filters.

Date bounds are inclusive calendar days in UTC, taken from the latest
revision timestamp stored in the dump. They do not represent creation,
publication, the date of an event in the text, or the live page's current
edit. An absent timestamp participates without bounds and is excluded from
a bounded search unless `include_missing_dates` is true. The builder rejects
malformed times. No preference for recency is applied to unfiltered results.
The [date coverage audit](article-snapshot.md#date-coverage) shows why a
dump filename cannot supply an upper bound. For example, the English
Marie Curie record in the `20261001` source has a stored edit on 2026-10-05.

`phrase` and `exclude_phrase` operate on consecutive analyzed tokens, so
case is ignored and punctuation follows the tokenizer. No stemming or accent
removal is added. `field` is `title`, `body` or `either`. Phrases cannot
cross a field boundary. Each field is checked independently. A negative
match in either eligible field excludes the page. Wikitext, including
template and reference words, participates just as in the original store.

The engine applies wiki and date predicates at the row and prechecks all
required word counts in the same field. It rejects a required phrase that
contains the entire excluded phrase. If the exclusion is one query word,
its full frequency in the relevant field can veto a page immediately.
These checks can only disqualify impossible matches. With exact clauses,
a heap retains the possible articles
in score order. Only a full forward-field token check can admit a page.
The page directory stores complete original titles. A title-only filter
checks the tokens there, avoiding a second read of the compressed body.
For `either`, a title match still needs a body check if the body can veto
it. The `forward_checked` counter counts pages tested for phrases and
`forward_reads` counts original body fetches.
Continue past failures until there are K eligible articles (50 for L2) or
the heap is empty. No overfetch multiplier or early page cap can hide a
qualifying article. This path can hold one 16-byte candidate per possible
page and perform many random reads under a selective phrase. The loopback
service allows one blocking job at a time. It returns HTTP 429 when busy.

## Lexical scoring

Let N count all pages and df count the pages containing a word in **either**
field. Global statistics are unchanged by filters. For a field with frequency
tf, token length L and mean length A, use

```text
idf = ln((N + 1) / (df + 0.5))
B(tf,L,A,b) = 2.2 tf / (tf + 1.2 (1 − b + b L/A))
```

Zero tf contributes zero. For each distinct query word, `bm25` uses
`idf × B` over combined lengths and frequencies with b = .75. `fields`
sums `idf × (2 B_title + B_body)` with b = .35 and .75 respectively.
`early` adds an ordered-pair term for every adjacent query pair. In each
field take the largest reciprocal positive gap among the first three
coordinates for each word, zero if none. Multiply
`(2 × title + body) / 2` by the smaller IDF and sum over pairs. This
signal can miss late occurrences. It is never used as exact phrase evidence.
All ties use smaller original document ID. The shared page directory rejects
duplicate (wiki, page ID) identities.

[The traversal](../crates/engine/src/article/search.rs) decodes coordinates
in blocks of at most 256 rows with bit masks for touched rows and matched
terms. All relevant postings are still traversed. Minimum match gates
admission. The API's `scored` counter counts admissions after the quorum
and lossless filter checks, including rows that subsequently lose on an
upper bound. The `pruned` counter counts those rows. Lower admission count
alone cannot establish a latency improvement.

For a page without query hits in the title, each present word contributes
at most 2.2 times its IDF. Assign the maximum possible body bonus of each
adjacent pair (half the smaller IDF) to its rarer member. Every pair that
could contribute requires that member, even for repeated words. Summing
over matched words can thus overestimate the score, never underestimate it
in exact arithmetic. Three tables of 256 entries hold these sums by byte of
the 24-bit match mask. Add a relative rounding cushion of 1e−10 and skip
only when the bound is strictly below the Kth score. Compute survivors in
query order. Ties still use document ID. The heap normally tracks only the
best K rows. For L2 only their coordinates survive replacement.
Pending exact checks disable pruning because the cutoff could be ineligible.
With a forward predicate the feature step seeks the confirmed rows in ID
order using the run checkpoints.

## Model inputs and fitting

`article schema` gives the [ordered names](../experiments/article-v2/features.json).
[features.rs](../crates/engine/src/article/features.rs)
is shared by training export and serving. No gold titles, query language
metadata, qrels, article ID, revision dates or source-link context enter any
model. All field evidence is from the candidate itself.

- **L0, 13 features.** Distinct and sequence length, mean character count,
  summed, maximum, minimum and mean IDF, fractions with df/N above .1,
  below .001 and zero, summed df/N, absolute language evidence and fraction
  of function words. Regress the smallest distinct-word match fraction among
  all credited targets, including zero-overlap targets, on query features.
  Use 128 depth-5 trees, squared error or 20th-percentile quantile loss.
  A grid of offsets from −1 to +1 at .005 steps adjusts the predicted
  fraction. Multiply by distinct count, round half up and clamp to [1,n].
  Compare against fixed half. Minimize validation distance in mean admissions,
  then favor higher recall. Separately match admission recall and prefer
  fewer admissions. Report realized counts and recall. Only the first
  operating point is served by `adaptive`. The gate contributes no rank score.
- **L2, 37 features.** Four first-stage features (score, ratio to top,
  reciprocal rank, gap), three query features (distinct count, total and
  maximum IDF) and four coverage features (matched count, fraction, IDF
  fraction and rarest-word hit). Ten title features cover BM25, length,
  hit count, IDF fraction, hit density, exact token equality, containment
  in each direction, padded character-trigram Dice and a parenthesis flag.
  The six body features are BM25, length, hit count, IDF fraction, summed
  tf and density. Six early features summarize mean ordered pair scores,
  mean adjacent fractions in both fields, fraction of terms starting in
  the first 128 body tokens, and IDF-weighted first-position decay
  `1/(1 + ln(1 + position))`. Full-title comparisons use the forward title.
- **Four language features** complete the 37. From the same combined list
  estimate per-wiki term prevalence using df within each wiki divided by
  its article count. Add 12/N to each, take the log ratio EN over FR and
  clamp to [−4,4]. Compute the query mean, mean on matched words, mean
  sign vote beyond ±.4, and summed votes from a short explicit function
  word list. Orient each toward the candidate's wiki. The gate uses the
  absolute query mean without candidate information. This is a heuristic,
  especially for names and multilingual queries.
- **Training.** [fit.py](../scripts/article/fit.py) uses CPU CatBoost
  PairLogit with explicit within-query winner/alternative pairs. Only top-50
  pools containing a credited target and at least one eligible contrast
  contribute pairs. Omit other same-title editions in the navigation tasks
  and plausible unconfirmed parents in topical tasks. Normalize within
  each query with total mass 1 for aliases, .25 for title controls and
  .20 for weak topical preferences. Compare this per-query scheme with
  assigning those totals per language/task cell instead. Divide a cell's
  total across its active queries, recomputing counts on each training
  subset. Rescale pair weights to mean one in both schemes. The
  [addendum](../experiments/article-v2/protocol.md#weighting-addendum-before-the-first-article-fit)
  records why this comparison was added after the training pool audit.
  An unlabeled alternative can be relevant. This is a noisy preference
  experiment with a separate navigation-only ablation. There are no human
  article judgments. The evaluation retains misses and empty pools.
- Compare (depth, iterations) of (4,64), (6,160), (7,256) with learning rate
  .09, L2 penalty 3, 64 borders, no bootstrap, no random strength, seed
  4123 and one thread. For both weighting schemes compare raw tree margin and L1-relative score plus
  margin times .03, .10, .30 or 1.0. Select by the protocol's four-cell
  mean validation nDCG@10, first trial on ties. Keep original L1 if it
  wins or ties. At the winning tree and mixture settings, refit after
  changing just the training weights, suppressing explicit L1, title, body, early-position or language columns,
  and on navigation only or a hash-selected quarter of training groups.
  The pool and any explicit mixing with L1 stay fixed. These are conditional
  ablations and correlated features can proxy for a dropped signal.
- Export numeric symmetric trees via the unchanged v1 exporter. The Rust
  reader checks the schema, depth, leaf counts and numeric limits. Features
  and split thresholds are float32, strict greater-than selects the branch,
  first split is least significant, margins are float64. [Parity checks](../scripts/article/parity.py)
  compare all validation margins and sample online orders. On test the
  evaluator checks every returned top-50 ID sequence against the native
  model on the identical pool.

## Measurement boundaries

The evaluation credits each observed target once. Ideal DCG includes every
credited article even outside the pool. Unknowns earn zero observed gain
but do not become assessed negatives. Report query means by wiki and task,
the equal-weight non-title primary statistic, and the query-weighted pooled
mean separately. Recall denominators use surviving observed targets only.
Same-wiki share uses returned positions, zero if empty. Collision metrics
are conditional on an independently verified, exactly same-titled page in
the other wiki. They do not assume a common Wikidata identity.

The paired bootstrap resamples entire connected groups with replacement,
preserving repeated tasks and recomputing all denominators. Intervals use
10,000 percentile draws at seed 4123. They quantify query sampling variation,
not label bias or split uncertainty. Timed replays use a separate fixed
training-question panel. Their engine timers exclude startup and JSON
transport. No cache flush or host changes are made.
