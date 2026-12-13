"""Check browser-facing pages and compare every demo mode to rank batch, on loopback."""
import argparse
import math
from pathlib import Path

from ranking.common import BINARY, engine, read
from smoke_web_ui import serve

EXAMPLES = {"en": "When was quantum field theory developed?", "fr": "Que fait un trou noir?"}


def check_mode(api, plan, query, channel, run, weight):
    order = plan["rescore"]
    expected = {"blend": channel.get("blended"), "l2": channel.get("reranked", [None])[0],
                "none": channel}[order]["ids"]
    received = []
    for page in range(1, 1 + max(1, math.ceil(len(expected) / 10))):
        result = api("/api/rank", dict(query=query, plan=plan, page=page))
        assert result["plan"] == plan and result["page"] == page
        assert result["candidates"] == len(expected)
        assert result["timings"]["total_ns"] > 0
        assert len(result["items"]) <= 10
        if plan["source"] == "dense":
            assert result["matched"] is None and result["admitted"] is None
            assert result["timings"]["lexical_ns"] == 0
            if order == "none":
                assert result["timings"]["prepare_ns"] == 0
        else:
            assert result["matched"] == run["matched"] and result["admitted"] == run["admitted"]
        if plan["source"] == "hybrid":
            assert result["consumed"] == channel["consumed"]
        for item in result["items"]:
            h = item["hit"]
            assert item["rank"] == len(received) + 1
            assert channel["ids"][h["base_rank"] - 1] == h["id"]
            assert item["title"] and item["text"]
            assert item["url"].startswith(f'https://{plan["lang"]}.wikipedia.org/wiki/')
            for j, rank in enumerate(h["source_ranks"]):
                if rank is not None:
                    assert rank <= result["consumed"][j]
                    src = run if j == 0 else run["dense"]
                    assert src["ids"][rank - 1] == h["id"]
                assert (rank is None) == (h["cosine" if j else "lexical"] is None)
            if order == "blend":
                assert math.isclose(h["score"], h["relative"] + weight * h["margin"], abs_tol=1e-6)
            elif order == "l2":
                assert h["score"] == h["margin"]
            else:
                assert h["score"] == h["base_score"] and h["margin"] is None
            received.append(h["id"])
    assert received == expected, (plan, received[:10], expected[:10])
    return len(expected)


def smoke(root, binary):
    bundle = root / "bundle"
    config = read(bundle / "config.json")
    weight = config["blend"]
    checks, ids = 0, 0
    with serve(binary, "--rank-demo", bundle) as api:
        assert "Search Wikipedia passages" in api("/")
        assert "planFromControls" in api("/ranked.js") and ".finder" in api("/ranked.css")
        info = api("/api/rank")
        assert info["settings"]["blend"] == weight
        for lang, query in EXAMPLES.items():
            assert info[lang]["documents"] > 0 and info[lang]["dimensions"] > 0
            options = ["--gate", bundle / "quorum.json", "--dense", bundle / f"{lang}.dense",
                       "--l2", bundle / "l2-full.json"]
            with engine(root, lang, *options) as batch:
                controls = {"or": {}, "half": {"min_fraction": .5},
                            "boosted": {"quorum_margin": config["quorum_margin"]},
                            "recall": {"quorum_margin": config["recall_margin"]},
                            "equal_count": {"min_fraction": .5, "quorum_budget": True}}
                for admission, changes in controls.items():
                    cfg = dict(config["lexical"], **changes)
                    run = batch(query, runs=[cfg], hybrid=True, rerank=True,
                                blend=weight)["results"][0]
                    for source, channel in [("lexical", run), ("dense", run["dense"]),
                                            ("hybrid", run["union"])]:
                        if source == "dense" and admission != "or":
                            continue
                        for order in ("none", "l2", "blend"):
                            plan = dict(lang=lang, source=source, admission=admission, rescore=order)
                            ids += check_mode(api, plan, query, channel, run, weight)
                            checks += 1
                body = batch(query, runs=[{"title_weight": 0}])["results"][0]
                plan = dict(lang=lang, source="body", admission="or", rescore="none")
                ids += check_mode(api, plan, query, body, body, weight)
                checks += 1
                payload = dict(plan=plan, page=1, query=query)
                assert api("/api/rank", dict(payload, query="zzzzzzznosuchword"))["items"] == []
                for invalid in [dict(page=0), dict(page=11), dict(query="a " * 65),
                                dict(query="é" * 2049), dict(plan=dict(plan, rescore="blend")),
                                dict(plan=dict(plan, source="dense", admission="boosted"))]:
                    assert api("/api/rank", dict(payload, **invalid), status=400)["error"]
                api("/api/rank", dict(payload, plan=dict(plan, lang="other")), status=422)
    print(f"Matched {checks} complete HTTP orders and {ids} IDs to the batch engine")


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("root", type=Path, help="experiment directory containing bundle/")
    cli.add_argument("--binary", type=Path, default=BINARY.with_name("web-ui"))
    args = cli.parse_args()
    if not __debug__:
        cli.error("Run without -O to enable assertions")
    smoke(args.root, args.binary)
