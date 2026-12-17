import bz2
from hashlib import sha1 as digest
import json
import io
from pathlib import Path
import tempfile
import subprocess
import unittest
from unittest.mock import patch

import combined_wikipedia
import download_wikipedia
from download_wikipedia import download, extract, extract_to, sha1


class ExtractionTests(unittest.TestCase):
    def test_namespace_redirect_filter_and_limit(self):
        xml = '''<mediawiki xmlns="http://www.mediawiki.org/xml/export-0.11/">
        <page><title>Café</title><ns>0</ns><id>1</id><revision><id>101</id><parentid>99</parentid><timestamp>2026-05-18T12:42:53Z</timestamp><model>wikitext</model><format>text/x-wiki</format><text>A &amp; B</text><sha1>abc123</sha1></revision></page>
        <page><title>Alias</title><ns>0</ns><id>2</id><redirect title="Café"/><revision><text>redirect</text></revision></page>
        <page><title>Talk:Café</title><ns>1</ns><id>3</id><revision><text>talk</text></revision></page>
        <page><title>Second</title><ns>0</ns><id>4</id><revision><text>article</text></revision></page>
        </mediawiki>'''
        with tempfile.TemporaryDirectory() as directory:
            archive = Path(directory) / 'test.xml.bz2'
            output = Path(directory) / 'documents.jsonl'
            raw = xml.encode()
            split = len(raw) // 2
            archive.write_bytes(bz2.compress(raw[:split]) + bz2.compress(raw[split:]))
            self.assertEqual(extract(archive, output, 0), 2)
            rows = [json.loads(line) for line in output.read_text().splitlines()]
            self.assertEqual([row['id'] for row in rows], [1, 4])
            self.assertEqual(rows[0]['text'], 'A & B')
            self.assertEqual(rows[0]['metadata'], {
                'source_wiki':'simplewiki','source_page_id':1,
                'last_edited_at': '2026-05-18T12:42:53Z',
                'revision_id': 101, 'parent_revision_id': 99,
                'content_model': 'wikitext', 'content_format': 'text/x-wiki',
                'text_sha1': 'abc123',
            })
            self.assertTrue(all(value is None for key,value in rows[1]['metadata'].items() if key not in ('source_wiki','source_page_id')))
            self.assertTrue(rows[0]['url'].endswith('Caf%C3%A9'))
            with self.assertRaises(FileExistsError):
                extract(archive, output, 1)
            self.assertEqual(len(output.read_text().splitlines()), 2)
            output = Path(directory) / 'limited.jsonl'
            self.assertEqual(extract(archive, output, 1), 1)
            self.assertEqual(len(output.read_text().splitlines()), 1)
            sample = Path(directory) / 'sample.xml.bz2'
            output = Path(directory) / 'stream.jsonl'
            with io.BytesIO(archive.read_bytes()) as stream:
                self.assertEqual(extract(stream, output, 1, sample), 1)
            output = Path(directory) / 'sample.jsonl'
            self.assertEqual(extract(sample, output, 0), 1)
            self.assertEqual(json.loads(output.read_text())['title'], 'Café')

    def test_english_wikipedia_urls(self):
        xml = '<mediawiki><page><title>English article</title><ns>0</ns><id>1</id><revision><text>Example</text></revision></page></mediawiki>'
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / 'documents.jsonl'
            self.assertEqual(extract(io.BytesIO(bz2.compress(xml.encode())), output, 1, wiki='enwiki'), 1)
            row = json.loads(output.read_text())
            self.assertEqual(row['url'], 'https://en.wikipedia.org/wiki/English_article')
            english_row=row
            output = Path(directory) / 'french.jsonl'
            self.assertEqual(extract(io.BytesIO(bz2.compress(xml.replace('English article','École française').encode())), output, 1, wiki='frwiki'), 1)
            row=json.loads(output.read_text())
            self.assertEqual(row['url'],'https://fr.wikipedia.org/wiki/%C3%89cole_fran%C3%A7aise')
            self.assertEqual(row['metadata']['source_wiki'],'frwiki')
            self.assertEqual(row['metadata']['source_page_id'],1)

            compressed = Path(directory) / 'documents.jsonl.zst'
            self.assertEqual(extract(io.BytesIO(bz2.compress(xml.encode())), compressed, 0, wiki='enwiki'), 1)
            decoded = subprocess.check_output(['zstd', '-q', '-dc', compressed])
            self.assertEqual(json.loads(decoded), english_row)
            self.assertFalse(Path(str(compressed) + '.part').exists())

    def test_local_archives(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            pins = []
            for wiki, title in [('enwiki', 'School'), ('frwiki', 'École')]:
                archive = root / f'{wiki}-20261001-pages-articles-multistream.xml.bz2'
                xml = f'''<mediawiki><page><ns>0</ns><id>3</id><redirect/></page>
                <page><title>{title}</title><ns>0</ns><id>99</id>
                <revision><id>7</id><text>abc</text></revision></page></mediawiki>'''
                archive.write_bytes(bz2.compress(xml.encode()))
                pins.append((wiki, sha1(archive), archive.stat().st_size, 1))

            def run(args):
                with patch('sys.argv', ['combined_wikipedia.py', str(root), *args]), \
                     patch.object(combined_wikipedia, 'PINNED', pins):
                    combined_wikipedia.main()

            out = root / 'both'
            run([str(out)])
            with self.assertRaises(FileExistsError):
                run([str(out)])
            docs = out / 'documents.jsonl.zst'
            rows = [json.loads(line) for line in subprocess.check_output(['zstd', '-qdc', docs]).splitlines()]
            self.assertEqual([(r['id'], r['metadata']['source_wiki'], r['metadata']['source_page_id'])
                              for r in rows], [(1, 'enwiki', 99), (2, 'frwiki', 99)])
            receipt = json.loads((out / 'combined-source.json').read_text())
            self.assertEqual(receipt['counts'], {'enwiki': 1, 'frwiki': 1})
            self.assertEqual(receipt['bytes'], docs.stat().st_size)
            english = root / 'english'
            run([str(english), '--english-only'])
            native = json.loads(subprocess.check_output(['zstd', '-qdc', english / docs.name]))
            self.assertEqual(native, dict(rows[0], id=99))
            with self.assertRaisesRegex(ValueError, 'u32'):
                extract_to(archive, io.StringIO(), 'frwiki', offset=2**32-1)

            for i, wrong in enumerate([('frwiki', '0'*40, pins[1][2], 1), (*pins[1][:3], 2)]):
                pins[1] = wrong
                bad = root / f'bad-{i}'
                with self.assertRaises(ValueError):
                    run([str(bad)])
                self.assertEqual(list(bad.iterdir()), [])

    def test_occupied_archive_and_link(self):
        with tempfile.TemporaryDirectory() as directory:
            archive = Path(directory) / 'dump'
            archive.write_bytes(b'keep')
            link = Path(directory) / 'output'
            link.symlink_to(archive)
            with self.assertRaises(ValueError):
                download('unused', archive, '0'*40)
            with self.assertRaises(FileExistsError):
                extract(archive, link, 1)
            self.assertEqual(archive.read_bytes(), b'keep')

    def test_no_extraction_or_directory_creation_inside_snapshot(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(download_wikipedia, 'request') as fetch:
            root = Path(directory)
            snapshot = root / 'index'
            snapshot.mkdir()
            marker = snapshot / 'manifest.json'
            marker.write_text('{}')
            alias = root / 'alias'
            alias.symlink_to(snapshot, target_is_directory=True)
            for path in (snapshot, alias):
                with self.assertRaisesRegex(ValueError, 'inside snapshot'):
                    extract(root / 'missing', path / 'output', 1)
                with self.assertRaisesRegex(ValueError, 'inside snapshot'):
                    combined_wikipedia.extract_dumps(root, path / 'combined')
                with patch('sys.argv', ['download_wikipedia.py', '--output-dir', str(path / 'sample')]):
                    with self.assertRaisesRegex(ValueError, 'inside snapshot'):
                        download_wikipedia.main()
            fetch.assert_not_called()
            self.assertEqual(list(snapshot.iterdir()), [marker])

    def test_parent_traversal_cannot_create_a_directory_before_leaving_a_snapshot(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(download_wikipedia, 'request') as fetch:
            root = Path(directory)
            index = root / 'index'
            index.mkdir()
            marker = index / 'manifest.json'
            marker.touch()
            dest = index / 'missing' / '..' / '..' / 'out'
            with self.assertRaises(FileNotFoundError):
                combined_wikipedia.extract_dumps(root, dest)
            with patch('sys.argv', ['download_wikipedia.py', '--output-dir', str(dest)]):
                with self.assertRaises(FileNotFoundError):
                    download_wikipedia.main()
            fetch.assert_not_called()
            self.assertEqual(list(index.iterdir()), [marker])
            self.assertFalse((root / 'out').exists())

    def test_sample_and_verified_cli_share_the_same_extraction(self):
        body = bz2.compress(b'<mediawiki><page><title>Science</title><ns>0</ns><id>5</id>'
                            b'<revision><text>article</text></revision></page></mediawiki>')
        name = 'frwiki-20261001-pages-articles-multistream.xml.bz2'
        manifest = f'{digest(body).hexdigest()}  {name}\n'.encode()

        def offline(url):
            if url.endswith('sha1sums.txt'):
                return io.BytesIO(manifest)
            self.assertEqual(url, f'https://mirror.invalid/frwiki/20261001/{name}')
            stream = io.BytesIO(body)
            stream.headers = {'Content-Length': str(len(body))}
            return stream

        with tempfile.TemporaryDirectory() as directory, patch.object(download_wikipedia, 'request', offline):
            root = Path(directory)
            for mode, flags in [('sample', []), ('full', ['--full-download']), ('stream', ['--no-sample'])]:
                out = root / mode
                argv = ['download_wikipedia.py', '--output-dir', str(out), '--wiki', 'frwiki',
                        '--mirror-base', 'https://mirror.invalid/frwiki', '--limit', '1', '--zstd', *flags]
                with patch('sys.argv', argv):
                    download_wikipedia.main()
                self.assertEqual((out / name).is_file(), mode == 'full')
                self.assertEqual((out / 'sample.xml.bz2').is_file(), mode == 'sample')
                self.assertEqual(json.loads((out / 'source.json').read_bytes())['articles'], 1)
                self.assertEqual((out / 'documents.jsonl.zst').read_bytes(),
                                 (root / 'sample/documents.jsonl.zst').read_bytes())


if __name__ == '__main__':
    unittest.main()
