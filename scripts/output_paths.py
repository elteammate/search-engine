"""Private outputs for local corpus builders and experiment scripts."""
from contextlib import contextmanager
import json
import os
from pathlib import Path
from tempfile import TemporaryDirectory


def check_output(directory):
    # mkdir(parents=True) can create a missing directory before following
    # ".." back out of it. Require those prefixes to exist before writing.
    for prefix in (directory, *directory.parents):
        if prefix.name == "..":
            prefix.resolve(strict=True)
    directory = directory.resolve()
    for root in (directory, *directory.parents):
        if (root / "manifest.json").exists():
            raise ValueError(f"output inside snapshot {root}")


def output_directory(path, *, exist_ok=False):
    check_output(path)
    path.mkdir(parents=True, exist_ok=exist_ok)


@contextmanager
def new_file(path):
    """Publish a completed file without replacing another run or following a link."""
    check_output(path.parent)
    if path.exists() or path.is_symlink():
        raise FileExistsError(f"Choose a new output path, already occupied: {path}")
    with TemporaryDirectory(dir=path.parent) as scratch:
        temporary = Path(scratch) / path.name
        yield temporary
        os.link(temporary, path)


@contextmanager
def new_output(path):
    with new_file(path) as temporary, temporary.open("x", encoding="utf8") as f:
        yield f


def write_json(path, data):
    if not path.parent.is_dir():
        output_directory(path.parent)
    with new_output(path) as out:
        json.dump(data, out, ensure_ascii=False, sort_keys=True, indent=2, allow_nan=False)
        out.write("\n")


if __name__ == "__main__":
    # The article packaging script needs the same fresh directory check.
    import sys
    destination, = sys.argv[1:]
    output_directory(Path(destination))
