"""Drive real v5 -> sidecar -> CLI and loopback page/API including exact backfill."""
import argparse
import json
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory

from smoke_web_ui import serve


def cli(binary, snapshot, requests, model=None):
    command = [binary, "search", snapshot]
    if model:
        command.extend(["--model", model])
    run = subprocess.run(command, check=True, text=True, capture_output=True,
                         input="".join(json.dumps(row) + "\n" for row in requests), timeout=180)
    return list(map(json.loads, run.stdout.splitlines()))


def exercise(binary, article, snapshot, requests, model=None):
    expected = cli(article, snapshot, requests, model)
    options = ["--model", model] if model else []
    with serve(binary, "--articles", snapshot, *options) as api:
        document = api("/")
        assert "Search options" in document and 'name="minimum_match"' in document
        assert 'id="applied"' in document and "edited_from" in api("/articles.js")
        assert ".searchline" in api("/articles.css")
        info = api("/api/articles")
        assert bool(info["model_budget"]) == bool(model)
        for req, row in zip(requests, expected, strict=True):
            response = api("/api/articles", req)
            assert response["hits"] == row["hits"]
            assert response["terms"] == row["terms"]
            for k in ("scored", "minimum_match", "pruned", "forward_checked", "forward_reads"):
                assert response["stats"][k] == row["stats"][k]
            filters = req.get("filters", {})
            if filters.get("phrase") or filters.get("exclude_phrase"):
                assert row["stats"]["pruned"] == 0
                assert row["stats"]["forward_checked"] >= len(response["hits"])
                if filters.get("field") == "title":
                    assert row["stats"]["forward_reads"] == 0
            for hit in response["hits"]:
                if "wiki" in filters:
                    assert hit["wiki"] == filters["wiki"]
                if ("edited_from" in filters or "edited_to" in filters) and not hit["edited_on"]:
                    assert filters.get("include_missing_dates")
                elif hit["edited_on"]:
                    assert filters.get("edited_from", "") <= hit["edited_on"] <= filters.get("edited_to", "9999-12-31")
            assert len({(r["wiki"], r["source_page_id"]) for r in response["hits"]}) == len(response["hits"])
        assert "error" in api("/api/articles", {"query": "", "limit": 10}, status=400)
        assert "error" in api("/api/articles", {"query": "echo echo", "minimum_match": 2}, status=400)
        assert "error" in api("/api/articles", {"query": "hi", "unknown": 42}, status=422)
        assert "error" in api("/api/articles", {"query": "a" * 32768}, status=413)
        for filters in ({"edited_from": "2023-02-29"}, {"edited_from": "2026-05-01", "edited_to": "2026-04-30"}):
            assert "error" in api("/api/articles", {"query": "Paris", "filters": filters}, status=400)
        if not model:
            assert "error" in api("/api/articles", {"query": "Paris", "ranking": "learned"}, status=400)
        assert "error" in api("/api/articles/0/source", status=404)
        first = expected[0]["hits"][0]["id"]
        text = api(f"/api/articles/{first}/source")
        assert isinstance(text, str) and text
    return info, expected


def fixture(web, article):
    with TemporaryDirectory() as tmp:
        root = Path(tmp)
        source = root / "docs.jsonl"
        original = root / "v5"
        snapshot = root / "sidecar"
        documents = [
            (10, "enwiki", 17, "Comet Comet", "Comet ice cold star", "2025-06-15T00:00:00Z"),
            (20, "frwiki", 17, "Comet Comet", "Comet ice cold star", "2025-06-15T23:59:59Z"),
            (30, "frwiki", 22, "Comet", "Comet ice X ice Y ice Z star star star ice star", None),
            (40, "enwiki", 93, "Comet", "Comet ice star", "2025-06-16T00:00:00Z"),
        ]
        source.write_text("".join(json.dumps(dict(id=i, title=title, text=text, url="",
            metadata=dict(source_wiki=wiki, source_page_id=page, last_edited_at=date))) + "\n"
            for i, wiki, page, title, text, date in documents))
        subprocess.run([web, "--build-index", source, original], check=True, timeout=30)
        before = {p.name: p.read_bytes() for p in original.iterdir()}
        cmd = [article, "build", original, snapshot, "--run-mib", "1", "--reserve-gib", "1"]
        subprocess.run(cmd + ["--runs-only"], check=True, timeout=30)
        assert not (snapshot / "manifest.json").exists()
        subprocess.run(cmd, check=True, timeout=30)
        subprocess.run([article, "check", snapshot, "--deep", "--samples", "4"], check=True, timeout=20)
        queries = [
            dict(query="comet", limit=2),
            dict(query="comet", filters=dict(edited_from="2025-06-15", edited_to="2025-06-15")),
            dict(query="comet", limit=2, filters=dict(phrase="ice star", field="body")),
            dict(query="comet", filters=dict(edited_to="2025-06-15", include_missing_dates=True, wiki="frwiki")),
            dict(query="comet", filters=dict(exclude_phrase="ice cold")),
            dict(query="comet", filters=dict(phrase="comet comet", field="title")),
            dict(query="comet", filters=dict(phrase="comet comet", exclude_phrase="ice cold")),
            dict(query="comet cold cold", quorum="fixed", minimum_match=2),
        ]
        info, rows = exercise(web, article, snapshot, queries)
        assert info["index"]["missing_dates"] == 1
        assert [[h["id"] for h in r["hits"]] for r in rows] == [
            [10, 20], [10, 20], [40, 30], [20, 30], [40, 30], [10, 20], [], [10, 20]]
        assert rows[2]["stats"]["forward_checked"] == 4
        assert rows[2]["stats"]["forward_reads"] == 4
        assert rows[6]["stats"]["forward_reads"] == 2
        assert rows[7]["stats"]["minimum_match"] == 2
        broken = subprocess.run([article, "search", snapshot],
            input='{"query":"comet","limit":2}\n{\n{"query":"comet","limit":2}\n', capture_output=True, text=True, timeout=10)
        assert broken.returncode and "request 2" in broken.stderr
        assert json.loads(broken.stdout)["hits"] == rows[0]["hits"]
        assert before == {p.name: p.read_bytes() for p in original.iterdir()}
        # Refusal happens before binding, including for a missing directory.
        reject = subprocess.run([web, "--articles", root / "does-not-exist"],
            env={**os.environ, "SEARCH_ADDR": "0.0.0.0:0"}, capture_output=True, text=True, timeout=10)
        assert reject.returncode and "requires a loopback address" in reject.stderr


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("web", type=Path)
    parser.add_argument("article", type=Path)
    parser.add_argument("--snapshot", type=Path)
    parser.add_argument("--model", type=Path)
    args = parser.parse_args()
    if not args.snapshot:
        fixture(args.web, args.article)
    else:
        queries = [
            dict(query="Marie Curie", limit=10),
            dict(query="histoire de France", limit=5,
                 filters=dict(wiki="frwiki", edited_from="2024-01-01", phrase="histoire de France", field="title")),
            dict(query="quantum mechanics", ranking="bm25", quorum="half"),
        ]
        if args.model:
            queries.append(dict(query="Marie Curie", limit=10, ranking="learned"))
            queries.append(dict(query="tour Eiffel", limit=5, ranking="learned", quorum="adaptive",
                                filters=dict(phrase="tour Eiffel", field="title")))
        info, rows = exercise(args.web, args.article, args.snapshot, queries, args.model)
        print(json.dumps(info, sort_keys=True))
        for req, row in zip(queries, rows, strict=True):
            print(req["query"], len(row["hits"]), [(h["wiki"], h["title"]) for h in row["hits"][:3]])
            assert row["hits"]
    print("Article CLI and loopback HTTP checks passed")


if __name__ == "__main__":
    main()
