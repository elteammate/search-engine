# Can MIRACL judgments be used with these Wikipedia articles?

**Decision for this checkpoint** — keep MIRACL as a passage benchmark. A
four-query identity check succeeded, but relevance on a newer page still
needs verification. Use any projected positives only as a separately tagged
proxy. Collect independent page judgments for the product evaluation.
[The evaluation plan](evaluation.md) specifies how to keep the tasks apart.

## What the labels measure

[MIRACL's authors](https://aclanthology.org/2023.tacl-1.63.pdf) describe
monolingual queries and binary passage judgments by native speakers. They
pooled a shallow set from an ensemble and also reassessed projected candidates
from Mr. TyDi in overlapping languages including English. Coverage is incomplete.
The [official corpus schema](https://huggingface.co/datasets/miracl/miracl-corpus/blob/main/README.md)
describes plain text segmented using WikiExtractor. A passage ID `X#Y` groups
passages of the same article by `X`, with `Y` the passage ordinal. The schema
does not guarantee that `X` is a current Wikipedia page ID. Treat query IDs as
opaque strings, including any `#`.

The [project's corpus and topics tables](https://github.com/project-miracl/miracl)
link the dated source dumps and give the collection sizes. The [official topic
card](https://huggingface.co/datasets/miracl/miracl/blob/main/README.md)
distinguishes assessed negatives from other retrieval results.

| Wiki | MIRACL source | Passages | Articles | Train queries | Dev queries |
| --- | --- | ---: | ---: | ---: | ---: |
| EN | 2019-02-01 | 32,893,221 | 5,758,285 | 2,863 | 799 |
| FR | 2022-03-01 | 14,636,953 | 2,325,608 | 1,143 | 343 |

### Why a negative passage cannot label a whole article

I counted only the two public **training** qrels files at revision
`5be20db9509754dadad47689368639fcec739c00`. No development or test
judgments were used. A parent here is one distinct `(query, X)` pair
within a language. Mixed means both a judged positive and a judged negative
passage under that parent for that query.

| Wiki | Judged pairs | Positive passages | Positive parents | Mixed parents | Queries with a mixed parent | Queries with exactly one positive passage | With none |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| EN | 29,416 | 7,899 | 6,372 | 2,171 | 1,877 | 882 | 0 |
| FR | 11,426 | 2,321 | 1,994 | 777 | 699 | 491 | 0 |

Passages from the same article had opposite labels for the same query in
2,171 of the 6,372 positive EN parents and 777 of 1,994 FR parents.
A negative passage gives no verdict on the rest
of its article. For the proxy, collapse multiple positives to one binary
gain per mapped query and page. Retain the passage IDs, conflicting grades
and projection provenance. Leave negative-only, unjudged and ambiguous pages
unknown until a page assessor judges them.

## Local snapshot

The existing `/hdd/search-engine/wikipedia-en-fr-unicode-v1/index` opened
once with the release `web-ui`. Its version 5 manifest reports 10,031,579
articles, 2,132,880 title terms in three shards and 95,223,115 content terms
in 98 shards. Analyzer ID is `uax29-17-nfkc-18-casefold-16-v1`. The adjacent
`combined-source.json` records EN 7,249,099 and FR 2,782,480 from 2026-10-01
dumps. [The combiner](../scripts/combined_wikipedia.py) assigns new sequential
IDs, EN first, and retains the wiki and source page ID in metadata. Article
text includes MediaWiki markup.

| Small input | Bytes if fetched | SHA-256 |
| --- | ---: | --- |
| [EN train qrels](https://huggingface.co/datasets/miracl/miracl/resolve/5be20db9509754dadad47689368639fcec739c00/miracl-v1.0-en/qrels/qrels.miracl-v1.0-en-train.tsv) | 589,618 | `d4fbfb2d0a49541b93c3ff7cfd3d9fcf5973d887b8f7b5bf385f0d2921ca205e` |
| [FR train qrels](https://huggingface.co/datasets/miracl/miracl/resolve/5be20db9509754dadad47689368639fcec739c00/miracl-v1.0-fr/qrels/qrels.miracl-v1.0-fr-train.tsv) | 283,176 | `f3c04f12f6cb2f68ccf2887e1833577b89a2983856f65c0520ef071bf342f774` |
| Local `index/manifest.json` | local | `80982a1d1d752b873d69a59ee80245134b2d85f3f70e0f04f9ee6dd876aa0d0a` |
| Local `combined-source.json` | local | `09b18925b2ae56f7937c084e16e865d9de43f4409319dd90a04513a022727afd` |

### Bounded identity check

For each language I took the first two single-positive queries among the
first 32 training rows in [this repack](https://huggingface.co/datasets/hotchpotch/miracl-hf-unified/blob/main/README.md)
at served revision `21ad00eb467639e927b5badb7c49f4947c6c24ca`. I used its
zero-based row offsets to look up titles and checked the exact positive
passage ID for each query against the pinned official qrels. The repack
provides lookup metadata only. Its offsets have no meaning in the engine.

The four probes used **known positive title words** in a conjunction, omitting
“of”. This checks whether a plausible parent can be located. It measures no
retrieval quality on the original questions. I inspected at most three rows
per probe and checked language, title (NFC with underscores replaced by spaces,
case and accents preserved), source page ID as a hypothesis, and revision
metadata. None of the four probes hit the result cap.

| Wiki | Query row / corpus row | Query ID | Positive ID | Source title | Local ID | Wiki page ID | Local revision / UTC edit date |
| --- | --- | --- | --- | --- | ---: | ---: | --- |
| EN | 0 / 11048467 | `1` | `2078963#10` | History of quantum field theory | 541875 | 2078963 | 1352958672 / 2026-05-07 |
| EN | 4 / 16722680 | `7` | `16028377#0` | Dialect Test | 2034789 | 16028377 | 1373269710 / 2026-09-05 |
| FR | 4 / 1820190 | `3114283#0` | `12150555#1` | Takamanda | 9280536 | 12150555 | 231010590 / 2025-11-28 |
| FR | 7 / 198218 | `9315246#0` | `351429#2` | Ștefan Kovács | 7383975 | 351429 | 239022491 / 2026-08-28 |

- **Identity coverage** was 2/2 positive parents and 2/2 queries in each
  language. Each had exactly one positive passage. All four titles and
  putative page IDs agreed in the correct wiki. “Ștefan Kovács” also occurred
  in English. “Takamanda” yielded three hits, including another French page.
- **Version drift** was present for 4/4 matches by date. All local revisions
  postdate the MIRACL dumps. Exact passage survival, answer equivalence and
  current page relevance remain unchecked. The tiny sample favors easy
  single-positive lookups. It cannot estimate population coverage or establish
  that the page ID hypothesis holds generally.
- **Service check** on the same startup used two more title queries.
  `astronomy` returned IDs 97, 1121, 6665 and `ÉLECTROMAGNÉTISME` returned
  7251569, 8758871. All six requests used Profile, batch 3 and cap 3. The
  service stopped after the check. All 104 directory entries had the same
  names, inodes, sizes, mtimes and ctimes before and after. Only the two
  small local metadata files above were hashed.

## Next alignment decision

Before using any projection, budget a separate training-only audit. The
following are proposed acceptance criteria for a **proxy**, independent of
the four examples.

1. Freeze 100 queries per language by ascending `H("audit-v1", language, qid)`
   as [defined in the protocol](evaluation.md#freeze-the-splits), excluding
   these four inspected groups. Include all their judged passages and report
   single/multiple positives separately. Keep these audit groups in training.
2. Build a versioned crosswalk independently of the search systems under test.
   Start from the original passage metadata and source dump identity. Check
   `(wiki, source_page_id)` against a snapshot inventory. Verify whether `X`
   can represent that ID. Confirm titles against the correct dump and consult
   same-wiki redirect and move history for disagreements. Distinguish exact,
   renamed, redirected, split/merged, disambiguation, deleted, ambiguous,
   unavailable and unmapped cases. Never pick the first token match. Exclude
   unresolved mappings from proxy gains and retain them in coverage counts.
3. Record original passage and title hashes, local article and revision IDs,
   mapping method and confidence. Compare normalized passage text with a
   versioned plain-text extraction of the current page. Record exact
   containment and best token overlap as diagnostics. Have bilingual or
   language-matched humans verify evidence survival on a fixed random sample
   of at least 50 distinct positive parents per language plus all ambiguous
   cases. Track changed answers separately from cosmetic rewrites.
4. Report matched positive passages / all positives, unique matched positive
   parents / all positive parents, queries with at least one match / all
   sampled queries, queries with all positives, and confirmed evidence
   survival. Include raw counts, 95% intervals resampling query groups and
   coverage by drift class.
   Report conditional mapped scores separately from end-to-end coverage with
   zero-match queries retained. Do not silently discard hard queries.
5. Require at least 90% unique positive-parent coverage, 90% query coverage
   and 90% confirmed survival among the random checks **in each language**
   before exploratory page projection. If uncertainty spans a threshold,
   extend the audit or defer projection. These gates are proposed design
   choices. The four examples do not qualify.

On failed or inconclusive alignment, evaluate the original MIRACL passages
separately using their exact titles, texts, `X#Y` identifiers, language
collections, qrels and reserved splits. Use its official nDCG@10 and Recall@100
protocol. Arrange a separate disk and compute budget before obtaining the
corpora. Continue the newer article benchmark with native page assessments.
Keep passage and page results in separate tables.

## Reproduce the evidence

Run from the repository root. The two optional network commands read small
public training files and preview responses in memory. They require Python 3,
no Hugging Face credentials or dataset installation. Check the printed hashes
against the table. The preview endpoint serves the current revision. If its
revision changes, stop and retain the recorded sample above.

### Count official judgments

```sh
python3 -B - <<'PY'
import collections, hashlib, urllib.request
ref = "5be20db9509754dadad47689368639fcec739c00"
for lang in ("en", "fr"):
    url = f"https://huggingface.co/datasets/miracl/miracl/resolve/{ref}/miracl-v1.0-{lang}/qrels/qrels.miracl-v1.0-{lang}-train.tsv"
    with urllib.request.urlopen(url, timeout=20) as response:
        data = response.read(700001)
    assert len(data) <= 700000
    print(lang, len(data), hashlib.sha256(data).hexdigest())
    labels = collections.defaultdict(set)
    positive = collections.Counter()
    queries, seen = set(), set()
    for line in data.decode().splitlines():
        q, _, pid, y = line.split()
        article, passage = pid.rsplit("#", 1)
        assert y in ("0", "1") and (q, pid) not in seen
        seen.add((q, pid))
        queries.add(q)
        labels[q, article].add(y)
        positive[q] += int(y)
    parents = {pair for pair, grades in labels.items() if "1" in grades}
    mixed = {pair for pair, grades in labels.items() if len(grades) > 1}
    print("queries, judgments, positives, positive parents, mixed pairs, mixed queries, one positive, zero positive")
    print(len(queries), len(seen), sum(positive.values()), len(parents), len(mixed),
          len({q for q, _ in mixed}), sum(n == 1 for n in positive.values()), sum(n == 0 for n in positive.values()))
PY
```

### Recover the four source titles

```sh
python3 - <<'PY'
import json
from urllib.parse import urlencode
from urllib.request import urlopen
from hashlib import sha256
SRC='5be20db9509754dadad47689368639fcec739c00'
REV='21ad00eb467639e927b5badb7c49f4947c6c24ca'
def preview(config,offset,length):
    url = 'https://datasets-server.huggingface.co/rows?'+urlencode(dict(dataset='hotchpotch/miracl-hf-unified',config=config,split='train',offset=offset,length=length))
    with urlopen(url, timeout=12) as r:
        assert r.headers.get('X-Revision')==REV
        d=r.read(64001)
        assert len(d)<=64000
        return [row['row'] for row in json.loads(d)['rows']]
for lang in ('en','fr'):
    url=f'https://huggingface.co/datasets/miracl/miracl/resolve/{SRC}/miracl-v1.0-{lang}/qrels/qrels.miracl-v1.0-{lang}-train.tsv'
    with urlopen(url,timeout=15) as r:
        data=r.read(700001)
        assert len(data)<=700000
        print(lang,len(data),sha256(data).hexdigest(),flush=True)
        positives={}
        for line in data.decode().splitlines():
            qid,_,docid,label=line.split()
            if label=='1': positives.setdefault(qid,[]).append(docid)
    found=0
    for i,row in enumerate(preview(lang+'_queries',0,32)):
        if len(row['positives'])!=1: continue
        qid=str(row['query_id'])
        offset=row['positives'][0]
        metadata=preview(lang+'_corpus',offset,1)[0]
        print(lang,i,qid,offset,metadata['docid'],metadata['title'],positives.get(qid),flush=True)
        assert positives.get(qid)==[metadata['docid']]
        found+=1
        if found==2: break
PY
```

### Reproduce the local smoke check

Use the release binary from the [verification steps](engine-foundation.md#reproduce-the-checks).
This is **optional** and has significant startup memory and I/O costs.
Check headroom and avoid overlapping another large startup. This command
requires `zstd` on PATH. It imports just the existing provenance reader after
checking that the pipeline's optional environment override is absent. It
does not run the download/build pipeline. No auxiliary lists are enabled.
The two-query `--read-only-index` mode of the smoke script is a shorter
alternative. The following single startup already includes those probes.

```sh
index=/hdd/search-engine/wikipedia-en-fr-unicode-v1/index
df -h "$index" /tmp
free -h
sha256sum "$index/manifest.json" "$index/../combined-source.json"
nice -n 10 python3 -B -u - <<'PY'
import json, os, unicodedata
from pathlib import Path
from scripts.smoke_web_ui import serve, check_existing
# The pipeline has an optional runtime environment override on import.
assert not Path("/tmp/search-engine-runtime-network.json").exists()
from scripts.combined_wikipedia import indexed_document

index = Path("/hdd/search-engine/wikipedia-en-fr-unicode-v1/index")
binary = Path(os.environ["CARGO_TARGET_DIR"]) / "release/web-ui"
def snapshot():
    return {p.name: (s.st_ino, s.st_size, s.st_mtime_ns, s.st_ctime_ns)
            for p in index.iterdir() for s in [p.stat()]}
before = snapshot()
assert "manifest.json" in before
probes = [
    ("en", "1", "2078963#10", "History of quantum field theory"),
    ("en", "7", "16028377#0", "Dialect Test"),
    ("fr", "3114283#0", "12150555#1", "Takamanda"),
    ("fr", "9315246#0", "351429#2", "Ștefan Kovács"),
]
def key(title):
    return unicodedata.normalize("NFC", title.replace("_", " "))
with serve(binary, index) as api:
    check_existing(api)
    for lang, qid, pid, title in probes:
        words = [w for w in title.split() if w != "of"]
        loads = " & ".join(f'load(TITLE,"{w}",NONE)' for w in words)
        req = dict(script=f"({loads}).limit(4)", level="profile", result_limit=3, batch_size=3)
        run = api("/api/query", req)
        assert run["error"] is None
        rows = api(f"/api/runs/{run['id']}/results?size=3")["items"]
        print(lang, qid, pid, "capped", run["truncated"], [(r["id"], r["title"]) for r in rows])
        for r in rows:
            if not r["url"].startswith(f"https://{lang}.wikipedia.org/"):
                continue
            d = indexed_document(index, int(r["id"]))
            assert d["title"] == r["title"] and d["url"] == r["url"]
            m = d["metadata"]
            print(r["id"], m["source_wiki"], m["source_page_id"], m["revision_id"],
                  m["last_edited_at"], "title", key(title) == key(d["title"]),
                  "ID hypothesis", str(m["source_page_id"]) == pid.split("#")[0])
assert snapshot() == before
print("Unchanged directory entries:", len(before))
PY
```
