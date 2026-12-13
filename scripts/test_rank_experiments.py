"""Small, offline checks of the experimental protocol. No training libraries needed."""
from pathlib import Path
from unittest import TestCase

from scripts.ranking.common import metrics, queries, summarize
from scripts.ranking.prepare import group_queries


class EvaluationTests(TestCase):
    def test_metrics_dont_remove_unjudged_or_missed_positives(self):
        m = metrics({2: 1, 3: 0, 4: 1}, [77, 2, 3])
        self.assertEqual(m["rr10"], .5)
        self.assertEqual(m["recall100"], .5)
        self.assertAlmostEqual(m["ndcg10"], .3868528072)
        self.assertEqual(m["judged10"], .2)
        self.assertEqual(metrics({1: 1}, [])["empty"], 1)
        with self.assertRaises(ValueError):
            metrics({1: 1}, [1, 1])
        with self.assertRaises(ValueError):
            next(queries(Path("unused"), "fr", "test"))

    def test_macro_languages_have_equal_weight(self):
        result = summarize({"en": [{"x": 0.}, {"x": .5}], "fr": [{"x": 1.}]})
        self.assertAlmostEqual(result["macro"]["x"], .625)

    def test_equivalent_questions_and_parent_passages_never_cross_splits(self):
        docs = {"1#0": ("A", "x"), "1#1": ("A", "y"), "4#0": ("B", "z")}
        rows = {
            "1": dict(query="First", labels={"1#0": 1}),
            "2": dict(query="Second", labels={"1#1": 1}),
            "3": dict(query=" SECOND?", labels={"4#0": 1}),
        }
        corpora = {"en": (docs, rows), "fr": (docs, {"4": dict(query="Un", labels={"4#0": 1})})}
        assigned, edges = group_queries(corpora)
        self.assertEqual(len(edges), 3)
        self.assertEqual(len(set(assigned.values())), 1)
        self.assertEqual(assigned["fr", "4"][1], "train")
        self.assertEqual(assigned, group_queries(dict(reversed(list(corpora.items()))))[0])
