"""Offline protocol tests with the pinned training environment."""
import unittest

import numpy as np

from audit import check_scores
from estimates import PRIMARY, holm, paired
from known import shortened
from runs import Record, inspect_pool


class ProtocolTests(unittest.TestCase):
    def test_intervals_resample_whole_cross_language_groups(self):
        rows = []
        # Group-specific changes cancel only when EN and FR share every draw.
        for i in range(20):
            for lang, delta in [("en", i / 20.), ("fr", 1 - i / 20.)]:
                scores = {}
                for a, b, k in PRIMARY:
                    scores.setdefault(a, {}).setdefault(k, delta)
                    scores.setdefault(b, {}).setdefault(k, 0.)
                rows.append(dict(lang=lang, group=str(i), scores=scores))
        result = paired(rows, PRIMARY)
        self.assertEqual(result, paired(rows, PRIMARY))
        first = result[0]
        self.assertAlmostEqual(first["macro"]["delta"], .5)
        np.testing.assert_allclose(first["macro"]["ci95"], [.5, .5], atol=1e-12)
        self.assertLess(first["en"]["ci95"][0], first["en"]["ci95"][1])
        self.assertEqual(first["macro"]["wtl"], [39, 1, 0])
        self.assertTrue(all(x["p"] <= x["holm_p"] <= 1. for x in result))

    def test_holm_adjusts_a_family_in_original_order(self):
        np.testing.assert_allclose(holm(np.array([.03, .003, .031, .2])), [.09, .012, .09, .2])

    def test_unknown_and_oracle_scoring(self):
        q = {"labels": {2: 1, 4: 0, 5: 1, 7: 1}}
        ids = [1, 4, 2, 5]
        measures = inspect_pool(q, ids)
        self.assertGreater(measures["condensed_ndcg10"], measures["ndcg10"])
        self.assertGreater(measures["oracle_ndcg10"], measures["condensed_ndcg10"])
        self.assertLess(measures["oracle_ndcg10"], 1.)
        check_scores(q["labels"], ids, measures)
        with self.assertRaises(ValueError):
            check_scores(q["labels"], [4, 2, 1, 5], measures)

    def test_pool_and_order_assertions(self):
        q = {"lang": "en", "qid": "a", "labels": {4: 1, 9: 0}}
        rec = Record(q, "snapshot")
        rec.add("l1", [4, 9], [.8, .7])
        rec.add("l2", [9, 4], [2., 0.], parent="l1")
        self.assertEqual(rec.runs["l2"]["pool"], rec.runs["l1"]["pool"])
        with self.assertRaises(ValueError):
            rec.add("other", [1, 4], [.9, .3], parent="l1")
        with self.assertRaises(ValueError):
            rec.add("ties", [9, 4], [.9, .9])

    def test_title_diagnostics_only_remove_a_trailing_qualifier(self):
        self.assertEqual(shortened("Paris (Texas)"), "Paris")
        self.assertEqual(shortened("A (test) B"), "A (test) B")


if __name__ == "__main__":
    unittest.main()
