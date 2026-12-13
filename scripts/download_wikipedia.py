#!/usr/bin/env python3
"""Download an English, French or Simple English Wikipedia corpus and extract JSONL articles.

Uses the Python standard library and, with --zstd, the zstd CLI.
Article text is original MediaWiki markup.
"""
import argparse
from contextlib import ExitStack, contextmanager
import bz2
import hashlib
import json
import os
import io
import subprocess
from pathlib import Path
import re
import sys
import time
import urllib.request
from urllib.parse import quote
import xml.etree.ElementTree as ET

BASE = "https://dumps.wikimedia.org/simplewiki"
USER_AGENT = "search-engine-local-dev/0.1 (Wikipedia dump downloader)"


def request(url):
    return urllib.request.urlopen(
        urllib.request.Request(url, headers={"User-Agent": USER_AGENT}), timeout=60
    )


def sha1(path):
    digest = hashlib.sha1()
    with path.open("rb") as source:
        for block in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def download(url, destination, expected):
    if destination.exists() and sha1(destination) == expected:
        print(f"Using verified archive: {destination}", flush=True)
        return
    partial = destination.with_suffix(destination.suffix + ".part")
    for attempt in range(3):
        try:
            with request(url) as source, partial.open("wb") as target:
                total = int(source.headers.get("Content-Length", 0))
                count = 0
                reported = time.monotonic()
                print(f"Downloading {url} ({total / 1024**2:.1f} MiB)", flush=True)
                while block := source.read(1024 * 1024):
                    target.write(block)
                    count += len(block)
                    if time.monotonic() - reported > 5:
                        print(f"  {count / 1024**2:.1f} MiB downloaded", flush=True)
                        reported = time.monotonic()
                if total and count != total:
                    raise OSError(f"Incomplete download: {count}/{total} bytes")
            if sha1(partial) != expected:
                raise ValueError("Wikimedia SHA-1 checksum did not match")
            partial.replace(destination)
            return
        except (OSError, ValueError) as error:
            if attempt == 2:
                raise
            print(f"Retrying after: {error}", file=sys.stderr, flush=True)
            time.sleep(2 ** attempt)


@contextmanager
def article_input(archive, full):
    # Streaming callers and limited samples keep the standard-library path.
    # The portable tool only accelerates complete local archives.
    decoder = Path(__file__).resolve().parents[1] / "data/download-tools/usr/bin/lbzip2"
    if not full or not isinstance(archive, (str, Path)) or not decoder.exists():
        with bz2.open(archive, "rb") as source:
            yield source
        return
    process = subprocess.Popen([decoder, "-n", os.environ.get("WIKI_DECODE_THREADS", "2"), "-dc", archive], stdout=subprocess.PIPE)
    try:
        yield process.stdout
        process.stdout.close()
        if process.wait() != 0:
            raise OSError("bzip2 decompression failed")
    finally:
        if process.poll() is None:
            process.terminate()
            process.wait()
        process.stdout.close()


@contextmanager
def article_output(path, compressed=False):
    if not compressed:
        with path.open("w", encoding="utf-8") as target:
            yield target
        return
    with path.open("wb") as target:
        process = subprocess.Popen(["zstd", "-q", "-T1", "-3", "-c"], stdin=subprocess.PIPE, stdout=target)
        text = io.TextIOWrapper(process.stdin, encoding="utf-8")
        try:
            yield text
            text.close()
            if process.wait() != 0:
                raise OSError("zstd compression failed")
        finally:
            if process.poll() is None:
                process.terminate()
                process.wait()


def extract(archive, output, limit, sample_dump=None, wiki="simplewiki"):
    temporary = output.with_name(output.name + ".part")
    with ExitStack() as stack:
        sample = stack.enter_context(bz2.open(sample_dump, "wb")) if sample_dump else None
        if sample:
            sample.write(b'<mediawiki>\n')
        return _extract(archive, output, temporary, limit, sample, wiki)


def optional_int(value):
    return int(value) if value else None


def _extract(archive, output, temporary, limit, sample, wiki):
    count = 0
    started = time.monotonic()
    with article_input(archive, full=not limit) as source, article_output(temporary, output.suffix == ".zst") as target:
        events = ET.iterparse(source, events=("start", "end"))
        _, root = next(events)
        for event, page in events:
            if event != "end" or page.tag.rsplit("}", 1)[-1] != "page":
                continue
            title = page.findtext("{*}title", "")
            text = page.findtext("{*}revision/{*}text", "")
            if page.findtext("{*}ns") == "0" and page.find("{*}redirect") is None and text.strip():
                record = {
                    "id": int(page.findtext("{*}id")),
                    "title": title,
                    "url": ("https://" + {"enwiki":"en", "frwiki":"fr", "simplewiki":"simple"}[wiki] + ".wikipedia.org/wiki/") + quote(title.replace(" ", "_"), safe=""),
                    "text": text,
                    "metadata": {
                        "source_wiki": wiki,
                        "source_page_id": int(page.findtext("{*}id")),
                        "last_edited_at": page.findtext("{*}revision/{*}timestamp"),
                        "revision_id": optional_int(page.findtext("{*}revision/{*}id")),
                        "parent_revision_id": optional_int(page.findtext("{*}revision/{*}parentid")),
                        "content_model": page.findtext("{*}revision/{*}model"),
                        "content_format": page.findtext("{*}revision/{*}format"),
                        "text_sha1": page.findtext("{*}revision/{*}sha1"),
                    },
                }
                target.write(json.dumps(record, ensure_ascii=False) + "\n")
                if sample:
                    sample.write(ET.tostring(page, encoding="utf-8") + b"\n")
                count += 1
                if count % 1000 == 0:
                    print(f"  Extracted {count:,} articles", flush=True)
                if count % 10000 == 0 and not limit:
                    elapsed = time.monotonic() - started
                    progress = output.with_name(output.name + ".progress.json")
                    part = progress.with_suffix(progress.suffix + ".part")
                    part.write_text(json.dumps({"wiki":wiki,"articles":count,"elapsed_seconds":elapsed,"documents_per_second":count/max(elapsed,0.001)})+"\n")
                    part.replace(progress)

            root.clear()
            if limit and count >= limit:
                break
    if not count:
        raise ValueError("Dump contained no usable articles")
    if sample:
        sample.write(b"</mediawiki>\n")
    temporary.replace(output)
    return count


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output-dir", type=Path, default=Path("/hdd/search-engine/sample-unicode-v1"))
    parser.add_argument("--wiki", choices=["simplewiki", "enwiki", "frwiki"], default="simplewiki")
    parser.add_argument("--no-sample", action="store_true", help="Do not recompress streamed pages into a sample archive")
    parser.add_argument("--mirror-base", default=None, help="Mirror URL ending in /enwiki or /simplewiki; full downloads use official checksums")
    parser.add_argument("--limit", type=int, default=2000, help="Article count; 0 extracts all (default: 2000)")
    parser.add_argument("--zstd", action="store_true", help="Write a streaming zstd-compressed JSONL corpus")
    parser.add_argument("--full-download", action="store_true", help="Keep and verify the complete archive before extracting")
    args = parser.parse_args()
    if args.limit < 0:
        parser.error("--limit must be nonnegative")
    args.output_dir.mkdir(parents=True, exist_ok=True)
    base = f"https://dumps.wikimedia.org/{args.wiki}"
    with request(f"{base}/latest/{args.wiki}-latest-sha1sums.txt") as response:
        manifest = response.read().decode("utf-8")
    match = re.search(rf"^([0-9a-f]{{40}})\s+({args.wiki}-(\d{{8}})-pages-articles-multistream\.xml\.bz2)$", manifest, re.M)
    if not match:
        raise ValueError("Article archive missing from Wikimedia checksum manifest")
    checksum, filename, date = match.groups()
    url = f"{base}/{date}/{filename}"
    archive = args.output_dir / filename
    download_url = f"{(args.mirror_base or base).rstrip('/')}/{date}/{filename}"
    output = args.output_dir / ("documents.jsonl.zst" if args.zstd else "documents.jsonl")
    if args.full_download or not args.limit:
        download(download_url, archive, checksum)
        count = extract(archive, output, args.limit, wiki=args.wiki)
        verification = "Full archive verified against Wikimedia SHA-1"
    else:
        sample = args.output_dir / "sample.xml.bz2"
        partial_sample = sample.with_suffix(".bz2.part")
        print(f"Streaming first {args.limit:,} articles from {download_url}", flush=True)
        with request(download_url) as response:
            count = extract(response, output, args.limit, None if args.no_sample else partial_sample, wiki=args.wiki)
        if not args.no_sample:
            partial_sample.replace(sample)
        verification = "Streaming sample; complete source archive checksum not verified"

    metadata = {
        "wiki": args.wiki, "source": url, "source_archive_sha1": checksum, "articles": count,
        "verification": verification,
        "format": "JSONL: id, title, url, text (original MediaWiki markup), metadata",
        "license": ("https://en.wikipedia.org/wiki/Wikipedia:Copyrights" if args.wiki == "enwiki" else "https://simple.wikipedia.org/wiki/Wikipedia:Copyrights"),
    }
    (args.output_dir / "source.json").write_text(json.dumps(metadata, indent=2) + "\n", encoding="utf-8")
    print(f"Ready: {count:,} articles in {output}", flush=True)


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, ET.ParseError, EOFError) as error:
        sys.exit(f"Download/extraction failed: {error}")
