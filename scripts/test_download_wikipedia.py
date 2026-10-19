import bz2
import json
import io
from pathlib import Path
import tempfile
import unittest

from download_wikipedia import extract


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
            archive.write_bytes(bz2.compress(xml.encode()))
            self.assertEqual(extract(archive, output, 0), 2)
            rows = [json.loads(line) for line in output.read_text().splitlines()]
            self.assertEqual([row['id'] for row in rows], [1, 4])
            self.assertEqual(rows[0]['text'], 'A & B')
            self.assertEqual(rows[0]['metadata'], {
                'last_edited_at': '2026-05-18T12:42:53Z',
                'revision_id': 101, 'parent_revision_id': 99,
                'content_model': 'wikitext', 'content_format': 'text/x-wiki',
                'text_sha1': 'abc123',
            })
            self.assertTrue(all(value is None for value in rows[1]['metadata'].values()))
            self.assertTrue(rows[0]['url'].endswith('Caf%C3%A9'))
            self.assertEqual(extract(archive, output, 1), 1)
            self.assertEqual(len(output.read_text().splitlines()), 1)
            sample = Path(directory) / 'sample.xml.bz2'
            with io.BytesIO(archive.read_bytes()) as stream:
                self.assertEqual(extract(stream, output, 1, sample), 1)
            self.assertEqual(extract(sample, output, 0), 1)
            self.assertEqual(json.loads(output.read_text())['title'], 'Café')

    def test_english_wikipedia_urls(self):
        xml = '<mediawiki><page><title>English article</title><ns>0</ns><id>1</id><revision><text>Example</text></revision></page></mediawiki>'
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / 'documents.jsonl'
            self.assertEqual(extract(io.BytesIO(bz2.compress(xml.encode())), output, 1, wiki='enwiki'), 1)
            row = json.loads(output.read_text())
            self.assertEqual(row['url'], 'https://en.wikipedia.org/wiki/English_article')


if __name__ == '__main__':
    unittest.main()
