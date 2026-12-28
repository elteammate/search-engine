"""Exercise the real web-ui CLI and HTTP routes. No downloads or default index."""

import argparse
from contextlib import contextmanager
import http.client
import json
import os
from pathlib import Path
import re
import select
import signal
import subprocess
import tempfile
import time


@contextmanager
def serve(binary, source, *args, **settings):
    """Bind a fresh loopback port and stop only the child we started."""
    env = {k: v for k, v in os.environ.items() if not k.startswith("SEARCH_AUX_")}
    env.update(SEARCH_ADDR="127.0.0.1:0", TOKIO_WORKER_THREADS="2", **settings)
    with subprocess.Popen([binary, source, *args], env=env, stderr=subprocess.PIPE) as child:
        try:
            log = b""
            deadline = time.monotonic() + 300
            while not (match := re.search(rb"Search UI: http://127\.0\.0\.1:(\d+)\n", log)):
                remaining = deadline - time.monotonic()
                if remaining <= 0 or not select.select([child.stderr], [], [], remaining)[0]:
                    raise TimeoutError(log.decode())
                chunk = os.read(child.stderr.fileno(), 4096)
                if not chunk:
                    raise RuntimeError(log.decode())
                log += chunk
            port = int(match[1])

            def request(path, payload=None, status=200):
                conn = http.client.HTTPConnection("127.0.0.1", port, timeout=30)
                try:
                    if payload is None:
                        conn.request("GET", path)
                    else:
                        conn.request("POST", path, json.dumps(payload),
                                     {"Content-Type": "application/json"})
                    response = conn.getresponse()
                    body = response.read()
                    assert response.status == status, (path, response.status, body[:200])
                    if response.getheader("Content-Type").startswith("application/json"):
                        return json.loads(body)
                    return body.decode()
                finally:
                    conn.close()

            yield request
        finally:
            if child.poll() is None:
                child.send_signal(signal.SIGINT)
                try:
                    child.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait()


ASTRONOMY = 'load(CONTENT, "astronomy", NONE)'
LONG_TEXT = "Astronomy history physics café. " + "λ" * 310


def check_fixture(api, disk):
    assert "Query editor" in api("/") and "Wikipedia search lab" in api("/search")
    assert "runQuery" in api("/playground.js") and "body" in api("/playground.css")
    info = api("/api/playground")
    assert info["wiki"] == "enwiki" and info["documents"] == 4
    assert info["worker"] == "query-worker" and not info["auxiliary"]["enabled"]
    assert info["fields"] == [{"name": "title", "terms": 4}, {"name": "content", "terms": 6}]
    if disk:
        ranked = api("/api/search?q=astronomy", status=501)
        assert "unavailable" in ranked["error"]
    else:
        ranked = api("/api/search?q=astronomy")
        assert ranked["indexed"] == 4
        # Title boost followed by three tied hits in input order.
        assert [r["id"] for r in ranked["results"]] == [1, 42, 11, 4294967295]
        assert ranked["results"][1]["metadata"]["revision_id"] == 1777
        assert ranked["results"][1]["snippet"] == LONG_TEXT[:300]
    assert api("/api/documents/42/raw") == LONG_TEXT
    assert api("/api/documents/0/raw", status=400)["error"] == "Document ID must be nonzero"
    assert api("/api/documents/2/raw", status=404)["error"] == "Document not found"

    request = dict(script=ASTRONOMY, level="full", batch_size=1, result_limit=2)
    run = api("/api/query", request)
    assert run["error"] is None and run["result_count"] == 2 and run["truncated"]
    assert run["trace_complete"] and run["replayable"]
    assert not {"results", "trace_json"} & run.keys()
    assert set(run["timings"]) == {"build_ms", "plan_ms", "execute_ms", "total_ms", "queue_ms"}
    assert run["plan"]["nodes"][0]["estimated_docs"] == 4
    assert run["execution_plan"]["nodes"][0]["recorded"]
    base = f"/api/runs/{run['id']}"
    assert [r["id"] for r in api(base + "/results")["items"]] == ["1", "11"]
    assert api(base + "/results?page=10&size=1")["items"][0]["title"] == "Café"
    assert api(base + "/results?q=CAF%C3%89")["total"] == 1
    assert api(base + "/results?size=0", status=400)["error"]
    # The lookahead document is visible to the cursor, but absent from result pages.
    assert api(base + "/storage?physical=0")["observed"] == 3
    assert api(base + "/timeline?pixels=64")["total"] > 0
    assert api(base + "/events?size=1")["items"][0]["thread_name"] == "query-worker"
    trace = api(base + "/export")
    assert trace["level"] == "full" and len(trace["records"]) == run["recording"]["count"]
    assert trace["records"][0] == api(base + "/record/0")
    assert api(base + "/record/99999", status=404)["error"]

    all_hits = api("/api/query", dict(script=ASTRONOMY, level="trace"))
    assert not all_hits["truncated"] and not all_hits["replayable"]
    rows = api(f"/api/runs/{all_hits['id']}/results")["items"]
    assert [r["id"] for r in rows] == ["1", "11", "42", "4294967295"]
    assert rows[2]["snippet"] == LONG_TEXT[:260]
    errors = []
    for script, stage in [('load(TITLE,"rust",POSITIONS)', "planner"), ("let =", "language")]:
        failed = api("/api/query", dict(script=script, level="profile"))
        assert failed["error"]["stage"] == stage and failed["result_count"] == 0
        errors.append(failed["error"])
    assert "expired" in api(base + "/results", status=410)["error"]
    assert "Batch size" in api("/api/query", dict(request, batch_size=0), status=400)["error"]

    script = f'({ASTRONOMY} | load(TITLE,"rust",NONE)).and_not(load(CONTENT,"history",NONE))'
    exclusion = api("/api/query", dict(script=script, level="profile", result_limit=2))
    remaining = api(f"/api/runs/{exclusion['id']}/results")["items"]
    assert exclusion["error"] is None and not exclusion["truncated"]
    assert [r["id"] for r in remaining] == ["1", "4294967295"]
    # Compare stable response fields across processes, excluding run IDs and timings.
    keys = ("plan", "plan_text", "result_count", "truncated", "trace_complete", "replayable")
    plans = [{k: summary[k] for k in keys} for summary in (run, all_hits, exclusion)]
    return info, ranked, rows, remaining, plans, errors


def fixture(binary, baseline):
    with tempfile.TemporaryDirectory() as temp:
        source = Path(temp) / "input.jsonl"
        index = Path(temp) / "index"
        docs = [
            (42, "Science", LONG_TEXT),
            (1, "Astronomy", "Science astronomy physics."),
            (11, "Café", "Science history astronomy."),
            (4294967295, "Rust", "Café astronomy science."),
        ]
        with source.open("w", encoding="utf-8") as output:
            for doc_id, title, text in docs:
                print(json.dumps({
                    "id": doc_id, "title": title, "text": text,
                    "url": "https://en.wikipedia.org/wiki/" + title,
                    "metadata": {"revision_id": 1777},
                }), file=output)
        with serve(binary, source) as api:
            ram = check_fixture(api, disk=False)
        invalid = subprocess.run([binary, "--build-index", source, index, "extra"],
                                 capture_output=True, timeout=10)
        assert invalid.returncode and not index.exists()
        subprocess.run([binary, "--build-index", source, index], check=True, timeout=30)
        if baseline:
            with serve(baseline, source) as api:
                assert check_fixture(api, disk=False) == ram
            old = Path(temp) / "old"
            subprocess.run([baseline, "--build-index", source, old], check=True, timeout=30)
            assert {p.name: p.read_bytes() for p in old.iterdir()} == {
                p.name: p.read_bytes() for p in index.iterdir()}
            with serve(binary, old) as api:
                disk = check_fixture(api, disk=True)
            with serve(baseline, index) as api:
                assert check_fixture(api, disk=True) == disk
        source.unlink()
        with serve(binary, index) as api:
            check_fixture(api, disk=True)
        with serve(binary, index, SEARCH_AUX_TERMS="content:history", SEARCH_AUX_MIN_DF="0.5") as api:
            assert api("/api/playground")["auxiliary"]["prepared"] == ["content:history"]
            script = ASTRONOMY + '.and_not(load(CONTENT,"history",NONE))'
            run = api("/api/query", dict(script=script, level="profile"))
            assert "[complement]" in run["plan_text"] and run["result_count"] == 2
        check_recovery(binary, baseline or binary, Path(temp))
    print("Temporary corpora passed CLI and HTTP checks")


def check_recovery(binary, builder, root):
    """Resume saved runs against a tiny store with lists over the 32-ID cutoff."""
    source = root / "common.jsonl"
    reference = root / "reference"
    recovery = root / "recovery"
    plan = root / "plan.json"
    ids = [n * n for n in range(1, 34)]
    with source.open("w", encoding="utf-8") as output:
        for doc_id in reversed(ids):
            print(json.dumps(dict(id=doc_id, title="Common", text="word", url="")), file=output)
    subprocess.run([builder, "--build-index", source, reference], check=True, timeout=30)
    source.unlink()
    recovery.mkdir()
    for name in ("documents.idx", "documents.zst"):
        (recovery / name).write_bytes((reference / name).read_bytes())
    inputs = json.loads((reference / "manifest.json").read_bytes())
    saved = {}
    for field, token in [("title", "common"), ("content", "word")]:
        name = f"{field}-source-0.run"
        inputs[field] = [name]
        (recovery / name).write_text("".join(f"{token}\t{n}\n" for n in ids), encoding="ascii")
        saved[name] = (recovery / name).read_bytes()
    plan.write_text(json.dumps(inputs), encoding="utf-8")
    subprocess.run([binary, "--resume-index", recovery, plan], check=True, timeout=30)
    assert saved | {p.name: p.read_bytes() for p in reference.iterdir()} == {
        p.name: p.read_bytes() for p in recovery.iterdir()}
    with serve(binary, recovery) as api:
        script = 'load(TITLE,"common",NONE) & load(CONTENT,"word",NONE)'
        run = api("/api/query", dict(script=script, level="profile", result_limit=32, batch_size=7))
        assert run["error"] is None and run["truncated"]
        rows = api(f"/api/runs/{run['id']}/results")["items"]
        assert [row["id"] for row in rows] == list(map(str, ids[:32]))


def smoke_existing(binary, directory):
    if not (directory / "manifest.json").is_file():
        raise ValueError("Expected an existing English/French index directory")
    with serve(binary, directory) as api:
        check_existing(api)


def check_existing(api):
    info = api("/api/playground")
    assert info["wiki"] == "enwiki+frwiki" and not info["auxiliary"]["enabled"]
    print(info)
    for term, lang in [("astronomy", "en"), ("ÉLECTROMAGNÉTISME", "fr")]:
        script = f'load(TITLE,"{term}",NONE).limit(3)'
        run = api("/api/query", dict(script=script, level="profile", result_limit=3, batch_size=3))
        assert run["error"] is None and not run["truncated"] and 1 <= run["result_count"] <= 3
        rows = api(f"/api/runs/{run['id']}/results?size=3")["items"]
        assert any(r["url"].startswith(f"https://{lang}.wikipedia.org/") for r in rows)
        print(term, [(r["id"], r["title"]) for r in rows])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--baseline", type=Path, help="also compare bytes and cross-open fixture indexes")
    mode.add_argument("--read-only-index", type=Path, help="only two bounded queries on an existing index")
    args = parser.parse_args()
    if not __debug__:
        parser.error("Run without -O to enable assertions")
    if args.read_only_index:
        smoke_existing(args.binary, args.read_only_index)
    else:
        fixture(args.binary, args.baseline)
