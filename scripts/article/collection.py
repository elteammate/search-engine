"""Streaming, read-only metadata and sampled forward access to published v2 data."""
from hashlib import sha256
import json
import struct
import subprocess
import tempfile
import unicodedata

PAGE = struct.Struct("<IQBIIII")


def check(condition, msg):
    if not condition:
        raise ValueError(msg)


def encode(record):
    return json.dumps(record, ensure_ascii=False, sort_keys=True, separators=(",", ":"))


def digest(*parts):
    return sha256(encode(parts).encode()).hexdigest()


def canonical(title):
    return unicodedata.normalize("NFC", title.replace("_", " ")).strip()


def pages(snapshot, sampled=False):
    meta = json.loads((snapshot / "manifest.json").read_text())
    p = meta["plan"]
    check(p["version"] == 2 and p["position_cap"] == 3, "incompatible article version")
    check(bool(p["sample_per_decile"]) == sampled, "wrong sampling mode")
    check(sampled or p["source"]["count"] == p["documents"], "partial input")
    count = 0
    for run in meta["runs"]:
        data = (snapshot / "pages" / f"{run['number']:05}.bin").read_bytes()
        check(len(data) == run["pages_bytes"] and data[:8] == b"ARTDOC02", "bad page directory")
        pos = 8
        for _ in range(run["count"]):
            doc, page, wiki, _, _, _, length = PAGE.unpack_from(data, pos)
            pos += PAGE.size
            title = data[pos:pos+length].decode()
            pos += length
            yield doc, ("en", "fr")[wiki], page, title
        check(pos == len(data), "bad page extent")
        count += run["count"]
    check(count == p["documents"], "incomplete coverage")


def documents(binary, snapshot, ids):
    """The Rust CLI checks identity, title, revision day and source binding."""
    ids = sorted(set(ids))
    check(0 < len(ids) <= 100_000, "forward audit expects 1..100000 documents")
    with tempfile.TemporaryFile(mode="w+") as request:
        for doc in ids:
            print(doc, file=request)
        request.seek(0)
        with subprocess.Popen([binary, "documents", snapshot], stdin=request, stdout=subprocess.PIPE) as child:
            for doc in ids:
                rec = json.loads(child.stdout.readline())
                check(rec["id"] == doc, "forward record order mismatch")
                yield rec
            check(not child.stdout.readline() and child.wait() == 0, "article documents failed")


def read_rows(path):
    with path.open() as f:
        for line in f:
            yield json.loads(line)


def write_rows(path, rows):
    temp = path.with_suffix(".pending")
    with temp.open("w") as f:
        for row in rows:
            print(encode(row), file=f)
    temp.replace(path)
