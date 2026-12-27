#!/usr/bin/env python3
"""Opt-in inspector smoke test against an already opened local article endpoint."""
import argparse
import json
import math
import urllib.error
import urllib.parse
import urllib.request

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("url", help="Loopback article server origin, e.g. http://127.0.0.1:3018")
parser.add_argument("--model-label", help="Expected optional label returned by the server")
parser.add_argument("--weights", nargs=2, type=float, metavar=("LEXICAL", "MODEL"), help="Expected learned score weights")
args = parser.parse_args()
origin = args.url.rstrip("/")
assert urllib.parse.urlsplit(origin).hostname in ("localhost", "127.0.0.1", "::1")
url = origin + "/api/articles"

def post(endpoint, payload, error=False):
    req = urllib.request.Request(endpoint, data=json.dumps(payload).encode(),
                                 headers={"Content-Type":"application/json"})
    try:
        with urllib.request.urlopen(req, timeout=90) as r:
            assert not error
            raw = r.read()
            return json.loads(raw), len(raw)
    except urllib.error.HTTPError as exc:
        if error:
            assert exc.code == 400, (exc.code, exc.read())
            return
        raise

with urllib.request.urlopen(url, timeout=10) as r:
    info = json.load(r)
if args.model_label is not None:
    assert info.get("model_label") == args.model_label, info

cases = (
    {"query":"Marie Curie", "ranking":"learned", "quorum":"adaptive", "limit":5},
    {"query":"version large du SXGA+", "ranking":"learned", "quorum":"fixed", "limit":7},
    {"query":"version large du SXGA+", "ranking":"learned", "quorum":"adaptive", "limit":7},
    {"query":"pain", "ranking":"early", "quorum":"fixed", "limit":100},
    {"query":"Tour Eiffel Eiffel", "ranking":"fields", "quorum":"half", "limit":10},
    {"query":"solar eclipse", "ranking":"learned", "filters":{"phrase":"solar eclipse"}, "limit":3},
    {"query":"zqwxnonexistentzz", "ranking":"learned", "limit":10},
)
for req in cases:
    ordinary, _ = post(url, req)
    got, byte_count = post(url+"/inspect", req)
    result, insp = got["result"], got["inspection"]
    assert ordinary["hits"] == result["hits"]
    assert ordinary["terms"] == result["terms"]
    for key in ("minimum_match", "postings", "scored", "pruned", "forward_checked", "forward_reads"):
        assert ordinary["stats"][key] == result["stats"][key], key
    assert insp["quorum"]["minimum"] == result["stats"]["minimum_match"]
    assert insp["quorum"]["policy"] == req.get("quorum", "fixed")
    assert [t["term"] for t in insp["terms"]] == ordinary["terms"]
    assert sum(t["df"] for t in insp["terms"]) == result["stats"]["postings"]
    assert insp["query"] == req["query"]
    assert insp["tokens"]
    assert insp["stages"][0]["start_ms"] == 0
    assert insp["stages"][-1]["end_ms"] == result["stats"]["total_ms"]
    assert all(s["start_ms"] <= s["end_ms"] for s in insp["stages"])
    assert all(a["end_ms"]==b["start_ms"] for a,b in zip(insp["stages"],insp["stages"][1:]))
    if req.get("quorum")=="adaptive":
        eval_gate=insp["quorum"]["evaluation"]
        assert eval_gate["raw_fraction"]+eval_gate["offset"]==eval_gate["adjusted_fraction"]
        assert len(insp["quorum"]["input"]["values"])==len(insp["quorum"]["input"]["names"])==13
        assert eval_gate["minimum"]==max(1,min(len(insp["terms"]),math.floor(eval_gate["unrounded_count"]+0.5)))
    else:
        assert insp["quorum"]["evaluation"] is None and insp["quorum"]["input"] is None
    rows = insp["candidates"]
    assert len(rows)==min(50,insp["retained"])
    assert len({c["l1"]["id"] for c in rows})==len(rows)
    assert [c["l1_rank"] for c in rows]==list(range(1,len(rows)+1))
    assert all(a["l1"]["score"]>=b["l1"]["score"] for a,b in zip(rows,rows[1:]))
    assert byte_count < 512_000, byte_count
    if req["ranking"]=="learned":
        assert len(insp["l2_feature_names"])==37
        if args.weights is not None:
            assert insp["l2_weights"] == args.weights
        weights = insp["l2_weights"]
        ranked = sorted(rows,key=lambda c:c["l2_rank"])
        if insp["retained"]<=50:
            assert [c["l2_rank"] for c in ranked]==list(range(1,len(rows)+1))
            returned = [c for c in ranked if c["final_rank"] is not None]
            assert [c["l1"]["id"] for c in returned]==[h["id"] for h in result["hits"]]
            assert [c["l2_score"] for c in returned]==[h["score"] for h in result["hits"]]
        for candidate in rows:
            assert len(candidate["l2_features"])==37
            expected = weights[0] * candidate["l2_features"][1] + weights[1] * candidate["l2_margin"]
            assert math.isclose(expected, candidate["l2_score"], rel_tol=1e-6, abs_tol=1e-7)
    else:
        assert insp["l2_weights"] is None
        assert [c["l1"]["id"] for c in rows]==[h["id"] for h in result["hits"][:50]]
        assert all(c["l2_features"] is None and c["l2_rank"] is None for c in rows)
    print(f'{req["query"]}: {req["ranking"]} {req.get("quorum","fixed")}, quorum={insp["quorum"]["minimum"]}, retained={insp["retained"]}, trace={byte_count} B, parity OK')
for req in ({"query":"","ranking":"learned"}, {"query":"alpha","limit":101},
            {"query":"alpha","quorum":"adaptive","minimum_match":2}):
    post(url+"/inspect", req, error=True)
with urllib.request.urlopen(origin+"/", timeout=10) as r:
    assert 'id="pipeline-inspector"' in r.read().decode()
with urllib.request.urlopen(origin+"/articles.js", timeout=10) as r:
    assert "/api/articles/inspect" in r.read().decode()
print("Invalid requests and inspector assets: OK")
