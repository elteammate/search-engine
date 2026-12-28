# Article ranking inspector

Enable **Inspect full ranking pipeline** in Search options, then search.
The same response includes results and bounded observations from that execution.
The normal search endpoint and lightweight response are unchanged.

POST `/api/articles/inspect` accepts the same JSON as `/api/articles`, returning
`{result, inspection}`:

- Original query and ordered analyzed tokens, distinct terms with global
  document frequencies and IDFs. Payload bytes are logical encoded spans,
  not physical I/O counters.
- Actual selected quorum and minimum. Adaptive mode includes its 13 inputs,
  raw regression margin, offset, adjusted match fraction, unrounded word
  threshold and final rounded/clamped threshold. Fixed/half do not evaluate
  the adaptive model.
- Wall-clock stages from the same query execution, including context,
  admission/L1 traversal/scoring, final eligibility and pool finalization,
  L2 feature extraction/scoring/sort, snapshot overhead and output materialization.
  The existing measured finalization duration splits the collection interval;
  no separate query is replayed. Network, JSON serialization and browser
  rendering are not measured.
- Actual first-stage order, before reranking. Only the first 50 L1 candidates
  are included in the inspector even if a lexical query requests more.
  The retained count and candidate budget are not capped by the inspector.
  In the learned case, each recorded candidate includes all 37 model inputs,
  raw margin, weighted score, L2 rank before truncation and whether/where
  it appears in returned results.

Admission counts include lossless predicate prechecks before exact forward
eligibility, when applicable. They are not a count of final filtered hits.
If blocks are enabled, work counts are included from the actual block path.
No exhaustive per-posting trace is captured.

Run the local parity/check script against a test listener using the same
snapshot and model as normal search:

```sh
python3 scripts/test_ranking_inspector.py http://127.0.0.1:3018
```
