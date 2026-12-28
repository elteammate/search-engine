"""Exercise the paired comparison's failure cases without opening an article index."""
import copy
from io import StringIO
import json
import math
from pathlib import Path
import sys
from types import SimpleNamespace
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).parent/"blocks"))
from bench import fixed, verify
from validation import check_runs


class Reply:
    def __init__(self, **replies):
        self.replies = replies

    def request(self, req):
        return copy.deepcopy(self.replies[req["ranking"]]), {}


class BlockAudit(unittest.TestCase):
    def setUp(self):
        stats = dict(postings=82, scored=70, pruned=54, minimum_match=1, total_ms=123.)
        lexical = [dict(id=12, score=2.), dict(id=16, score=2.)]
        early = dict(terms=["a", "b"], hits=lexical, stats=stats)
        final = dict(early, hits=[dict(id=16, score=9.), dict(id=12, score=-0.)])
        self.control = Reply(early=early, learned=final)
        blocks = dict(available=2, read=1, read_runs=1, bytes=300, bytes_read=120,
                      postings=80, decoded=30, rows_bypassed=68)
        self.data = dict(result=copy.deepcopy(final), audit=dict(
            lexical=[(12, 2.), (16, 2.)], df=[80, 2], payload_bytes=310, blocks=blocks))

    def replay(self, data):
        return verify(self.control, Reply(learned=data), dict(ranking="learned", limit=2), False)

    def test_preserves_order_score_bits_and_counters_but_ignores_timing(self):
        self.data["result"]["stats"]["total_ms"] = 1.
        self.assertEqual(self.replay(self.data)["result_hash"],
                         fixed(self.control.replies["learned"]))
        for changed in ([(16, 2.), (12, 2.)], [(12, 2.), (16, math.nextafter(2., 1.))]):
            sample = copy.deepcopy(self.data)
            sample["audit"]["lexical"] = changed
            with self.assertRaisesRegex(ValueError, "ordered L1"):
                self.replay(sample)
        for field in ("pruned", "minimum_match", "postings", "scored"):
            sample = copy.deepcopy(self.data)
            sample["result"]["stats"][field] += 1
            with self.assertRaisesRegex(ValueError, "final result"):
                self.replay(sample)
        self.data["result"]["hits"][1]["score"] = 0.
        with self.assertRaisesRegex(ValueError, "final result"):
            self.replay(self.data)

    def test_requires_complete_blocks_on_both_sides_of_the_accounting(self):
        for key, bad in (("read_runs", 0), ("read", 2), ("decoded", 70), ("bytes_read", 299),
                         ("rows_bypassed", 71), ("available", 1)):
            sample = copy.deepcopy(self.data)
            sample["audit"]["blocks"][key] = bad
            with self.assertRaisesRegex(ValueError, "inconsistent"):
                self.replay(sample)

    def test_validation_checks_the_archived_lexical_and_reranked_rows(self):
        final = self.data["result"]
        for hit in final["hits"]:
            hit.update(wiki="frwiki", source_page_id=hit["id"]+1)
        earlier = copy.deepcopy(final)
        pool = dict(candidates=self.control.request(dict(ranking="early"))[0]["hits"],
                    stats=dict(earlier["stats"], match_counts=[0, 58, 12]))
        task = dict(uid="x", lang="fr", group="a", kind="alias", query="a b")

        def source(root, variant, tasks, freeze):
            return iter([(task, pool if variant == "pool" else earlier)])

        def run():
            out = StringIO()
            with patch("validation.source", source):
                check_runs(Reply(learned=self.data), SimpleNamespace(root=None),
                           "learned", [task], None, out)
            return json.loads(out.getvalue())

        self.assertEqual(run()["result_hash"], fixed(final))
        pool["candidates"].reverse()
        with self.assertRaisesRegex(ValueError, "ordered lexical pool"):
            run()
        pool["candidates"].reverse()
        earlier["hits"][1]["wiki"] = "enwiki"
        with self.assertRaisesRegex(ValueError, "IDs/order/score bits"):
            run()


if __name__ == "__main__":
    unittest.main()
