"""Offline, numeric-only MonoForest for a scalar symmetric tree export.

A key is a sorted tuple of (feature, strict lower bound). The empty key
is the intercept. Trees index leaves least significant split first.
"""
from collections import defaultdict
from fractions import Fraction
from math import fsum, isfinite
from struct import pack, unpack


def require(ok, message):
    if not ok:
        raise ValueError(message)


def float32(x):
    x = unpack("f", pack("f", x))[0]
    require(isfinite(x), "expected a finite numeric split")
    return x


def conjunction(conditions):
    strongest = {}
    for i, threshold in conditions:
        threshold = float32(threshold)
        strongest[i] = max(strongest.get(i, threshold), threshold)
    return tuple(sorted(strongest.items()))


def expand(export):
    """Subset Möbius inversion over exact dyadic rationals, rounded once at output."""
    weights = defaultdict(Fraction)
    weights[()] = Fraction(export["bias"])
    scale = Fraction(export["scale"])
    for tree in export["trees"]:
        splits = tree["splits"]
        values = [Fraction(x) for x in tree["leaves"]]
        require(len(splits) <= 10 and len(values) == 1 << len(splits), "bad symmetric tree")
        for bit, (col, _) in enumerate(splits):
            require(0 <= col < len(export["schema"]), "invalid split column")
            for mask in range(len(values)):
                if mask & (1 << bit):
                    values[mask] -= values[mask ^ (1 << bit)]
        for mask, value in enumerate(values):
            key = conjunction(s for i, s in enumerate(splits) if (mask >> i) & 1)
            weights[key] += scale * value
    return {key: float(v) for key, v in weights.items() if v or not key}


def native_terms(model):
    from catboost.monoforest import to_polynom

    coeffs = defaultdict(list)
    for term in to_polynom(model):
        require(len(term.value) == 1, "expected a scalar output")
        require(all(s.split_type == "TakeGreater" for s in term.splits), "non-numeric split")
        key = conjunction((s.feature_idx, s.border) for s in term.splits)
        coeffs[key].append(float(term.value[0]))
    return {key: fsum(vs) for key, vs in coeffs.items()}


def compare_coefficients(native, other):
    keys = native.keys() | other.keys()
    error = max(abs(native.get(k, 0.) - other.get(k, 0.)) for k in keys)
    require(error < 1e-12, f"polynomial coefficient mismatch: {error}")
    return dict(native_terms=len(native), dyadic_terms=len(other), max_coefficient_delta=error,
                native_zero_terms=sum(x == 0 for x in native.values()))


def ordered(coeffs):
    return sorted(coeffs, key=lambda k: (len(k), k))


def value(coeffs, features):
    x = list(map(float32, features))
    return fsum(c for key, c in coeffs.items() if all(x[i] > b for i, b in key))


def condition(key, schema):
    if not key:
        return "intercept"
    return " AND ".join(f"{schema[j]} > {b:.9g}" for j, b in key)


def serialize(coeffs, schema):
    return dict(schema=schema, intercept=coeffs[()], terms=[
        dict(tests=key, coefficient=coeffs[key]) for key in ordered(coeffs) if key
    ])
