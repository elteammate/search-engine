# Extractive article passages

Optional post-ranking snippet stage. API requests set `snippets` to
`off` (default: existing clients and retrieval benchmarks), `lexical`,
or `learned`. The article UI requests learned mode by default when the
model is installed; absent snippet models fall back to lexical. The first
ten final hits receive snippets where safe text is available. No new
ranking features, reordering, generation, or index build.

## Model

Human-only MIRACL within-article passage PairLogit fit, 128 depth-4 trees.
The prior snippet pilot compared T-REx-only, human-only and mixed fits.
Human-only was best on the internal human validation (MRR .8080 vs
mixed .8029), with public official-dev diagnostic MRR .8116 EN/.7825 FR
(earliest judged baseline .8192/.8048). Not a demonstrated universal quality
gain; selected here because the user asked to start with human passage
judgments rather than generated relation queries. The IDF vocabulary uses
the prior mixed experiment's train-only T-REx+MIRACL corpus, **not** human-only
IDF. Full provenance, source exclusions and evaluation:
`/hdd/search-engine/snippet-pilot-20261228/README.md`.

Install both `snippet_ranker.json` and `snippet_features.json` alongside
the article model directory's existing ranker/quorum/gate files.
`parity.json` tests Rust feature extraction and CatBoost numeric tree margins
against English and French reference fixtures. This is exact on those
fixtures, not a proof of Unicode-version equality for every possible input.

## Extractive display

Read only the top ten stored article bodies from the existing index.
Scan at most the first 1 MiB and bound candidate generation to roughly
1,024 visible passage windows; retain the earliest plus strongest lexical
matches (up to 64). The conservative parser strips strictly simple inline
link labels, reference tags, and emphasis; refuses unresolved markup,
templates, media links, tables and multiline blocks instead of expanding
template values or guessing missing facts. Longer visible paragraphs are
split into contiguous passage windows. Output at most 400 characters.
A source byte range identifies the entire containing raw paragraph, not
a one-to-one display-to-wikitext character map; the revision ID identifies
the stored snapshot. No claim of a faithful complete MediaWiki renderer.
Explicit current/latest queries omit snippets rather than imply freshness.
Per-hit extraction/read failure leaves no snippet and never fails a search.

The first six-query full-index smoke (English/French, two warm repeats per
mode, fixed retrieval and incumbent reranker) verified identical ranked
IDs with snippets off/learned/lexical. Learned and lexical returned visible
text in 108/120 warm hits (90%), all without unresolved raw syntax in the
returned snippet. Median measured per-query snippet stage, including top-ten
document reads, cleanup, extraction and learned scoring: 17.19 ms learned,
11.57 ms lexical. Off median full query 35.31 ms, learned 54.41 ms;
interleaved runs exhibited runtime noise. Not a statistically robust
throughput or quality evaluation. Some French passages were only loosely
related: the French Marie Curie article's birthplace is template-heavy and
the selected paragraph was about Nobel prizes. Real bilingual full-body
evidence assessment and a rendered passage sidecar are still needed.
The UI displays the stored revision's extractive passage, not an answer.

## Verification

Full Rust workspace tests, JS tests, release full-index CLI smoke, and
an isolated loopback HTTP test of actual model metadata, inspector snippet
timing and UI assets passed. No live service restart or master write from
this worktree. Source and detailed logs retained under
`/hdd/search-engine/snippet-pilot-20261228/integration-results/`.
