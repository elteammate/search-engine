# Query-level quorum diagnostics

Use the `f5d8f2d` article bundle and the matching native regression
model, full article manifest, train and validation files bound by the
[existing freeze](../article-v2/freeze.json). Do not use the frozen test
split. Validation groups were held out of fitting but the existing
calibration was selected on validation. This is a descriptive audit.

1. Verify every native MonoForest coefficient by subset differences on
   the numeric tree export, combining repeated conditions. Include the
   intercept and honor the full double-precision calibration. Compare
   raw outputs with CatBoost and the packaged Rust predictor, as well as
   the minimum, work and known target decisions with the saved adaptive
   validation run. Probe split equality and adjacent float32 values.
   Check half-integer rounding and both clamps through the stock Rust
   search command using temporary constant-output fixtures.
2. Describe support, signed terms, sensitivity of the integer minimum,
   and separately the empirical feature-level sum from equation 8 of
   [Kuralenok, Ershov and Labutin](https://proceedings.neurips.cc/paper_files/paper/2019/file/1b9a80606d74d3da6db2f1274557e644-Paper.pdf).
   Count queries and independent connected groups. Break down known
   targets by language, length and task. Detect no lexical overlap,
   misses caused by the minimum and later losses at the 50-page cap.
   Include representative verification against the published index.
3. In a separate pruning comparison keep the intercept. Order nonzero
   terms by squared coefficient times empirical **training** support,
   with deterministic condition ties. Compare the original with the
   full polynomial and prefixes of 75%, 50% and 25% by term count.
   Use 50% for the main timed comparison regardless of results.
   Show each prefix at the original offset and at the closest attainable
   query-mean admission count using a scalar offset and the *unlabeled*
   validation histograms. Report actual residual mismatch. Do not use
   validation relevance to select a threshold or a model.
4. Compare the complete-union work and observed admission recall with
   the original on the same queries. Use paired resampling of whole
   connected groups, seed 4123 and 10,000 draws, conditional on the
   fitted models and offsets. Compare actual execution time on equal
   traffic. No serving changes follow from this analysis.

The calibration target for the additional pruning exercise is unweighted
mean admitted pages across **all** validation requests. This measures
the work for this workload. Report the original four-cell statistic
separately. A change in the number of admitted pages need not reduce
the number of postings traversed.
