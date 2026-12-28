"""Small independent tests of the symmetric-tree polynomial. No CatBoost installation needed."""
import itertools
import json
import math
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).parent/"quorum"))
from cases import cases, contrast
from polynomial import compare_coefficients, conjunction, expand, float32, serialize, value


def leaf_score(export, x):
    total = 0.
    for tree in export["trees"]:
        row = sum((float32(x[i]) > float32(b)) << bit
                  for bit, (i, b) in enumerate(tree["splits"]))
        total += tree["leaves"][row]
    return export["bias"] + export["scale"]*total


class Conversion(unittest.TestCase):
    def test_checked_in_article_model_and_real_validation_features(self):
        base = Path(__file__).resolve().parents[1]/"experiments"
        model = json.loads((base/"article-v2/models/quorum.json").read_bytes())
        vectors = json.loads((base/"quorum/vectors.json").read_bytes())["vectors"]
        rows = {r[0]["reason"]: r for r in cases()}
        self.assertEqual(len(rows), 12)
        for row, raw, _ in rows.values():
            direct = leaf_score(model, vectors[row["uid"]])
            self.assertLess(abs(raw - direct), 1e-12)
        above, below = rows["just_above"], rows["just_below"]
        self.assertEqual([r[0]["minimum"] for r in (above, below)], [3, 2])
        n, plus, minus = contrast(above, below)
        self.assertEqual(n, 294)
        self.assertTrue(plus > 1 and minus < -1 and 0 < plus+minus < .001)

    def test_nested_duplicate_thresholds_scale_bias_and_bit_order(self):
        model = dict(schema=["x", "y"], bias=1.75, scale=-.25, trees=[
            dict(splits=[(1, 0), (0, 1), (0, .25), (1, 0)], leaves=list(range(16))),
            dict(splits=[(0, .25), (1, 0)], leaves=[-1, 1, 2, 5]),
            dict(splits=[], leaves=[2]),
        ])
        coefficients = expand(model)
        self.assertEqual(conjunction([(0, .25), (0, 1), (1, 0), (1, 0)]), ((0, 1), (1, 0)))
        for row in itertools.product((0., .25, .5, 1., 2.), (-1., 0., 1.)):
            self.assertEqual(value(coefficients, row), leaf_score(model, row))
        self.assertEqual(coefficients[()], 1.5)
        self.assertEqual(coefficients[((0, .25), (1, 0))], -.25)
        self.assertTrue(all(len(key) <= 2 for key in coefficients))

    def test_strict_equality_at_float32_precision(self):
        model = dict(schema=["x"], bias=0., scale=1.,
                     trees=[dict(splits=[(0, .1)], leaves=[3., 9.])])
        coefficients = expand(model)
        for x in (.1, float32(.1), math.nextafter(float32(.1), 1.)):
            self.assertEqual(value(coefficients, [x]), 3.)
        self.assertEqual(value(coefficients, [.100001]), 9.)

    def test_cancellation_empty_model_and_serialization(self):
        tree = dict(splits=[(0, 0)], leaves=[0., .5])
        neg = dict(splits=tree["splits"], leaves=[0., -.5])
        for trees in ([], [tree, neg]):
            model = expand(dict(schema=["x"], bias=0, scale=1., trees=trees))
            self.assertEqual(model, {(): 0.})
            self.assertEqual(serialize(model, ["x"]), dict(schema=["x"], intercept=0., terms=[]))

    def test_invalid_input_and_drift(self):
        for tree in (dict(splits=[(1, 0)], leaves=[0., 1.]),
                     dict(splits=[(0, 0)], leaves=[0.]),
                     dict(splits=[(0, math.nan)], leaves=[0., 1.])):
            with self.assertRaises(ValueError):
                expand(dict(schema=["x"], bias=0, scale=1., trees=[tree]))
        with self.assertRaises(ValueError):
            compare_coefficients({(): 1.}, {(): 1., ((0, 0),): .5})


if __name__ == "__main__":
    unittest.main()
