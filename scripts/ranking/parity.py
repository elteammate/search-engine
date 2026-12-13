"""Compare the optimized and reference rank executables on validation, excluding clocks."""
import argparse
from hashlib import sha256
import json
from pathlib import Path

import common
from common import LANGUAGES, engine, gates, queries, read


def digest_result(data):
    def stable(value):
        if isinstance(value, list):
            return [stable(v) for v in value]
        if isinstance(value, dict):
            return {k: stable(v) for k, v in value.items() if not k.endswith("_ns")}
        return value
    return sha256(json.dumps(stable(data), separators=(",", ":"), sort_keys=True).encode()).digest()


def fingerprint(root, binary):
    report = read(root / "quorum-report.json")
    configs = read(root / "lexical.json")["configs"]
    lexical = configs["lexical"]
    bundle = root / "bundle"
    weight = read(bundle / "config.json")["blend"]
    common.BINARY = binary
    result = sha256()
    for lang in LANGUAGES:
        with engine(root, lang, "--gate", bundle / "quorum.json", "--l2", bundle / "l2-full.json",
                    "--dense", bundle / f"{lang}.dense") as rank:
            count = 0
            for q in queries(root, lang, "validation"):
                primary = rank(q["query"], runs=[lexical], hybrid=True, details=True,
                               features=True, rerank=True, blend=weight)
                rules = gates(report, primary["distinct"], lexical)
                others = rank(q["query"], runs=[configs["body"], configs["count"], *rules.values()],
                              details=True, inspect=list(q["labels"]))
                result.update(digest_result([q["qid"], primary, others]))
                count += 1
            print(lang, count, result.hexdigest(), flush=True)
    return result.hexdigest()


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("root", type=Path)
    cli.add_argument("--binary", type=Path, default=common.BINARY)
    cli.add_argument("--expected")
    args = cli.parse_args()
    actual = fingerprint(args.root, args.binary)
    if args.expected and args.expected != actual:
        raise ValueError("validation outputs have changed")
