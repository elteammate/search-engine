"""Exercise the CLI and real web entry point on the bounded bilingual pilot."""
import argparse
import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory

from bench import check, fixed
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from smoke_articles import cli
from smoke_web_ui import serve


def run(args):
    model = ["--model", args.model]
    requests = [
        dict(query="What is the largest asteroid?", ranking="learned", limit=50),
        dict(query="histoire de la musique française", ranking="learned",
             quorum="adaptive", limit=7),
        dict(query="the treaty of versailles", ranking="fields",
             filters=dict(wiki="enwiki", edited_to="2025-01-01")),
        dict(query="the treaty of versailles", ranking="learned", filters=dict(
            phrase="the", exclude_phrase="of the", field="title")),
        dict(query="de la musique", ranking="bm25", minimum_match=2),
        dict(query="zyxnooverlapzyx"),
    ]
    reference = [fixed(r) for r in cli(args.reference, args.snapshot, requests, args.model)]
    with TemporaryDirectory() as tmp:
        bad = Path(tmp)/"corrupt.ab1"
        with args.directory.open("rb") as src:
            bad.write_bytes(src.read(65536))
        for path in (None, args.directory, Path(tmp)/"missing", bad):
            good = path == args.directory
            options = model + (["--blocks", path] if path else [])
            proc = subprocess.run([args.candidate, "search", args.snapshot, *options],
                                  input="".join(json.dumps(r)+"\n" for r in requests),
                                  text=True, capture_output=True, check=True, timeout=90)
            if path:
                check(("block directory: {" in proc.stderr) == good, "wrong fallback at CLI")
            check([fixed(json.loads(line)) for line in proc.stdout.splitlines()] == reference,
                  "CLI output changed")
            with serve(args.web, "--articles", args.snapshot, *options) as api:
                info = api("/api/articles")
                check(("blocks" in info) == good and info["model_budget"] == 50, "wrong web state")
                check([fixed(api("/api/articles", r)) for r in requests] == reference,
                      "loopback differs from reference")
                check("error" in api("/api/articles", dict(query="a a", minimum_match=2), status=400),
                      "minimum accepted beyond unique count")
            print("verified", path or "default", len(requests), "CLI + POST")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("reference", "candidate", "web", "snapshot", "model", "directory"):
        parser.add_argument(name, type=Path)
    run(parser.parse_args())
