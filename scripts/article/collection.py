"""Streaming, read-only metadata and sampled forward access to published v2 data."""
from contextlib import contextmanager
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


@contextmanager
def client(*command):
    """One persistent search or pool process. Both commands flush each reply."""
    with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          text=True, encoding="utf8") as child:
        def query(payload):
            print(encode(payload), file=child.stdin, flush=True)
            line = child.stdout.readline()
            check(line, f"{command[1]} closed before replying")
            return json.loads(line)

        yield query
        child.stdin.close()
        check(not child.stdout.readline() and child.wait() == 0, f"{command[1]} failed")


def batch(command, rows):
    """The other commands buffer output. Spool input so neither pipe can fill."""
    with tempfile.TemporaryFile(mode="w+", encoding="utf8") as request:
        for row in rows:
            print(encode(row), file=request)
        request.seek(0)
        with subprocess.Popen(command, stdin=request, stdout=subprocess.PIPE) as child:
            yield from map(json.loads, child.stdout)
            check(child.wait() == 0, f"{command[1]} failed")


def documents(binary, snapshot, ids):
    """The Rust CLI checks identity, title, revision day and source binding."""
    ids = sorted(set(ids))
    check(0 < len(ids) <= 100_000, "forward audit expects 1..100000 documents")
    for doc, rec in zip(ids, batch([binary, "documents", snapshot], ids), strict=True):
        check(rec["id"] == doc, "forward record order mismatch")
        yield rec


def read_rows(path):
    with path.open() as f:
        for line in f:
            yield json.loads(line)


def check_output(directory):
    directory = directory.resolve()
    for root in (directory, *directory.parents):
        check(not (root / "manifest.json").exists(), f"output inside snapshot {root}")


@contextmanager
def new_output(path):
    check_output(path.parent)
    with tempfile.NamedTemporaryFile("w", dir=path.parent, encoding="utf8") as f:
        yield f
        f.flush()
        path.hardlink_to(f.name)


def write_rows(path, rows):
    with new_output(path) as f:
        for row in rows:
            print(encode(row), file=f)


def save(path, obj):
    text = json.dumps(obj, indent=2, sort_keys=True, allow_nan=False)
    with new_output(path) as f:
        print(text, file=f)
    return text
