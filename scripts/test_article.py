"""Local article evaluation tests. No network, dump or numerical stack needed."""
from collections import Counter
import json
from math import log2
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest

sys.path[:0] = [str(Path(__file__).parent), str(Path(__file__).parent / "article")]
from audit_article_sources import audit_link, audit_passage
from check_scores import scores
from collection import batch, canonical, client, digest, save, write_rows
from entities import describe, questions
from evidence import audit, clean_wikitext, locate
from links import links, words
from panel import allocate, components
from replay import panel


class ArticlePipes(unittest.TestCase):
    def test_json_lines_and_process_failures(self):
        rows = ["été\u2028matin", {"query": "lune"}]
        echo = [sys.executable, "-c", "import sys\nfor line in sys.stdin: print(line, end='', flush=True)"]
        self.assertEqual(list(batch(echo, rows)), rows)
        with client(*echo) as send:
            self.assertEqual([send(row) for row in rows], rows)
        failed = [sys.executable, "-c", "import sys; sys.stdin.read(); sys.exit(1)"]
        with self.assertRaises(ValueError):
            list(batch(failed, rows))
        with self.assertRaises(ValueError):
            with client(*failed):
                pass

    def test_reports_are_new_files_outside_published_directories(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            report = root / "scores.json"
            pending = report.with_suffix(".pending")
            pending.write_text("keep")
            expected = {"hits": ["été"]}
            save(report, expected)
            with self.assertRaises(FileExistsError):
                save(report, {})
            self.assertEqual(json.loads(report.read_text()), expected)
            self.assertEqual(pending.read_text(), "keep")
            (root / "manifest.json").write_text("{}")
            with self.assertRaisesRegex(ValueError, "inside snapshot"):
                save(root / "new.json", {})
            self.assertFalse((root / "new.json").exists())

    def test_checkpoint_publication_preserves_prior_outputs_and_pending_files(self):
        with TemporaryDirectory() as tmp:
            dest = Path(tmp) / "000000.jsonl"
            pending = dest.with_suffix(".pending")
            pending.write_bytes(b"unrelated")
            with self.assertRaises(TypeError):
                write_rows(dest, [1, object()])
            self.assertFalse(dest.exists())
            write_rows(dest, [1, 2])
            with self.assertRaises(FileExistsError):
                write_rows(dest, [3])
            self.assertEqual(dest.read_bytes(), b"1\n2\n")
            self.assertEqual(pending.read_bytes(), b"unrelated")


class Evidence(unittest.TestCase):
    def test_link_markers_identify_the_recorded_occurrence(self):
        link = "[[café|Coffee house]]"
        text = link+"<ref>"+link+"</ref>{{box|"+link+"}}"
        metadata = dict(source_wiki="frwiki", revision_id=45, source_page_id=1)
        source = dict(text=text, metadata=metadata)
        target = dict(title="Café", metadata=dict(metadata, source_page_id=2))
        ref = dict(revision=45, evidence=digest(link))
        task = dict(lang="fr", parent_id=2, target="Café", query="Coffee house", evidence=ref)
        for i, start in enumerate((0, text.index(link, 1), text.rindex(link))):
            ref.update(start=start, end=start+len(link))
            self.assertEqual(audit_link(task, source, target), i == 0)
        ref["revision"] += 1
        with self.assertRaises(ValueError):
            audit_link(task, source, target)

    def test_passage_recheck_requires_original_grade_and_exact_offset(self):
        text = "A whole sequence of words from the original positive passage is required"
        task = dict(lang="en", qid="q", gold=[1])
        page = dict(title="Test", text="[[Prefix]] "+text,
                    metadata=dict(source_wiki="enwiki", revision_id=4, source_page_id=5))
        inputs = {"5#3": ("Test", text)}, {"q": {"5#3"}}
        ref = dict(passage_id="5#3", id=1, revision=4, text_hash=digest(text), normalized_offset=7)
        audit_passage(task, ref, page, inputs)
        with self.assertRaises(ValueError):
            audit_passage(task, dict(ref, normalized_offset=6), page, inputs)
        with self.assertRaises(ValueError):
            audit_passage(task, ref, page, (inputs[0], {"q": set()}))

    def test_rust_recount_includes_misses_and_rejects_duplicates(self):
        gold = [2, 11, 51]
        values = scores(list(range(1, 51)), gold)
        self.assertAlmostEqual(values["ndcg10"], (1/log2(3)) / (1+1/log2(3)+.5))
        self.assertEqual((values["rr10"], values["r10"], values["r50"]), (.5, 1/3, 2/3))
        self.assertEqual(sum(scores([], gold).values()), 0.)
        with self.assertRaises(ValueError):
            scores([2, 2], gold)
        with self.assertRaises(ValueError):
            scores([2], [2, 2])

    def test_timing_aliases_only_use_distinct_training_groups(self):
        rows = [dict(group=i, lang=lang, kind=kind, qid=f"{lang}-{i}")
                for lang in ("en", "fr") for i in range(6) for kind in ("alias", "title")]
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root/"train.jsonl").write_text("".join(json.dumps(r)+"\n" for r in rows))
            sample = panel(root, 3, aliases=True)
            self.assertEqual(Counter(r["lang"] for r in sample), Counter(en=3, fr=3))
            self.assertEqual(len({r["group"] for r in sample}), 6)
            self.assertTrue(all(r["kind"] == "alias" for r in sample))
            with self.assertRaises(ValueError):
                panel(root, 4, aliases=True)

    def test_edition_counts_distinguish_shared_and_translated_titles(self):
        pairs = [dict(en=dict(title="Paris"), fr=dict(title="Paris")),
                 dict(en=dict(title="Earth"), fr=dict(title="Terre"))]
        self.assertEqual(list(questions(pairs)),
                         [(0, "shared", "Paris"), (1, "en", "Earth"), (1, "fr", "Terre")])
        shared = describe([dict(kind="shared", ranks=dict(en=1, fr=2))])
        self.assertEqual(shared["either1"], 1)
        self.assertEqual(shared["both10"], 1)
        self.assertNotIn("own1", shared)
        translated = describe([dict(kind="fr", ranks=dict(en=1, fr=11)),
                               dict(kind="fr", ranks=dict(en=None, fr=None))])
        self.assertEqual(translated["queries"], 2)
        self.assertEqual(translated["alternate10"], 1)
        self.assertEqual(translated["own10"], 0)
        self.assertEqual(translated["both50"], 1)

    def test_passage_credit_is_positive_only_and_collapses_by_article(self):
        # Page 7 has two surviving positives and a negative. Page 8 drifted,
        # and page 10 only has a negative. Neither negative labels a page.
        topics = [dict(lang="en", origin="dev", qid="x", query="book",
                       positives=["7#1", "7#2", "8#3", "9#4"],
                       negative_passages=["7#0", "10#3"])]
        evidence = {
            ("en", "7#1"): dict(id=17, status="raw"),
            ("en", "7#2"): dict(id=17, status="markup"),
            ("en", "8#3"): dict(id=18, status="passage_changed"),
            ("en", "9#4"): dict(unconfirmed_id=19, status="title_changed"),
        }
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            audit(topics, evidence, root)
            topic = json.loads((root/"topics.jsonl").read_text())
            counts = json.loads((root/"alignment.json").read_text())["en-dev"]
        self.assertEqual(topic["gold"], [17])
        self.assertEqual(topic["avoid"], [18, 19])
        self.assertEqual(counts["mixed_parents"], 1)
        self.assertEqual(counts["positive_parents"], 3)
        self.assertEqual(counts["verified_pages"], 1)
        self.assertEqual(counts["negatives_projected"], 0)

    def test_text_survival_is_stricter_than_a_title_or_fragment_match(self):
        sentence = "The café near the river has been home to seven geese since 2009."
        markup = "<!-- old --> The [[coffeehouse|café]] near the river <ref>x</ref> has {{cite|other}} been home to seven geese since 2009."
        clean = words(clean_wikitext(markup))
        self.assertEqual(locate(sentence, words(markup), clean), ("markup", 0))
        self.assertEqual(locate(sentence, clean, clean), ("raw", 0))
        self.assertEqual(locate(sentence.replace("2009", "2008"), clean, clean)[0], "passage_changed")
        self.assertEqual(locate("seven geese", clean, clean)[0], "too_short")
        hidden = "<!-- " + sentence + " -->"
        self.assertEqual(locate(sentence, words(hidden), words(clean_wikitext(hidden)))[0], "raw_only")
        self.assertEqual(canonical("Cafe\u0301_a"), "Café a")

    def test_literal_alias_evidence(self):
        text = "[[Page|Page]] [[real_target|display text]] [[File:Image.jpg|test file]] [[Red#Here|some place]]"
        out = links(dict(id=8, title="Other", text=text, metadata=dict(source_wiki="enwiki", revision_id=81)))
        self.assertEqual(len(out), 1)
        r = out[0]
        self.assertEqual((r["alias"], r["target"]), ("display text", "Real target"))
        self.assertEqual(digest(text[r["start"]:r["end"]]), r["evidence"])

    def test_transitive_groups_and_holdout_isolation(self):
        def row(uid, origin, query, pid, gold):
            return dict(uid=uid, lang="fr", kind="topical", titles=[], positives=[pid],
                        origin=origin, gold=gold, query=query)
        rows = [
            row("a", "train", "one two three four five six", "80#0", [1]),
            row("b", "dev", "one two three four five six seven", "90#0", [2]),
            row("c", "dev", "other question", "90#1", [2]),
            row("d", "dev", "genuine new topic", "4#1", [4]),
            row("e", "dev", "identity only", "88#0", []),
        ]
        self.assertEqual(sorted(map(len, components(rows))), [1, 1, 3])
        splits, dropped = allocate(rows)
        self.assertEqual(dropped, Counter(dev_overlap=2, dev_no_evidence=1))
        self.assertEqual([r["uid"] for r in splits["test"]], ["d"])
        self.assertEqual([r["uid"] for r in splits["train"]], ["a"])
        self.assertNotEqual(splits["train"][0]["group"], splits["test"][0]["group"])


if __name__ == "__main__":
    unittest.main()
