"""Tiny deterministic plumbing check. No quality claim, real dump or network."""
import argparse
import json
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import numpy as np

from collection import check, digest, save, write_rows
import evaluate
import fit
from experiment import relevance
from freeze import build_freeze
from parity import verify
from report import render
from retrieve import checksum, run


def metric_checks():
    gains = np.zeros((3, 50), dtype=bool)
    gains[0, 1] = gains[1, 12] = True
    scores = relevance(gains, np.array([2, 1, 1]))
    np.testing.assert_allclose(scores["r50"], [.5, 1., 0.])
    np.testing.assert_allclose(scores["r10"], [.5, 0., 0.])
    np.testing.assert_allclose(scores["rr10"], [.5, 0., 0.])
    np.testing.assert_allclose(scores["ndcg10"], [1/(1+np.log2(3)), 0., 0.])
    tasks = [dict(group=str(i), lang=lang, kind=kind)
             for i in range(5) for lang, kind in evaluate.CELLS]
    deltas = np.array([1., -1., 1., -1.] * 5)
    paired = evaluate.bootstrap(tasks, {"a-b": deltas}, reps=256)
    np.testing.assert_array_equal(paired["primary"]["a-b"], [0, 0, 0])


def fixture(web, binary, root):
    inp, original, snap = root / "input.jsonl", root / "v5", root / "snapshot"
    panels, output, work, model = [root / k for k in ("data", "retrieve", "fit", "model")]
    panels.mkdir()
    splits, docs = {}, []
    for split in ("train", "validation", "test"):
        tasks = []
        for i in range(150 if split == "train" else 30):
            lang = ("en", "fr")[i % 2]
            kind = ("alias", "topical", "title")[i % 3]
            name = "word" + str(len(docs))
            title = f"{name} city"
            text = ("city water " * (i % 5 + 1)) + "sea"
            doc = len(docs) + 1
            docs.append(dict(id=doc, text=text, title=title, url="", metadata=dict(
                source_wiki=lang+"wiki", source_page_id=doc)))
            query = (f"{name} city", f"{name} sea unknown", f"{name} city water other")[i % 3]
            # Deliberately easy targets test wiring, not ranking quality.
            tasks.append(dict(uid=digest("task", doc), group=digest("group", doc), kind=kind,
                              lang=lang, gold=[doc], query=query))
        path = panels / f"{split}.jsonl"
        write_rows(path, tasks)
        splits[split] = dict(sha256=checksum(path), rows=len(tasks))
    save(panels / "splits.json", splits)
    write_rows(inp, docs)
    subprocess.run([web, "--build-index", inp, original], check=True)
    subprocess.run([binary, "build", original, snap, "--reserve-gib", "1", "--run-mib", "1"], check=True)
    frozen = root / "freeze.json"
    for split in ("train", "validation"):
        args = argparse.Namespace(binary=binary, snapshot=snap, panels=panels, output=output,
                                  split=split, mode="pool", stop_after=1, model=None)
        run(args)
        args.stop_after = None
        run(args)
    fit.SETTINGS = ((4, 4), (6, 6), (7, 8))
    fit.fit(panels, output, work, model)
    try:
        fit.fit(panels, output, work, model)
    except ValueError as error:
        check("empty fit directory" in str(error), "wrong fit guard failed")
    else:
        raise AssertionError("fit would overwrite an existing model")
    selection = json.loads((work/"selection.json").read_text())
    weights = selection["pair_weights"]
    for key in ("pairs", "queries", "groups", "kinds", "candidates"):
        check(weights["query"][key] == weights["cell"][key], "weighting changed pool membership")
    shares = weights["cell"]["share"]
    for lang in ("en", "fr"):
        for kind, mass in fit.TYPE_MASS.items():
            np.testing.assert_allclose(shares[lang+"-"+kind], mass/(2*sum(fit.TYPE_MASS.values())))
    fit.fit(panels, output, root/"repeat-fit", root/"repeat-model")
    verify(binary, panels, output, work, model, snap, root/"repeat-fit")
    for f in ("links.jsonl", "passages.jsonl", "alignment.json", "topics.jsonl"):
        (panels/f).write_text("")
    args.split, args.freeze = "test", frozen
    try:
        run(args)
    except FileNotFoundError:
        pass
    else:
        raise AssertionError("test ran without a freeze")
    save(frozen, build_freeze(binary, snap, panels, work, model))
    (panels/"links.jsonl").write_text("modified\n")
    try:
        run(args)
    except ValueError as error:
        check("source evidence changed" in str(error), "wrong guard failed")
    else:
        raise AssertionError("test ran with changed evidence")
    check(not (output/"test").exists(), "test pool opened prematurely")
    (panels/"links.jsonl").write_text("")
    for mode in ("pool", "bm25", "fields", "half", "adaptive", "learned"):
        args.mode = mode
        args.model = model if mode in ("adaptive", "learned") else None
        run(args)
    evaluate.assess(panels, output, work, "test", root/"report.json", frozen)
    data = json.loads((root/"report.json").read_text())
    check("Reranked vs early" in render(data), "missing comparison")
    check(data["pool"]["queries"] == splits["test"]["rows"], "incomplete replay")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("web", type=Path)
    parser.add_argument("binary", type=Path)
    args = parser.parse_args()
    metric_checks()
    with TemporaryDirectory() as tmp:
        fixture(args.web, args.binary, Path(tmp))
