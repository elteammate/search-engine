"""Paired latency contrasts for grouped query replays."""
import numpy as np


def paired(times, groups, reps=10_000, labels=("before", "after")):
    """Nearest-rank percentiles of per-query medians. Resample entire groups together."""
    _, inv = np.unique(groups, return_inverse=True)
    n = int(inv.max()) + 1
    rng = np.random.default_rng(4123)
    order = np.argsort(times, axis=0)
    ps = np.array([50, 95])
    observed = np.percentile(times, ps, axis=0, method="inverted_cdf")
    draws = np.zeros((reps, len(ps)))
    for first in range(0, reps, 64):
        size = min(64, reps-first)
        indexes = rng.integers(n, size=(size, n)) + (np.arange(size)*n)[:, None]
        weights = np.bincount(indexes.ravel(), minlength=size*n).reshape(size, n)
        for system in range(2):
            idx = order[:, system]
            counts = weights[:, inv[idx]].cumsum(axis=1)
            for i, p in enumerate(ps):
                ranks = (counts*100 < p*counts[:, -1:]).sum(axis=1)
                draws[first:first+size, i] += (2*system-1)*times[idx[ranks], system]
    bounds = np.quantile(draws, [.025, .975], axis=0)
    return {f"p{p}_ms": dict(zip(labels, (float(a), float(b)), strict=True), delta=float(b-a),
                             paired_ci95=bounds[:, i].tolist())
            for i, (p, (a, b)) in enumerate(zip(ps, observed, strict=True))}
