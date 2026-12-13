"""Exercise the paired comparison's failure cases without opening an article index."""
import copy
import math
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).parent/"blocks"))
from bench import fixed, verify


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


if __name__ == "__main__":
    unittest.main()
