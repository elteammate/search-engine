#!/usr/bin/env python3
"""Stream verified local October 2026 dumps into a fresh research corpus."""
import argparse
import json
from pathlib import Path
import struct
import subprocess

# Published EN then FR order, Wikimedia SHA-1, compressed bytes and kept articles.
DATE = "20261001"
PINNED = [
    ("enwiki", "992b5ca87b3404894f013e59a43efbb8b1bc012b", 26917225724, 7249099),
    ("frwiki", "6209a55967a2bf8f172ed046b0a0c1005e7d81e1", 7284754675, 2782480),
]


def extract_dumps(downloads, directory, english_only=False):
    from download_wikipedia import article_output, extract_to, sha1
    from output_paths import new_file, output_directory

    output_directory(directory)
    output = directory / "documents.jsonl.zst"
    sources, counts = [], {}
    total = 0
    archives = PINNED[:1] if english_only else PINNED
    with article_output(output) as target:
        for wiki, checksum, size, expected in archives:
            name = f"{wiki}-{DATE}-pages-articles-multistream.xml.bz2"
            archive = downloads / name
            if archive.stat().st_size != size or sha1(archive) != checksum:
                raise ValueError(f"Archive size or SHA-1 mismatch: {archive}")
            count = extract_to(archive, target, wiki, offset=None if english_only else total)
            if count != expected:
                raise ValueError(f"Unexpected article count for {wiki}: {count}")
            counts[wiki] = count
            total += count
            sources.append(dict(wiki=wiki, sha1=checksum, filename=name, date=DATE,
                                url=f"https://dumps.wikimedia.org/{wiki}/{DATE}/{name}"))

    if english_only:
        name = "source.json"
        receipt = dict(wiki="enwiki", source=sources[0]["url"],
                       source_archive_sha1=sources[0]["sha1"], articles=total,
                       filter="all namespace-0, nonredirect, nonempty articles",
                       text="original MediaWiki markup; selected revision metadata retained",
                       license="https://en.wikipedia.org/wiki/Wikipedia:Copyrights")
    else:
        name = "combined-source.json"
        receipt = dict(wiki="enwiki+frwiki", documents=total, counts=counts,
                       bytes=output.stat().st_size,
                       id_policy="sequential enwiki then frwiki; originals retained in metadata.source_page_id",
                       sources=sources)
    with new_file(directory / name) as path:
        path.write_text(json.dumps(receipt, indent=2) + "\n", encoding="utf8")
    return total


def indexed_document(index, document_id):
    """Read one preserved JSON record for provenance; HTTP /raw is plain text."""
    with (index / 'documents.idx').open('rb') as directory:
        header = directory.read(16)
        if len(header) != 16 or header[:8] != b'DOCIDX01':
            raise RuntimeError('Invalid document directory during provenance check')
        low, high = 0, struct.unpack('<Q', header[8:])[0]
        record = None
        while low < high:
            middle = (low + high) // 2
            directory.seek(16 + middle * 28)
            entry = struct.unpack('<IQIIII', directory.read(28))
            if entry[0] < document_id:
                low = middle + 1
            elif entry[0] > document_id:
                high = middle
            else:
                record = entry
                break
    if record is None:
        raise RuntimeError('Returned document ID missing from index')
    _, offset, compressed, decoded, start, length = record
    if not (offset >= 8 and 0 < compressed <= 17 * 1024 ** 2
            and 0 < decoded <= 16 * 1024 ** 2 and start + length <= decoded):
        raise RuntimeError('Invalid indexed document block')
    with (index / 'documents.zst').open('rb') as store:
        store.seek(offset)
        frame = store.read(compressed)
    block = subprocess.run(['zstd', '-q', '-dc'], input=frame,
                           stdout=subprocess.PIPE, check=True, timeout=15).stdout
    if len(block) != decoded:
        raise RuntimeError('Indexed document block size mismatch')
    document = json.loads(block[start:start + length])
    if document['id'] != document_id:
        raise RuntimeError('Indexed document identity mismatch')
    return document


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("downloads", type=Path, help="directory with the pinned .xml.bz2 archives")
    parser.add_argument("output", type=Path, help="new corpus directory")
    parser.add_argument("--english-only", action="store_true", help="retain EN page IDs for Lucene")
    args = parser.parse_args()
    count = extract_dumps(args.downloads, args.output, args.english_only)
    print(f"Extracted {count:,} documents in {args.output}")


if __name__ == "__main__":
    main()
