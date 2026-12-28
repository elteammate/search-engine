# Experimental session reranking

Optional L3, after the learned L2 and before truncating results or calculating
snippets. It never expands the L2 pool or bypasses explicit query filters. Hit
scores remain the unmodified L2 scores; inspect the L3 score/rank separately.

## Enable

Add `--personalization PATH_TO_BUNDLE` to the article-server launch, alongside
`--model` and the existing arguments. The optional bundle is external to the
repository, because it includes snapshot-bound data:

- `config.json`, `snapshot-manifest.json`
- `history_queries.json`, `history_plus_categories.json` (native tree ensembles)
- `categories-dictionary.jsonl`, `category-docs.bin`, `html-entities.json`

On the research sandbox, the current full 25 MB bundle is at
`/hdd/search-engine/session-personalization-integration-20261228/bundle`.
A different index manifest is rejected at startup. Rebuild with
`scripts/export_personalization.py --help` and the saved query/category pilots.
Do not silently reuse a mismatched snapshot.

The UI advertises the opt-in toggle only if the bundle is loaded. It begins
off, including after page reload. Search queries enter history only after a
successful enabled search; a click enters history when a result title or
Stored text link is opened. Displaying a result is not a click. No cookies,
localStorage, account profile or server-side session records. Disable or
clear to erase the in-memory history; other tabs are independent. Only the
request's active prior queries and real click IDs/ages are transmitted.

## Models and coverage

A prior query profile uses NFKC/casefold tokens, overlap/title/language signals,
and exponential age decay with 180 s time constant. A click profile adds
one total category weight spread by inverse category document frequency, decays
with the same time constant, and compares the candidate's categories with
the weighted profile and latest click. Explicit English/French category
names are edition-scoped, maintenance categories filtered, and template
inferred membership is absent. The two model schemas have 19 and 28 features
respectively. Selected pilot lambda=1 for both: stable model order with
original L2 order breaking ties. Neither direct-feedback oracle model is used.

The snapshot-bound sidecar covers 207,416 original pilot documents. For other
articles, the server may extract explicit local raw-wikitext categories within
the cold-read budget (12 docs/request, 4 MiB/doc, 1024 categories/doc),
then cache at most 2048 additional documents. If the complete membership set
for clicked and candidate articles cannot be obtained within these limits,
or clicked docs have no categories, the separately trained query-history-only
model runs instead. Membership absence is not fabricated. Inspector reports
mode, fallback reason, cache/cold read counts, measured latency, category
profile weights, and all actual model input vectors. No prior queries means
exact baseline order; a non-learned ranker also stays unchanged.

JSON API: optionally add
`"session":{"queries":[{"query":"earlier query","age_seconds":30}],"clicks":[{"doc_id":123,"age_seconds":24}]}`.
Each history list is limited to 16 entries and 30 min of age, queries to
8192 total UTF-8 bytes and 2048 each. Malformed/oversized history is rejected.

## Evidence and limitations

Original experiment used synthetic search sessions and target articles as
oracle prior opens. On that held-out split, query-history model MRR was .8134;
history+categories .8410, but no improvement for novel targets. These are
not real-user click metrics or evidence that arbitrary sessions improve.
Different L2 scores/candidate distributions can shift performance; compare
on held-out real sessions before enabling by default. The bounded sidecar means
arbitrary queries may use the query-only model even after real clicks.

Full-index smoke on "pamparama acuta range" with recorded prior test-session
queries and target click IDs (test fixture only): baseline 131.1 ms, L3 query
history .383 ms, L3 category .576 ms (50 candidates, 51/51 membership hits).
Normal and inspected personalized results matched exactly; disabled/no
history result lists matched. Both feature arrays matched the original
Python calculation exactly for all 50 candidates, with maximum native versus
CatBoost margin differences 1.78e-15 and 4.44e-16 respectively, and identical
ranks. See the durable verification reports and
`scripts/verify_personalization.py`. This is a smoke measurement, not a
controlled benchmark; category cold-path latency is separate.
