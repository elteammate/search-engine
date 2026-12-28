"""Prepare, train, calibrate and validate in a new directory. Never score test here."""
import argparse
from importlib.metadata import version
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys

from common import BINARY, LANGUAGES, checksum, output_directory, write

HERE = Path(__file__).resolve().parent


def run(cache, root, fetch):
    if root.exists():
        raise FileExistsError(f"expected a new directory: {root}")
    if not BINARY.is_file():
        raise FileNotFoundError(f"build the release rank executable first: {BINARY}")
    pins = {line.split("==")[0]: line.split("==")[1]
            for line in (HERE / "requirements.txt").read_text().splitlines()
            if line and not line.startswith("#")}
    packages = {name: version(name) for name in pins}
    if packages != pins:
        raise RuntimeError(f"install the experiment requirements first, found {packages}")
    output_directory(root)
    if shutil.disk_usage(root).free < 384 * 1024**2:
        raise OSError("need 384 MiB of free scratch space")
    os.environ.update(OPENBLAS_NUM_THREADS="1", OMP_NUM_THREADS="1", MKL_NUM_THREADS="1",
                      RAYON_NUM_THREADS="2", PYTHONDONTWRITEBYTECODE="1", TMPDIR=str(root.resolve()))
    write(root / "environment.json", {
        "python": platform.python_version(), "platform": platform.platform(), "packages": packages,
        "binary": checksum(BINARY),
    })

    def step(script, *args):
        print("Running", script, flush=True)
        subprocess.run([sys.executable, "-B", "-u", HERE / script, *args], check=True)

    step("prepare.py", cache, root / "data", *(["--fetch"] if fetch else []))
    (root / "bundle").mkdir()
    snapshots = {}
    for lang in LANGUAGES:
        snapshots[lang] = json.loads(subprocess.check_output([
            BINARY, "build", root / "data" / lang / "docs.jsonl", root / "bundle" / f"{lang}.rank"]))
    write(root / "snapshots.json", snapshots)
    for script in ("lexical", "quorum", "rerank", "blend", "dense", "hybrid", "configure"):
        step(script + ".py", root)
    print("Completed validation. Test remains sealed.")


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("cache", type=Path)
    cli.add_argument("root", type=Path)
    cli.add_argument("--fetch", action="store_true", help="fetch missing public MIRACL train files")
    args = cli.parse_args()
    run(args.cache, args.root, args.fetch)
