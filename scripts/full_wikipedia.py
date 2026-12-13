#!/usr/bin/env python3
"""Resumable full-corpus build; benchmark only after a RAM-capped L0 probe.

Run on the same machine as the engine. All large artifacts stay under --directory.
Each completed stage has a published manifest; partial stages are never opened.
"""
import argparse
import datetime
import json
import os
from pathlib import Path
import resource
import subprocess
import sys
import time
from download_wikipedia import extract, sha1

ROOT = Path(__file__).resolve().parents[1]
ARCHIVE = "enwiki-20261001-pages-articles-multistream.xml.bz2"
SHA1 = "992b5ca87b3404894f013e59a43efbb8b1bc012b"
OFFICIAL = f"https://dumps.wikimedia.org/enwiki/20261001/{ARCHIVE}"
MIRROR = f"https://ftp.acc.umu.se/mirror/wikimedia.org/dumps/enwiki/20261001/{ARCHIVE}"
SIZE = 26917225724


def available_memory():
    data = dict(line.split(":", 1) for line in Path('/proc/meminfo').read_text().splitlines())
    return int(data['MemAvailable'].split()[0]) * 1024


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--directory', type=Path, default=Path('/hdd/search-engine/full-wikipedia-unicode-v1'))
    parser.add_argument('--cpu', type=int, default=0)
    parser.add_argument('--memory-reserve-mib', type=int, default=3072, help='Available-memory headroom retained during the L0 probe and benchmark')
    args = parser.parse_args()
    if args.memory_reserve_mib < 1:
        parser.error('memory-reserve-mib must be positive')
    root = args.directory.resolve()
    root.mkdir(parents=True, exist_ok=True)
    state = {'started': datetime.datetime.now(datetime.timezone.utc).isoformat(), 'source': OFFICIAL}

    def status(phase, **extra):
        state.update(phase=phase, updated=datetime.datetime.now(datetime.timezone.utc).isoformat(), **extra)
        temp = root/'pipeline-status.json.part'
        temp.write_text(json.dumps(state, indent=2)+'\n')
        temp.replace(root/'pipeline-status.json')
        print(phase, extra, flush=True)

    def run(command, log, memory=None):
        def limits():
            resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
            if memory:
                resource.setrlimit(resource.RLIMIT_AS, (memory, memory))
        with (root/log).open('w') as out:
            result = subprocess.run([str(x) for x in command], cwd=ROOT, stdout=out, stderr=subprocess.STDOUT, preexec_fn=limits)
        return result.returncode

    try:
        archive = root/ARCHIVE
        if not archive.exists():
            status('downloading', archive_bytes=SIZE)
            part = root/(ARCHIVE+'.part')
            aria = ROOT/'data/download-tools/usr/bin/aria2c'
            if aria.exists():
                download = ['env', f'LD_LIBRARY_PATH={aria.parents[1]/"lib/x86_64-linux-gnu"}', aria,
                    '--continue=true', '--split=4', '--max-connection-per-server=4',
                    '--file-allocation=none', '--auto-file-renaming=false', '--allow-overwrite=true',
                    '--summary-interval=60', '--console-log-level=warn', '--max-tries=8',
                    '--retry-wait=5', '--dir', root, '--out', part.name, MIRROR]
            else:
                if Path(str(part)+'.aria2').exists():
                    raise RuntimeError('Segmented download requires the portable aria2 downloader to resume')
                download = ['curl','--fail','--location','--retry','8','--retry-delay','5','--continue-at','-', '--output',part,MIRROR]
            if run(download, 'download.log'):
                raise RuntimeError('Archive download failed; partial bytes retained for resume')
            status('verifying_archive')
            if part.stat().st_size != SIZE or sha1(part) != SHA1:
                raise RuntimeError('Archive checksum or size mismatch')
            part.replace(archive)
            (root/'archive-verified.json').write_text(json.dumps({'url':OFFICIAL,'mirror':MIRROR,'sha1':SHA1,'bytes':SIZE},indent=2)+'\n')
        elif not (root/'archive-verified.json').exists():
            status('verifying_archive')
            if sha1(archive) != SHA1: raise RuntimeError('Archive checksum mismatch')
            (root/'archive-verified.json').write_text(json.dumps({'url':OFFICIAL,'sha1':SHA1,'bytes':SIZE})+'\n')

        source = root/'documents.jsonl.zst'
        if not source.exists():
            status('extracting_articles')
            count = extract(archive, source, 0, wiki='enwiki')
            (root/'source.json').write_text(json.dumps({'wiki':'enwiki','source':OFFICIAL,'source_archive_sha1':SHA1,'articles':count,'filter':'all namespace-0, nonredirect, nonempty articles','text':'original MediaWiki markup; selected revision metadata retained','license':'https://en.wikipedia.org/wiki/Wikipedia:Copyrights'},indent=2)+'\n')

        index = root/'index-simd-v4-zstd'
        if not (index/'manifest.json').exists():
            status('building_index')
            if index.exists(): raise RuntimeError('Incomplete index directory exists; inspect before moving it aside and retrying')
            if run([ROOT/'target/release/web-ui','--build-index',source,index], 'index-build.log', 8*1024**3):
                raise RuntimeError('Index build failed; see index-build.log')
        manifest = json.loads((index/'manifest.json').read_text())
        status('checking_ram', documents=manifest['documents'])
        # Keep the configured available-memory headroom. RLIMIT_AS also
        # bounds virtual allocations, making this conservative for native L0.
        budget = min(20*1024**3, available_memory()-args.memory_reserve_mib*1024**2)
        if budget < 1024**3:
            status('benchmark_skipped_ram', reason='Less than 1 GiB safe headroom', available_bytes=available_memory())
            return
        command = [ROOT/'target/release/examples/lucene_bench','bench',index,ROOT/'benchmarks/lucene/queries.tsv','1','1']
        status('probing_index', memory_budget_bytes=budget)
        code = run(['/usr/bin/time','-v',*command], 'ram-probe.log', budget)
        if code:
            text = (root/'ram-probe.log').read_text()
            if 'memory allocation' in text or 'Cannot allocate memory' in text:
                status('benchmark_skipped_ram', reason='Full L0 open/query exceeded capped address space', memory_budget_bytes=budget)
                return
            raise RuntimeError('RAM probe failed for a non-memory reason; see ram-probe.log')

        # Export a fixed-width interchange stream only after L0 fits. zstd decode
        # is streaming; no uncompressed corpus copy is required.
        tokens = root/'tokens.bin'
        if not tokens.exists():
            status('exporting_lucene_tokens')
            part = root/'tokens.bin.part'
            if part.exists(): part.unlink()
            with (root/'token-export.log').open('w') as log:
                decoder = subprocess.Popen(['zstd','-q','-dc',source], stdout=subprocess.PIPE, stderr=log)
                try:
                    exporter = subprocess.run([ROOT/'target/release/examples/lucene_bench','export','/dev/stdin',part], stdin=decoder.stdout, stdout=log, stderr=log)
                    decoder.stdout.close()
                    if exporter.returncode or decoder.wait(): raise RuntimeError('Token export failed')
                finally:
                    if decoder.poll() is None: decoder.terminate(); decoder.wait()
            part.replace(tokens)
        lucene = root/'lucene-index'
        if not (root/'lucene-ready.json').exists():
            status('building_lucene')
            if lucene.exists(): raise RuntimeError('Incomplete Lucene directory exists; inspect before retrying')
            if run([ROOT/'data/lucene-portable/lucene','index',tokens,lucene], 'lucene-build.log'):
                raise RuntimeError('Lucene build failed')
            (root/'lucene-ready.json').write_text('{}\n')
        report = root/'comparison'
        if not (report/'report.json').exists():
            status('benchmarking')
            if report.exists(): raise RuntimeError('Incomplete comparison directory exists; inspect before retrying')
            if run([sys.executable,ROOT/'benchmarks/lucene/compare.py','--l0-index',index,'--lucene-index',lucene,'--output',report,'--cpu',args.cpu,'--l0-memory-mib',budget//1024**2], 'comparison.log'):
                raise RuntimeError('Benchmark failed; see comparison.log')
        status('complete', report=str(report/'report.txt'))
    except Exception as error:
        status('failed', error=str(error))
        raise

if __name__ == '__main__':
    main()
