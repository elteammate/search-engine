"""Local article evaluation tests. No network, dump or numerical stack needed."""
from collections import Counter
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).parent / "article"))
from collection import canonical, digest
from evidence import clean_wikitext, locate
from links import links, words
from panel import allocate, components


class Evidence(unittest.TestCase):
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
