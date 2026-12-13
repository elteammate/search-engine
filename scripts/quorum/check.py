"""Small numerical checks for the offline minimum-match experiment."""
import itertools
import unittest

import numpy as np

from gate import minimum
from prune import match_work
from cost import paired


class Numeric(unittest.TestCase):
    def test_clips_and_internal_half_tie(self):
        x = np.array([-2., np.nextafter(.625, 0.), .625, np.nextafter(.625, 1.), 8.])
        np.testing.assert_array_equal(minimum(x, 4, 0.), [1, 2, 3, 3, 4])

    def test_match_all_ties_and_gaps(self):
        # Two of the queries must change in lockstep. Match all integer
        # targets to the independently enumerated staircase.
        raw = np.array([.25, .5, .5, 1.])
        n = np.array([1, 2, 2, 4])
        counts = np.array([[9, 9, 0, 0, 0], [5, 5, 0, 0, 0],
                           [6, 6, 3, 0, 0], [16, 16, 10, 3, 2]])
        def work(d):
            return int(counts[np.arange(4), minimum(raw, n, d)].sum())

        attainable = {work(d) for d in np.linspace(-1., 1., 33)}
        for target, initial in itertools.product(range(work(1.), work(-1.)+1), (-.33, 0., .8)):
            d = match_work(raw, n, counts, target, initial)
            self.assertEqual(abs(work(d)-target), min(abs(x-target) for x in attainable))
            self.assertTrue(-1. <= d <= 1.)

    def test_grouped_percentiles(self):
        times = np.array([[1., 3.], [9., 11.], [1., 3.], [4., 6.]])
        data = paired(times, [1, 2, 1, 3], reps=200)
        self.assertEqual(data["p50_ms"]["tree"], 1.)
        self.assertEqual(data["p95_ms"]["tree"], 9.)
        for d in data.values():
            self.assertEqual(d["paired_ci95"], [2., 2.])


if __name__ == "__main__":
    unittest.main()
