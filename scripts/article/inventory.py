"""Read-only preservation check. Hash small manifests, stat large payloads."""

import hashlib
import json
from pathlib import Path
import sys

base = Path(sys.argv[1])
paths = [base / "combined-source.json", base / "documents.jsonl.zst", *sorted((base / "index").iterdir())]
out = {}
for path in paths:
    stat = path.stat()
    digest = None
    if stat.st_size <= 1024 * 1024 and path.is_file():
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
    out[str(path.relative_to(base))] = [stat.st_ino, stat.st_size, stat.st_mtime_ns, digest]
print(json.dumps(out, indent=1))
