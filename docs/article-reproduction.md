# Run and reproduce shared article search

Use Bash at the workspace root on Linux. The [snapshot instructions](article-snapshot.md)
cover the independent corpus, preflight, storage limits, construction,
resume and deep check. The [methods](article-methods.md) describe scoring,
date semantics, label provenance, leakage safeguards and measurement.

For interactive use, start with the [local demo](#local-demo). For an
offline replay, follow the [environment setup](#preparing-a-fresh-replay),
[inputs](#evidence-and-group-assignment), [training and scoring](#retrieval-fitting-and-freeze)
and [timing](#latency-and-parity) sections. The [regression checks](#regression-checks)
and [packaging steps](#package-a-new-local-demo) also work with an existing snapshot.

## Local demo

The ignored `data/article-graded-v1` directory contains two release binaries,
the three exported model files, a pointer to the immutable snapshot and
checksums. The [launcher](../scripts/article/package.sh) verifies its own
files and the snapshot manifest. It prints a loopback URL after loading the
combined index. Use Ctrl+C to stop this foreground process.

```sh
./data/article-graded-v1/run
```

Open the URL and try **Marie Curie**. Check the EN and FR markers, then use
the language, last-edit range and exact phrase controls. Edits to the form
take effect on submission. Ten results are displayed per page from one
combined top 50. The detail panel shows the query phases. For API checks,
set `URL` to the URL the server printed and run in a second terminal.

```sh
curl --fail --silent "$URL/api/articles"
curl --fail --silent "$URL/api/articles" -H 'Content-Type: application/json' \
  --data '{"query":"Marie Curie","ranking":"learned","limit":5}'
curl --fail --silent "$URL/api/articles" -H 'Content-Type: application/json' \
  --data '{"query":"tour Eiffel","ranking":"learned","quorum":"adaptive","filters":{"wiki":"frwiki","edited_from":"2024-01-01","edited_to":"2026-10-01","field":"title","phrase":"tour Eiffel"}}'
```

To work offline without the HTTP server, use the JSONL CLI. A single process
can handle many lines. The article file carries only the first three positions
per field. Use `phrase` or `exclude_phrase` for exact token checks.

```bash
D=data/article-graded-v1
SNAP=$(cat "$D/snapshot.path")
A="$D/release/article"
"$A" check "$SNAP" --samples 16
"$A" search "$SNAP" --model "$D/model" <<'JSONL'
{"query":"Marie Curie","ranking":"learned","limit":5}
{"query":"histoire de France","limit":5,"quorum":"half","filters":{"wiki":"frwiki","field":"title","phrase":"histoire de France"}}
JSONL
# Two original document IDs for the English and French biographies.
"$A" coords "$SNAP" 9915 CURIE
"$A" coords "$SNAP" 8136469 CURIE
```

The earlier local `data/article-demo-v2` package stays unchanged as a rollback.
With the release binaries and snapshot available, build a fresh graded package:

```sh
bash scripts/article/package.sh "$WEB" "$A" "$SNAP" experiments/article-graded-v1/models data/article-graded-v1
```

For a local source checkout with the published snapshot available,
the [graded pairwise numeric model](../experiments/article-graded-v1/models) is in Git.
The previous proxy-trained model remains in [article-v2/models](../experiments/article-v2/models) for direct comparison and historical reproduction.
The server needs no Python runtime. After the disk preflight and
locked release build below, this command runs the same search without
assembling a package.

```sh
SEARCH_ADDR=127.0.0.1:0 TOKIO_WORKER_THREADS=2 "$WEB" \
  --articles "$SNAP" --model experiments/article-graded-v1/models
```

To restore the previous reranker, substitute `experiments/article-v2/models`
for the model directory. The adaptive quorum policy is unchanged.

If you need the exact binaries from the earlier proxy-trained run on the original machine,
the HDD archive also contains them. Its checksum list covers the
intermediate binaries used for profiling. The files named `article-v2`
and `web-ui-v2` there are earlier controls. Use the **final** pair
for retrieval, parity and demo reproduction. The command below creates
a new private copy and leaves the archive untouched.

```bash
H=/hdd/search-engine/ranking-scale-20261213
df -h /tmp "$H"
(
  cd "$H/bin" || exit 1
  echo "8110dcb2ce1489f720fc0e6bbe2fcf76e9b3e098f8db60c23952dd82be5c8a5c  SHA256SUMS" |
    sha256sum --quiet -c - && sha256sum --quiet -c SHA256SUMS
) || exit 1
BIN=$(mktemp -d)
install -m 700 "$H/bin/article-final" "$BIN/article"
install -m 700 "$H/bin/web-ui-final" "$BIN/web-ui"
install -m 700 "$H/bin/article_filter_audit" "$BIN/article_filter_audit"
```

## Preparing a fresh replay

The run used Rust/Cargo 1.100.1, Node 22.23.2, Python 3.12.3 for standard
library tools and CPython 3.14.6 with the [pinned packages](../scripts/ranking/requirements.txt)
for the fitting, numerical checks and paired bootstrap. Point `PY` at that
environment. The original run used locally cached numeric packages. No
additional pretrained model, dense index, GPU or annotation service is
required. Use a private target directory and pre-cached locked Cargo sources.
The archive directory on this machine is mounted noexec. Execute binaries
from the private target or demo directory.

On this machine the exact interpreter and cached packages were available
without installation. The optional block below sets variables for the
current shell only. If the cache is no longer available, point `PY` at
a private environment with the versions above and skip this block.

```bash
set -euo pipefail
H=/hdd/search-engine/ranking-scale-20261213
PY=/opt/uv-python/cpython-3.14.6-linux-x86_64-gnu/bin/python3
(cd "$H" && echo "c6c1031d767430cfc42b2af1de420e490decd13e600ba310b587ed835775237a  numeric-paths.tsv" |
  sha256sum --quiet -c -)
paths=()
while IFS=$'\t' read -r key name version; do
  path="$HOME/.cache/uv/archive-v0/$key"
  test -d "$path"
  paths+=("$path")
done < "$H/numeric-paths.tsv"
PYTHONPATH=$(IFS=:; echo "${paths[*]}")
export PYTHONPATH PYTHONDONTWRITEBYTECODE=1 OPENBLAS_NUM_THREADS=1 OMP_NUM_THREADS=1 MKL_NUM_THREADS=1
"$PY" - "$H/numeric-paths.tsv" <<'PY'
from importlib.metadata import version
import sys
with open(sys.argv[1]) as rows:
    for row in rows:
        key, name, v = row.split()
        assert version(name) == v, name
import catboost, numpy, scipy, pandas
print(sys.version.split()[0], catboost.__version__, numpy.__version__, scipy.__version__, pandas.__version__)
PY
```

The following block is common to both setups.

```bash
set -euo pipefail
: "${PY:?Set PY to the Python interpreter with the pinned numeric packages}"
export H=/hdd/search-engine/ranking-scale-20261213
export ORIG=/hdd/search-engine/wikipedia-en-fr-unicode-v1
export IDX="$ORIG/index" SNAP="$H/articles-v2" PILOT="$H/pilot-60k"
export V1=data/ranking-demo-v1
df -h . /tmp "$H"
export RUN=$(mktemp -d)
export CARGO_TARGET_DIR="$RUN/target" TMPDIR="$RUN"
export CARGO_BUILD_JOBS=3 CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
export PYTHONDONTWRITEBYTECODE=1 OPENBLAS_NUM_THREADS=1 OMP_NUM_THREADS=1 MKL_NUM_THREADS=1
export RAYON_NUM_THREADS=2
# On the reference machine the compact cache includes the Linux packages
# from Cargo.lock only. Elsewhere use a pre-populated local Cargo cache.
if test -f "$H/tooling/cargo-linux.tar"; then
  (cd "$H/tooling" && sha256sum --quiet -c SHA256SUMS)
  export CARGO_HOME="$RUN/cargo"
  mkdir "$CARGO_HOME"
  tar -C "$CARGO_HOME" -xf "$H/tooling/cargo-linux.tar" --no-same-owner
fi
cargo build --release -p engine --bin article --locked --offline
cargo build --release -p web-ui --bin web-ui --locked --offline
cargo build --release -p engine --example article_filter_audit --locked --offline
export A="$CARGO_TARGET_DIR/release/article" WEB="$CARGO_TARGET_DIR/release/web-ui"
(cd "$V1" && sha256sum --quiet -c SHA256SUMS)
python3 scripts/article/inventory.py "$ORIG" | cmp - "$H/source-before.json"
"$A" check "$SNAP" --samples 16
T=$(mktemp -d "${REPLAY_HOME:-/hdd/search-engine}/article-replay-XXXXXXXX")
PAN="$T/panels" RET="$T/retrieval" FIT="$T/fit" MODEL="$T/model" RES="$T/results"
mkdir -- "$PAN" "$RET" "$FIT" "$MODEL" "$RES"
DEV="$H/miracl-dev"
run_capped() {
  local mib=$1 seconds=$2
  shift 2
  python3 scripts/article/measure.py --memory-mib "$mib" --cpu-seconds "$seconds" "$@"
}
```

A fresh checkout also needs the v5 input, the 60k pilot and full snapshot
and the previously [verified v1 data tables](ranking-reproduction.md).
Use the existing local inputs where possible. Set `REPLAY_HOME` to the
absolute path of a writable HDD directory for new outputs. Preserve `T` to resume.
The reference run used `H` itself for the experiment outputs. It keeps
the first candidate replay under `$H/retrieval` and the final run under
`$H/final-retrieval`.

## Evidence and group assignment

On a machine without the small cached public inputs, first inspect disk
headroom, set `DEV="$T/miracl-dev"` and run
`python3 scripts/article/miracl.py "$DEV" --fetch`. The public response
budget is 24,000,000 bytes. The loader checks the repack revision, every
official question and every passage grade. A revision or checksum mismatch
requires an explicit audit. The remaining commands are offline.

```bash
python3 scripts/article/miracl.py "$DEV" | cmp - experiments/article-v2/dev-sha256.json
run_capped 1024 600 python3 scripts/article/links.py "$A" "$PILOT" "$PAN/links.jsonl" 2>&1 | tee "$T/links.log"
run_capped 4608 1800 python3 scripts/article/evidence.py "$A" "$SNAP" "$V1/data" "$DEV" "$PAN" 2>&1 | tee "$T/evidence.log"
run_capped 2048 900 python3 scripts/article/panel.py "$V1/data" "$PAN" "$A" 2>&1 | tee "$T/panel.log"
cmp "$PAN/alignment.json" experiments/article-v2/alignment.json
cmp "$PAN/splits.json" experiments/article-v2/splits.json
run_capped 4608 1200 python3 scripts/article/entities.py resolve "$A" "$SNAP" "$T/entities.json" > "$T/lead-check.log"
cmp "$T/entities.json" experiments/article-v2/entities.json
```

The independent split replay reused the four unranked input tables.
Setting Python's hash seed explicitly and using the final analyzer
binary yielded byte-identical assignments.

```bash
REPEAT=$(mktemp -d "$T/split-replay-XXXXXXXX")
for table in links titles passages topics; do
  ln -s "$PAN/$table.jsonl" "$REPEAT/$table.jsonl"
done
PYTHONHASHSEED=4123 run_capped 2048 900 python3 scripts/article/panel.py \
  "$V1/data" "$REPEAT" "$A"
for file in splits.json train.jsonl validation.jsonl test.jsonl; do
  cmp "$PAN/$file" "$REPEAT/$file"
done
```

## Retrieval, fitting and freeze

Keep the same CLI binary from pool creation through held-out evaluation.
Use one persistent Rust process per stream. The commands below use sequential
streams and a single CPU thread per fit. The limits are per process. They
include the virtual address space, so monitor actual memory and available
disk as well. Each retrieval run writes a plan with input hashes, the
schema and budget, then publishes batches of 100 via same-directory hard
links. Rerun the same command to resume with the same binaries and model.
It checks existing batch IDs and refuses a changed plan. Only complete
batches get final names. Old temporary files are ignored. Keep all outputs
outside snapshot directories and use fresh filenames for reports and timings.
The fit needs empty work and model directories. It writes `selection.json`
once all ablations finish. If interrupted during fitting, use the completed
retrieval pools with two new directories. For the optional second fit,
use the [reference comparison](#reference-comparison) in place of the
single parity command below.

```bash
FREEZE="$T/freeze.json"
retrieve_articles() {
  local split=$1 mode=$2 options=()
  case $mode in
    adaptive|learned) options+=(--model "$MODEL") ;;
  esac
  run_capped 4608 18000 python3 scripts/article/retrieve.py \
    "$A" "$SNAP" "$PAN" "$RET" "$split" "$mode" "${options[@]}" --freeze "$FREEZE" \
    2>&1 | tee -a "$T/$split-$mode.log"
}
retrieve_articles train pool
retrieve_articles validation pool
run_capped 4096 10800 "$PY" scripts/article/fit.py "$PAN" "$RET" "$FIT" "$MODEL" 2>&1 | tee "$T/fit.log"
diff -qr "$MODEL" experiments/article-v2/models
run_capped 4608 1800 "$PY" scripts/article/parity.py "$A" "$PAN" "$RET" "$FIT" "$MODEL" --snapshot "$SNAP" 2>&1 | tee "$T/parity.log"
for mode in bm25 fields half adaptive learned; do retrieve_articles validation "$mode"; done
run_capped 4096 1800 "$PY" scripts/article/evaluate.py "$PAN" "$RET" "$FIT" validation "$RES/validation.json"
"$PY" scripts/article/freeze.py "$A" "$SNAP" "$PAN" "$FIT" "$MODEL" "$FREEZE"
```

`pool` is the OR lexical control, with audit counters, features and the
same 50 hits used by L2. Diagnostics probe target match counts after pool
construction. Neither the CLI score function nor model sees the target IDs.
Check the selected configuration, grid and validation results before freezing.
After this point make no further model choices on the run. A new build,
timestamp or native model metadata can give different file hashes. A
fresh replay must write its own freeze and compare stable input, pool,
export, order and metric values with the checked-in experiment.

```bash
for mode in pool bm25 fields half adaptive learned; do retrieve_articles test "$mode"; done
run_capped 4096 1800 "$PY" scripts/article/evaluate.py "$PAN" "$RET" "$FIT" test \
  "$RES/test.json" --freeze "$FREEZE"
for split in validation test; do
  run_capped 1024 600 python3 scripts/article/check_scores.py "$SNAP" "$PAN" "$RET" \
    "$RES/$split.json" --freeze "$FREEZE" | tee "$RES/recount-$split.json"
done
run_capped 4608 900 python3 scripts/article/entities.py probe "$A" "$SNAP" "$RES/entity-results.json" \
  --model "$MODEL" --freeze "$FREEZE"
for split in validation test; do
  python3 scripts/article/report.py "$RES/$split.json" > "$T/$split.md"
  cmp "$T/$split.md" "experiments/article-v2/$split.md"
done
```

The panel digest covers exact UTF-8 JSONL bytes. The order digest covers
row-major little-endian u32 document IDs in panel order with zero padding
to 50. The feature digest covers row-major little-endian float32 candidate
vectors, including zeros for padding, followed by the float32 query vectors.
Only the unpadded rows are used for fitting and scoring.

To replay the recorded aggregate evaluation without refitting or issuing
new searches, set `H` and `PY` as above. The original freeze checks source
hashes relative to the working directory. Run that audit in a private export
of the matching revision. Use absolute paths for the interpreter and data.

```bash
audit=$(mktemp -d)
git archive f5d8f2d | tar -x -C "$audit"
(
  cd "$audit"
  run_capped 4096 1800 "$PY" scripts/article/evaluate.py "$H/panels" "$H/final-retrieval" "$H/fit" \
    test "$T/verified-test.json" --freeze experiments/article-v2/freeze.json
)
cmp "$T/verified-test.json" "$H/results/test.json"
```

For a lighter check on this machine, the [independent scorer](../scripts/article/check_scores.py)
needs only standard Python and the saved artifacts. It reads the six
Rust orders directly. It checks every list length against the match
histogram, confirms identical candidate membership for L1 and L2, looks
up the wiki and page ID of every result in the snapshot directory and
recounts five metrics per cell and primary mean. This verifies the
point estimates without refitting or loading the ML runtime. It does
not recompute bootstrap intervals or offline ablations.

```bash
H=/hdd/search-engine/ranking-scale-20261213
audit=$(mktemp -d)
git archive f5d8f2d | tar -x -C "$audit"
(
  cd "$audit"
  for split in validation test; do
    python3 scripts/article/measure.py --memory-mib 1024 --cpu-seconds 600 \
      python3 scripts/article/check_scores.py "$H/articles-v2" "$H/panels" \
      "$H/final-retrieval" "$H/results/$split.json"
  done
)
```

To compare the first and final engines on the reference machine, run
the check below. For a fresh comparison, build commit `b5e3941` and
use that binary in the same retrieval function with an empty separate
destination. Request `train pool` and `validation` modes `pool`, `bm25`,
`fields` and `half`. The comparison checks the ordered IDs, scores,
counts, probe histograms and feature vectors in every row, ignoring only
timers and allowing the binary hash to differ.

```bash
run_capped 1024 600 python3 scripts/article/equivalence.py "$H/panels" \
  "$H/retrieval" "$H/final-retrieval" > "$T/equivalence.json"
cmp "$T/equivalence.json" experiments/article-v2/equivalence.json
```

### Reference comparison

I trained all 15 predictors twice, first on the original pools and then
on the final engine's pools. The first fit completed in 689.32 seconds
and peaked at 909,036 KiB RSS. The second process stopped with SIGTERM
after completing the first three ablations. I checked both saved pool
fingerprints and resumed the remaining four with the same `training_pairs`
and `fit_one` calls from `fit.py`. The original recovery input is archived as
`$H/fit-resume.py`, SHA-256
`84c57991076ae329f08741ac38551980fee0aa99896a11008d4b2bab10900c0f`.
It was passed on stdin to `run_capped 4096 3600 "$PY" - "$PAN" "$RET" "$FIT"`
before freezing. Use the uninterrupted fit command above in a new replay.
Leave the completed model directories intact.

The second parity run used the additional option
`--reference "$H/reference-fit"`. To repeat this optional check
in a new directory on the reference host, run the following commands
after the main fit, before writing `parity.json` or the freeze.

```bash
run_capped 4096 10800 "$PY" scripts/article/fit.py "$PAN" "$H/retrieval" \
  "$T/reference-fit" "$T/reference-model"
run_capped 4608 1800 "$PY" scripts/article/parity.py "$A" "$PAN" "$RET" "$FIT" "$MODEL" \
  --snapshot "$SNAP" --reference "$T/reference-fit"
```

The comparison includes all gate and rank selection trials, training
pair counts and weights, pool digests apart from the binary identity,
and numeric splits, scales, biases and leaves of all 15 predictors. It
excludes native timestamps and random model identifiers. For this check
the numeric export uses CatBoost's own column names. Quorum exports for
serving use the descriptive Rust column names.

## Latency and parity

Measure a deterministic 96-question panel drawn from v1 **train** only.
Keep other experiment jobs out of the timed run. Start a fresh process for
each command. Repeat the same panel in the same order. The first pass is
for warm-up. Nothing flushes the host page cache. The first-stage reference
is commit `68d3d84`, which exhaustively ranks this same whole-article index.
There was no ranked whole-article endpoint at `b7da20a`.

```bash
mkdir "$RUN/exhaustive"
git archive 68d3d84 | tar -x -C "$RUN/exhaustive"
(cd "$RUN/exhaustive" && CARGO_TARGET_DIR="$RUN/before" \
  cargo build -p engine --bin article --locked --offline --release)
BEFORE="$RUN/before/release/article"
replay_articles() {
  local cli=$1 name=$2 rounds=$3
  shift 3
  run_capped 4608 1800 python3 scripts/article/replay.py "$cli" "$SNAP" "$V1/data" "$RES/$name.jsonl" \
    --rounds "$rounds" "$@" > "$RES/$name.json" 2> "$T/$name.log"
}
replay_articles "$BEFORE" reference-a 2
replay_articles "$A" early-a 2
replay_articles "$A" early-b 2
replay_articles "$BEFORE" reference-b 2
python3 scripts/article/timing.py --before "$RES"/reference-*.jsonl \
  --after "$RES"/early-*.jsonl | tee "$RES/reference-vs-early.json"
replay_articles "$A" learned 3 --ranking learned --extra --model "$MODEL"
python3 scripts/article/timing.py --before "$RES"/early-*.jsonl --after "$RES/learned.jsonl" \
  --allow-ranking-change | tee "$RES/early-vs-learned.json"
run_capped 4608 1800 python3 scripts/article/http_replay.py "$WEB" "$SNAP" "$V1/data" "$RES/learned.jsonl" \
  "$RES/http.jsonl" --model "$MODEL" | tee "$RES/http.json"
replay_aliases() {
  local cli=$1 name=$2
  shift 2
  run_capped 4608 1800 python3 scripts/article/replay.py "$cli" "$SNAP" "$PAN" \
    "$RES/$name.jsonl" --rounds 3 --aliases "$@" > "$RES/$name.json" 2> "$T/$name.log"
}
replay_aliases "$BEFORE" alias-reference
replay_aliases "$A" alias-early
replay_aliases "$A" alias-learned --ranking learned --extra --model "$MODEL"
python3 scripts/article/timing.py --before "$RES/alias-reference.jsonl" --after "$RES/alias-early.jsonl" \
  | tee "$RES/alias-reference-vs-early.json"
python3 scripts/article/timing.py --before "$RES/alias-early.jsonl" --after "$RES/alias-learned.jsonl" \
  --allow-ranking-change | tee "$RES/alias-early-vs-learned.json"
replay_articles "$A" bm25 3 --ranking bm25
replay_articles "$A" half-a 2 --quorum half
replay_articles "$A" adaptive-a 2 --quorum adaptive --extra --model "$MODEL"
replay_articles "$A" adaptive-b 2 --quorum adaptive --extra --model "$MODEL"
replay_articles "$A" half-b 2 --quorum half
python3 scripts/article/timing.py --before "$RES/bm25.jsonl" --after "$RES"/early-*.jsonl \
  --allow-ranking-change | tee "$RES/bm25-vs-early.json"
python3 scripts/article/timing.py --before "$RES"/half-*.jsonl --after "$RES"/adaptive-*.jsonl \
  --allow-ranking-change | tee "$RES/half-vs-adaptive.json"
for kind in title body date; do
  run_capped 4608 900 python3 scripts/article/filter_replay.py "$A" "$SNAP" "$kind" \
    "$RES/filter-$kind.jsonl" --model "$MODEL" > "$RES/filter-$kind.json"
done
python3 scripts/article/performance.py "$RES" > "$T/latency.json"
(
python3 - "$RES" <<'PY'
import json, pathlib, sys
p = pathlib.Path(sys.argv[1])
print(json.dumps({k: json.loads((p/("filter-"+k+".json")).read_text())
                  for k in ("title","body","date")}, indent=2, sort_keys=True))
PY
) > "$T/filter-rounds.json"
```

`timing.py` requires equality of every ordered ID and score digest unless
the intentional change of ranking is explicit. It takes a median across
warm repetitions per question, then nearest-rank p50/p95 across questions.
The paired intervals use 10,000 resamples of the same questions, seed 4123.
These estimates include query analysis, list I/O, filtering, feature work,
ranking and hit construction where applicable. The HTTP replay checks the
same results and measures a fresh HTTP connection, request, response and
JSON parse against each engine timer. Browser rendering and initial index
open are excluded. It owns and stops its own loopback service.
The supplementary navigation panel contains 48 English and 48 French
training aliases. Selection uses the same hash order, with at most one
alias per group. Both panels have 96 distinct groups. These timings
describe single-client traffic on the shared machine.

The intermediate experiments use the same comparison procedure. The
[decoder measurement](../experiments/article-v2/decoder.json) compares
`ab5e59e`, that revision with only the three decoding inlining hints from
`68df950`, and `68df950`, then repeats in reverse order with two rounds
per process. [Score bounds](../experiments/article-v2/bounds.json) compare
`68df950` and `0775c40` in ABBA order, two rounds.
The [gap decoder and metadata measurements](../experiments/article-v2/gaps.json)
use commits `9b5eed7`, `55633ce` and `ebeb4a7`, then the reverse, two
rounds each. For each question take the median of both warm times per
binary, divide the new by the old time and report the median of those
ratios. The pilot comparisons use ABBA for each step. The row-window
comparison (`68d3d84` to `5d45732`, ranking `early`) used four passes
per process. The coordinate reuse comparison (`63c9da3` to `243e4aa`,
ranking `pool`) used three. The short-gap decoder and metadata checks
on the pilot used six. The first pass of every process is excluded.
To verify the first two comparisons on the original machine, use
the retained logs.

```bash
python3 scripts/article/timing.py --before "$H"/pilot-base-*.jsonl \
  --after "$H"/pilot-fast-*.jsonl | cmp - experiments/article-v2/pilot-blocks.json
python3 scripts/article/timing.py --before "$H"/pilot-f-reseek-*.jsonl \
  --after "$H"/pilot-f-held-*.jsonl | cmp - experiments/article-v2/pilot-features.json
```

The [title check](../experiments/article-v2/forward.json) uses
`filter_replay.py`, kind `title`, without a model on `0775c40` and
`b5e3941` in ABBA order, three rounds. Use `--metric lookup_ms` or
`--metric forward_ms` with `timing.py` to isolate the respective phases.
With a model the filter replay requests the entire 50-candidate pool.
A backfilled list is a full pool that needed more than 50 forward checks.
A short result list cannot count as a backfilled pool.

The [exclusion probes](../experiments/article-v2/veto.json) compare
`b5e3941` and `9b5eed7` on the 60,000-page pilot. Replay the four
fixed requests in one process per trial. After warming the panel use
ABBA order as above. Compare all ordered hit objects, then sum the body
read counts and engine times across all four questions in each trial.

```bash
python3 -c 'import json,sys
for row in json.load(open(sys.argv[1]))["queries"]:
    print(json.dumps(row))' experiments/article-v2/veto.json |
  run_capped 2048 90 "$A" search "$PILOT"
```

## Regression checks

```bash
cargo fmt --all --check
RUST_TEST_THREADS=1 cargo test --workspace --locked --offline
python3 -m unittest discover -s scripts -p 'test_*.py'
node --test crates/web-ui/static/navigation.test.cjs
node --check crates/web-ui/static/articles.js
shellcheck scripts/article/package.sh
run_capped 4096 300 "$PY" scripts/article/smoke_fit.py "$WEB" "$A"
python3 scripts/smoke_articles.py "$WEB" "$A"
python3 scripts/smoke_articles.py "$WEB" "$A" --snapshot "$SNAP" --model "$MODEL"
run_capped 4608 900 "$CARGO_TARGET_DIR/release/examples/article_filter_audit" "$SNAP" "$MODEL" \
  > "$T/filter-audit.json"
cmp "$T/filter-audit.json" experiments/article-v2/filter-audit.json
mkdir "$RUN/original"
git archive b7da20a | tar -x -C "$RUN/original"
(cd "$RUN/original" && CARGO_TARGET_DIR="$RUN/base" \
  cargo build --release --locked --offline -p web-ui --bin web-ui)
python3 scripts/smoke_web_ui.py "$WEB" --baseline "$RUN/base/release/web-ui"
CARGO_TARGET_DIR="$V1" python3 scripts/smoke_rank_ui.py "$V1" --binary "$WEB"
run_capped 8192 600 python3 scripts/smoke_web_ui.py "$WEB" --read-only-index "$IDX"
python3 scripts/article/inventory.py "$ORIG" | cmp - "$H/source-before.json"
(cd "$V1" && sha256sum --quiet -c SHA256SUMS)
git diff --check
```

The existing-index smoke sends just two title requests capped at three hits
each. The other HTTP tests use private loopback ports and shut down their
own children. The toy fit tests the metric denominator, paired bootstrap,
resumption, test guard, tree parity and end-to-end plumbing. Its artificial
labels are deliberately trivial and supply no quality evidence.

On the reference host, I separately tested the HTTP size limits and
overlapping requests with an intentionally broad 24-word query. Here is
the exact local check. It expects one 429 while another request is still
running. Thread scheduling can affect whether those requests overlap.

```bash
(cd "$H" && echo "0b8a19d33fdd904456bd56a89fad34525328def6d09778b2a10216cb3de4709b  overlap-check.py" |
  sha256sum --quiet -c -)
run_capped 4608 240 python3 "$H/overlap-check.py" "$WEB" "$SNAP" "$MODEL"
```

The [filter audit](../crates/engine/examples/article_filter_audit.rs)
independently checks five filtered queries against the original forward
records of the unfiltered top 100 for each. It checks the exact ordering
and scores of qualifying results within that prefix. For any deeper hits,
it checks eligibility and their position below the unfiltered score cutoff.
It then compares the entire eligible pool with the reranked article set.
The sparse fixture also tests exhaustive order on known input tokens.

The [supplemental source audit](../scripts/audit_article_sources.py) reads
at most 322 original records from the full store. It uses a hash-selected
validation sample and a pair of known biographies. It does not load a
ranking or a test question. I added this check after the freeze. It cannot
affect corpus membership, query inclusion, relevance credit or selection.

```bash
run_capped 4608 600 python3 scripts/audit_article_sources.py "$A" "$SNAP" "$V1/data" "$PAN" \
  > "$T/source-audit.json"
cmp "$T/source-audit.json" experiments/article-v2/source-audit.json
```

The [private Clippy instructions](engine-foundation.md) apply here as well.
The reference machine has the checked archive under `$H/tooling`.

```bash
tar -C "$RUN" -xf "$H/tooling/clippy.tar.xz" --no-same-owner
export PATH="$RUN/clippy-1.100.1-x86_64-unknown-linux-gnu/clippy-preview/bin:$PATH"
export LD_LIBRARY_PATH="$(rustc --print sysroot)/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
cargo clippy --workspace --all-targets --locked --offline --message-format=short
cargo clippy -p web-ui --all-targets --no-deps --locked --offline -- -D warnings
```

## Package a new local demo

The destination must be new. The package needs the original bound forward
store and the serving files on the HDD. It includes no document copies or
training data. The numeric model is language-shared.

```bash
bash scripts/article/package.sh "$WEB" "$A" "$SNAP" "$MODEL" data/article-demo-v2
(cd data/article-demo-v2 && sha256sum --quiet -c SHA256SUMS)
./data/article-demo-v2/run
```
