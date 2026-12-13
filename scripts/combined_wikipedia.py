#!/usr/bin/env python3
"""Complete, resumable official enwiki+frwiki -> one Unicode index and web UI.
All bulk data/logs stay on HDD; source archives and incomplete indexes survive.
Run under the explicitly authorized persistent service, never a sample fallback.
"""
import datetime
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import resource
import shutil
import socket
import subprocess
import struct
import sys
import time
import urllib.error
import urllib.request

ROOT = Path(__file__).resolve().parents[1]
# Persistent services inherit the connected execution session's proxy route.
# Values are kept in a mode-0600 runtime file and never logged.
_network = Path('/tmp/search-engine-runtime-network.json')
if _network.exists():
    os.environ.update(json.loads(_network.read_text()))
DATA = Path(sys.argv[1] if len(sys.argv) > 1 else '/hdd/search-engine/wikipedia-en-fr-unicode-v1')
LOG = DATA / 'logs'
SOURCES = DATA / 'sources'
SIZES = {'enwiki': 26917225724, 'frwiki': 7284754675}
state = {'started': datetime.datetime.now(datetime.timezone.utc).isoformat(), 'languages': ['enwiki', 'frwiki'], 'combined_index': str(DATA / 'index')}


def write_json(path, value):
    temporary = path.with_name(path.name + '.part')
    temporary.write_text(json.dumps(value, indent=2, ensure_ascii=False) + '\n')
    temporary.replace(path)


def status(phase, **values):
    state.update(phase=phase, updated=datetime.datetime.now(datetime.timezone.utc).isoformat(), **values)
    write_json(DATA / 'status.json', state)
    print(phase, json.dumps(values, ensure_ascii=False), flush=True)


def low_priority():
    os.nice(max(0, 15 - os.nice(0)))
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))


def digest(path):
    checksum = hashlib.sha1()
    with path.open('rb') as source:
        for chunk in iter(lambda: source.read(4 * 1024 * 1024), b''):
            checksum.update(chunk)
    return checksum.hexdigest()


def rpc(port, method, parameters):
    request = urllib.request.Request(f'http://127.0.0.1:{port}/jsonrpc', data=json.dumps({'jsonrpc': '2.0', 'id': 'pipeline', 'method': 'aria2.' + method, 'params': parameters}).encode(), headers={'Content-Type': 'application/json'})
    with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(request, timeout=3) as response:
        value = json.load(response)
    if 'error' in value:
        raise RuntimeError(value['error'])
    return value['result']


def extract_one(item):
    if shutil.disk_usage(DATA).free < 200 * 1024 ** 3:
        raise RuntimeError("Insufficient HDD headroom before extraction; archives preserved")
    from download_wikipedia import extract
    output = SOURCES / (item['wiki'] + '.jsonl.zst')
    started = time.monotonic()
    count = extract(DATA / 'downloads' / item['filename'], output, 0, wiki=item['wiki'])
    write_json(SOURCES / (item['wiki'] + '.json'), {**item, 'articles': count, 'path': str(output), 'bytes': output.stat().st_size, 'seconds': time.monotonic() - started})


def verify_archive(item, path):
    if path.stat().st_size != SIZES[item['wiki']]:
        raise RuntimeError('Official archive byte count mismatch: ' + item['wiki'])
    receipt = path.with_name(path.name + '.verified.json')
    if receipt.exists() and json.loads(receipt.read_text()).get('sha1') == item['sha1']:
        return
    status('verifying_archive', wiki=item['wiki'])
    actual = digest(path)
    if actual != item['sha1']:
        raise RuntimeError('Official SHA-1 mismatch; archive preserved: ' + str(path))
    write_json(receipt, item)


def download_and_extract(items):
    downloads, extraction, outputs = [], {}, []
    mirror_file = DATA / 'downloads/mirror-urls.json'
    transports = json.loads(mirror_file.read_text()) if mirror_file.exists() else {}
    try:
        for number, item in enumerate(items):
            wiki = item['wiki']
            manifest = (DATA / 'downloads' / (wiki + '-latest-sha1sums.txt')).read_text()
            if not re.search(r'^' + re.escape(item['sha1']) + r'\s+' + re.escape(item['filename']) + r'$', manifest, re.M):
                raise RuntimeError('Pinned source differs from official checksum manifest: ' + wiki)
            if not item['url'].startswith('https://dumps.wikimedia.org/' + wiki + '/'):
                raise RuntimeError('Unexpected non-official archive URL')
            archive = DATA / 'downloads' / item['filename']
            partial = archive.with_suffix(archive.suffix + '.part')
            if archive.exists():
                verify_archive(item, archive)
                continue
            output = (LOG / (wiki + '-download.log')).open('a')
            outputs.append(output)
            environment = os.environ.copy()
            environment['LD_LIBRARY_PATH'] = '/tmp/search-engine-download-tools/usr/lib/x86_64-linux-gnu:' + str(ROOT / 'data/download-tools/usr/lib/x86_64-linux-gnu')
            connections = 1  # Honor the official endpoint's rate limits.
            port = 16801 + number
            command = [str(ROOT / 'data/download-tools/usr/bin/aria2c'), '--continue=true', f'--split={connections}', f'--max-connection-per-server={connections}', '--min-split-size=16M', '--file-allocation=none', '--auto-file-renaming=false', '--allow-overwrite=true', '--max-tries=20', '--retry-wait=30', '--connect-timeout=30', '--timeout=120', '--summary-interval=30', '--show-console-readout=false', '--console-log-level=warn', '--enable-rpc=true', '--rpc-listen-all=false', f'--rpc-listen-port={port}', '--dir', str(partial.parent), '--out', partial.name, transports.get(wiki, item['url'])]
            process = subprocess.Popen(command, stdout=output, stderr=subprocess.STDOUT, env=environment, preexec_fn=low_priority)
            downloads.append({'item': item, 'process': process, 'port': port, 'partial': partial, 'archive': archive, 'bytes': 0, 'rate': 0, 'retry_after': 0, 'retries': 0, 'done': False})
        while True:
            progress = []
            for transfer in downloads:
                if transfer['done']:
                    continue
                item, process = transfer['item'], transfer['process']
                transfer['rate'] = 0
                if process.poll() is not None:
                    if process.returncode != 0:
                        raise RuntimeError(item['wiki'] + ': downloader exited; resumable partial preserved')
                    partial = transfer['partial']
                    verify_archive(item, partial)
                    partial.replace(transfer['archive'])
                    partial.with_name(partial.name + '.verified.json').replace(transfer['archive'].with_name(transfer['archive'].name + '.verified.json'))
                    transfer['done'] = True
                    continue
                try:
                    active = rpc(transfer['port'], 'tellActive', [['completedLength', 'downloadSpeed']])
                    if active:
                        transfer['bytes'] = int(active[0]['completedLength'])
                        transfer['rate'] = int(active[0]['downloadSpeed'])
                    else:
                        stopped = rpc(transfer['port'], 'tellStopped', [0, 1, ['status', 'completedLength', 'errorMessage']])
                        if stopped and stopped[0]['status'] == 'complete':
                            transfer['bytes'] = SIZES[item['wiki']]
                            rpc(transfer['port'], 'shutdown', [])
                        elif stopped and stopped[0]['status'] == 'error':
                            transfer['bytes'] = int(stopped[0]['completedLength'])
                            transfer['error'] = stopped[0].get('errorMessage', '')
                            if not transfer['retry_after']:
                                transfer['retry_after'] = time.monotonic() + 120
                            if time.monotonic() >= transfer['retry_after']:
                                if transfer['retries'] >= 5:
                                    raise RuntimeError(item['wiki'] + ': repeated transfer error after backoff: ' + transfer['error'])
                                rpc(transfer['port'], 'addUri', [[transports.get(item['wiki'], item['url'])], {'dir': str(transfer['partial'].parent), 'out': transfer['partial'].name, 'continue': 'true', 'split': '1', 'max-connection-per-server': '1', 'auto-file-renaming': 'false', 'allow-overwrite': 'true'}])
                                transfer['retries'] += 1
                                transfer['retry_after'] = time.monotonic() + 120
                except (urllib.error.URLError, ConnectionError):
                    pass  # Startup/shutdown race; process status is checked next tick.
                speed = transfer['rate']
                progress.append({'wiki': item['wiki'], 'pid': process.pid, 'bytes': transfer['bytes'], 'expected_bytes': SIZES[item['wiki']], 'bytes_per_second': speed, 'remaining_seconds_at_recent_rate': round((SIZES[item['wiki']] - transfer['bytes']) / speed) if speed else None, 'last_error': transfer.get('error'), 'retries': transfer['retries']})
            # Decode a verified completed language while the other download runs.
            for item in items:
                wiki = item['wiki']
                receipt = SOURCES / (wiki + '.json')
                if receipt.exists():
                    saved = json.loads(receipt.read_text())
                    if saved['sha1'] != item['sha1'] or not Path(saved['path']).exists() or Path(saved['path']).stat().st_size != saved['bytes']:
                        raise RuntimeError('Extracted-source receipt mismatch: ' + wiki)
                    continue
                archive = DATA / 'downloads' / item['filename']
                if archive.exists() and wiki not in extraction:
                    output = (LOG / (wiki + '-extract.log')).open('a')
                    outputs.append(output)
                    extraction[wiki] = subprocess.Popen([sys.executable, '-u', str(Path(__file__).resolve()), str(DATA), '--extract-only', wiki], cwd=ROOT, stdout=output, stderr=subprocess.STDOUT, preexec_fn=low_priority)
                if wiki in extraction and extraction[wiki].poll() is not None and extraction[wiki].returncode != 0:
                    raise RuntimeError(wiki + ': extraction failed; see extraction log')
            details = {}
            for wiki, process in extraction.items():
                checkpoint = SOURCES / (wiki + '.jsonl.zst.progress.json')
                details[wiki] = json.loads(checkpoint.read_text()) if checkpoint.exists() else {'articles': 0}
                details[wiki]['complete'] = (SOURCES / (wiki + '.json')).exists()
            if all(transfer['done'] for transfer in downloads) and all((SOURCES / (item['wiki'] + '.json')).exists() for item in items):
                break
            status('downloading_and_extracting' if extraction else 'downloading', downloads=progress, extractions=details, hdd_free_bytes=shutil.disk_usage(DATA).free)
            time.sleep(15)
    finally:
        for process in [t['process'] for t in downloads] + list(extraction.values()):
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=15)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()
        for output in outputs:
            output.close()


def combine(items):
    target, receipt = DATA / 'documents.jsonl.zst', DATA / 'combined-source.json'
    if receipt.exists():
        saved = json.loads(receipt.read_text())
        if not target.exists() or target.stat().st_size != saved['bytes']:
            raise RuntimeError('Combined-source receipt mismatch')
        return saved
    counts, last = {}, 0
    partial = target.with_suffix(target.suffix + '.part')
    status('combining')
    with partial.open('wb') as output:
        encoder = subprocess.Popen(['zstd', '-q', '-T1', '-3', '-c'], stdin=subprocess.PIPE, stdout=output, preexec_fn=low_priority)
        try:
            for item in items:
                wiki = item['wiki']
                counts[wiki] = 0
                decoder = subprocess.Popen(['zstd', '-q', '-dc', str(SOURCES / (wiki + '.jsonl.zst'))], stdout=subprocess.PIPE, preexec_fn=low_priority)
                try:
                    for line in decoder.stdout:
                        doc = json.loads(line)
                        last += 1
                        if last > 0xffffffff:
                            raise RuntimeError('Combined IDs exceed u32')
                        doc.setdefault('metadata', {}).update(source_wiki=wiki, source_page_id=doc['id'])
                        doc['id'] = last
                        encoder.stdin.write((json.dumps(doc, ensure_ascii=False) + '\n').encode())
                        counts[wiki] += 1
                        if last % 100000 == 0:
                            status('combining', documents=last, counts=counts.copy())
                    decoder.stdout.close()
                    if decoder.wait() != 0:
                        raise RuntimeError('Source decompression failed')
                finally:
                    if decoder.poll() is None:
                        decoder.terminate()
                        decoder.wait()
            encoder.stdin.close()
            if encoder.wait() != 0:
                raise RuntimeError('Combined compression failed')
        finally:
            if encoder.poll() is None:
                encoder.terminate()
                encoder.wait()
    for item in items:
        expected = json.loads((SOURCES / (item['wiki'] + '.json')).read_text())['articles']
        if counts[item['wiki']] != expected or expected == 0:
            raise RuntimeError('Combined-source article count mismatch')
    partial.replace(target)
    result = {'wiki': 'enwiki+frwiki', 'documents': last, 'counts': counts, 'bytes': target.stat().st_size, 'id_policy': 'sequential enwiki then frwiki; originals retained in metadata.source_page_id', 'sources': items}
    write_json(receipt, result)
    return result


def build_index(expected):
    index = DATA / 'index'
    if not (index / 'manifest.json').exists():
        plan = DATA / 'merge-recovery-plan.json'
        if plan.exists():
            # Never turn a failed merge recovery into another full tokenization.
            marker = DATA / 'merge-recovery-started.json'
            if marker.exists():
                raise RuntimeError('Previous merge recovery needs inspection; preserving all outputs')
            write_json(marker, {'started': datetime.datetime.now(datetime.timezone.utc).isoformat()})
            command = [str(ROOT / 'target/release/web-ui'), '--resume-index', str(index), str(plan)]
        else:
            if index.exists():
                preserved = index.with_name('index-incomplete-' + datetime.datetime.now().strftime('%Y%m%d-%H%M%S'))
                index.rename(preserved)
                status('preserved_incomplete_index', path=str(preserved))
            command = [str(ROOT / 'target/release/web-ui'), '--build-index', str(DATA / 'documents.jsonl.zst'), str(index)]
        started = time.monotonic()
        with (LOG / 'index-build.log').open('a') as output:
            process = subprocess.Popen(command, cwd=ROOT, stdout=output, stderr=subprocess.STDOUT, preexec_fn=low_priority)
            while process.poll() is None:
                with (LOG / 'index-build.log').open('rb') as source:
                    source.seek(max(0, source.seek(0, 2) - 8192))
                    matches = re.findall(r'Tokenized (\d+) documents', source.read().decode(errors='replace'))
                status('merging_saved_postings' if plan.exists() else 'indexing', elapsed_seconds=time.monotonic() - started, tokenized_documents=expected['documents'] if plan.exists() else (int(matches[-1]) if matches else 0), source=str(DATA / 'documents.jsonl.zst'))
                time.sleep(15)
            if process.returncode:
                raise RuntimeError('Combined index build failed; see index-build.log')
    manifest = json.loads((index / 'manifest.json').read_text())
    if manifest['documents'] != expected['documents'] or manifest.get('wiki') != 'enwiki+frwiki' or manifest.get('version') != 5:
        raise RuntimeError('Combined index count/identity/version mismatch')
    return index, manifest


def get_json(url, data=None):
    request = urllib.request.Request(url, data=json.dumps(data).encode() if data is not None else None, headers={'Content-Type': 'application/json'})
    with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(request, timeout=60) as response:
        return json.load(response)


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
                           stdout=subprocess.PIPE, check=True, timeout=15,
                           preexec_fn=low_priority).stdout
    if len(block) != decoded:
        raise RuntimeError('Indexed document block size mismatch')
    document = json.loads(block[start:start + length])
    if document['id'] != document_id:
        raise RuntimeError('Indexed document identity mismatch')
    return document


def serve(index, manifest, source):
    check = socket.socket()
    check.bind(('0.0.0.0', 3000))
    check.close()
    environment = os.environ.copy()
    environment.update(SEARCH_ADDR='0.0.0.0:3000', SEARCH_AUX_TERMS='content:the,content:of', SEARCH_AUX_MEMORY_MIB='128', SEARCH_AUX_MIN_DF='0.5', SEARCH_AUX_TIMEOUT_SECS='180', SEARCH_AUX_MAX_WORK='100000000')
    with (LOG / 'web-ui.log').open('a') as output:
        process = subprocess.Popen([str(ROOT / 'target/release/web-ui'), str(index)], cwd=ROOT, env=environment, stdout=output, stderr=subprocess.STDOUT, preexec_fn=low_priority)
        status('preparing_auxiliary_and_starting_web', pid=process.pid, port=3000, log=str(LOG / 'web-ui.log'))
        ready = None
        for _ in range(240):
            if process.poll() is not None:
                raise RuntimeError('Full web UI startup failed; see web-ui.log')
            try:
                ready = get_json('http://127.0.0.1:3000/api/playground')
                break
            except (urllib.error.URLError, ConnectionError):
                time.sleep(2)
        if ready is None or ready['documents'] != manifest['documents'] or ready['wiki'] != 'enwiki+frwiki' or not ready['auxiliary']['ready']:
            raise RuntimeError('Full combined corpus/auxiliary readiness mismatch')
        verification = []
        french_verified = False
        for term in ['ÉCOLE', 'ÉLECTROMAGNÉTISME']:
            script = f'load(TITLE,"{term}",NONE).limit(3)'
            answer = get_json('http://127.0.0.1:3000/api/query', {'script': script, 'level': 'profile', 'result_limit': 3, 'batch_size': 3})
            if answer.get('error') or answer['result_count'] == 0:
                raise RuntimeError('Accented query verification failed: ' + term)
            rows = get_json(f"http://127.0.0.1:3000/api/runs/{answer['id']}/results?size=3")
            for row in rows['items']:
                if row['url'].startswith('https://fr.wikipedia.org/'):
                    raw = indexed_document(index, int(row['id']))
                    if (raw['url'] != row['url'] or raw['metadata']['source_wiki'] != 'frwiki'
                            or not raw['metadata'].get('source_page_id')):
                        raise RuntimeError('French provenance verification failed')
                    with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(
                            f"http://127.0.0.1:3000/api/documents/{row['id']}/raw", timeout=30) as response:
                        if response.read().decode('utf-8') != raw['text']:
                            raise RuntimeError('French raw-text endpoint verification failed')
                    row['verified_source_wiki'] = 'frwiki'
                    row['verified_source_page_id'] = raw['metadata']['source_page_id']
                    french_verified = True
            verification.append({'script': script, 'answer': answer, 'rows': rows})
        if not french_verified:
            raise RuntimeError('Accented queries returned no French document to verify')
        script = 'load(TITLE,"science",NONE).and_not(load(CONTENT,"the",NONE)).limit(3)'
        answer = get_json('http://127.0.0.1:3000/api/query', {'script': script, 'level': 'profile', 'result_limit': 3, 'batch_size': 3})
        if answer.get('error') or '[complement]' not in answer['plan_text']:
            raise RuntimeError('Prepared auxiliary-list query verification failed')
        verification.append({'script': script, 'answer': answer})
        write_json(DATA / 'startup-verification.json', {'ready': ready, 'queries': verification, 'external_reachability_tested': False})
        status('serving', pid=process.pid, address='0.0.0.0:3000', documents=manifest['documents'], counts=source['counts'], auxiliary=ready['auxiliary'], external_reachability_tested=False)
        result = process.wait()
        raise RuntimeError(f'Web UI exited with status {result}')


def main():
    DATA.mkdir(parents=True, exist_ok=True)
    LOG.mkdir(exist_ok=True)
    SOURCES.mkdir(exist_ok=True)
    items = json.loads((DATA / 'downloads/sources.json').read_text())
    if len(sys.argv) > 3 and sys.argv[2] == '--extract-only':
        extract_one(next(item for item in items if item['wiki'] == sys.argv[3]))
        return
    lock = (DATA / 'pipeline.lock').open('a')
    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    free = shutil.disk_usage(DATA).free
    if free < 400 * 1024 ** 3:
        raise RuntimeError(f'Insufficient HDD headroom: {free} bytes; require 400 GiB')
    download_and_extract(items)
    source = combine(items)
    index, manifest = build_index(source)
    status('index_ready', documents=manifest['documents'], index=str(index), counts=source['counts'])
    serve(index, manifest, source)


if __name__ == '__main__':
    try:
        main()
    except Exception as error:
        if DATA.exists():
            status('failed', error=str(error))
        raise
