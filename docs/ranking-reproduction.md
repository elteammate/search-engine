# Run and verify the passage experiment

[Main results](ranking.md) · [Methods](ranking-methods.md) ·
[Experiment files](../experiments/ranking-v1/README.md)

Commands use Bash at the repository root on Linux. The run used x86-64,
Rust/Cargo 1.100.1, Node 22.23.2, Python 3.12.3 for standard-library tools,
and CPython 3.14.6 with the [pinned numeric packages](../scripts/ranking/requirements.txt)
for training and estimates. No GPU, external inference service or global
configuration is required.

## Existing local package

The workspace contains an ignored `data/ranking-demo-v1` directory.
The server needs only the `release/web-ui` executable and the two `.rank`
files, two `.dense` files, `quorum.json`, `l2-full.json` and `config.json`
under `bundle/`. The other files support the audit and reproduction.

```sh
DEMO=data/ranking-demo-v1
(cd "$DEMO" && sha256sum --quiet -c SHA256SUMS)
./data/ranking-demo-v1/run
# Equivalent direct launch
SEARCH_ADDR=127.0.0.1:0 TOKIO_WORKER_THREADS=2 \
  "$DEMO/release/web-ui" --rank-demo "$DEMO/bundle"
```

Use either launch command. The server prints its URL and accepts literal
loopback addresses only. Stop the foreground process using Ctrl+C. In
another terminal set `URL` to the printed URL while it is running.

```sh
curl --fail --silent "$URL/api/rank"
curl --fail --silent "$URL/api/rank" -H 'Content-Type: application/json' \
  --data '{"query":"Trou noir","page":1,"plan":{"lang":"fr","source":"hybrid","admission":"recall","rescore":"blend"}}'
```

`GET /api/rank` describes the two collections and settings.
`POST /api/rank` accepts a query, a page from 1 to 10 and a plan.

| Field | Values |
| --- | --- |
| `lang` | `en`, `fr` |
| `source` | `body`, `lexical`, `dense`, `hybrid` |
| `admission` | `or`, `half`, `boosted` (mean-count threshold), `recall`, `equal_count` |
| `rescore` | `none`, `l2`, `blend` |

`body` is the untuned control and requires `or` and `none`. The dense
source requires `or` because no lexical admission runs. A request returns
up to ten passages, stage timings in ns, lexical counts where applicable,
the two consumed prefix lengths and each result's ranks and scores.
Pagination reruns a deterministic search. Invalid combinations return 400.
Two blocking workers can run at once. Excess requests get 429. This mode
has no trace session. The normal web executable retains its existing routes.

The following checks use the packaged binaries. The first command launches
and stops its own server on a new loopback port. The next two rebuild all
nine review tables from saved evidence, with no fitting or test retrieval.

```sh
DEMO=data/ranking-demo-v1
CARGO_TARGET_DIR="$DEMO" python3 scripts/smoke_rank_ui.py "$DEMO"
REPORT_CHECK="$(mktemp -d /tmp/rank-report.XXXXXXXX)"
python3 scripts/rank_report.py "$DEMO" "$DEMO/timing" "$REPORT_CHECK/results"
diff -qr experiments/ranking-v1/results "$REPORT_CHECK/results"
```

To inspect just the Rust scores offline, the batch command accepts one
JSON request per line and returns one response per line. The example
uses the frozen lexical settings. Without `runs` it uses `Config::default()`.

```sh
DEMO=data/ranking-demo-v1
printf '%s\n' '{"query":"quantum field theory","runs":[{"limit":3,"title_weight":0.5,"phrase_weight":4,"window_weight":4}],"details":true,"hybrid":true,"blend":0.2,"rerank":true}' |
  "$DEMO/release/rank" batch "$DEMO/bundle/en.rank" \
    --gate "$DEMO/bundle/quorum.json" --l2 "$DEMO/bundle/l2-full.json" \
    --dense "$DEMO/bundle/en.dense"
```

## Isolated build and tests

The initial headroom was about 22 GiB on the workspace and 17 GiB on
`/tmp`. The private build and experiment allowance was 3 GiB, peaking
at approximately 2.2 GiB including comparison builds, scratch evidence and
a private Cargo cache. The retained local package is about 209 MiB.
A new Python environment may require extra space. Check both filesystems
first. All input and output paths below are independent of the article index.

```sh
git status --short --branch
git rev-parse master
df -h . /tmp
free -h
export LAB="$(mktemp -d /tmp/search-ranking.XXXXXXXX)"
export TMPDIR="$LAB" CARGO_TARGET_DIR="$LAB/target"
export CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=3
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
export OPENBLAS_NUM_THREADS=1 OMP_NUM_THREADS=1 MKL_NUM_THREADS=1
export RAYON_NUM_THREADS=2 PYTHONDONTWRITEBYTECODE=1

# Only when the locked dependencies are missing
export CARGO_HOME="$LAB/cargo"
cargo fetch --locked --target x86_64-unknown-linux-gnu

cargo fmt --all -- --check
cargo build --release --locked --offline -p web-ui -p engine --bin web-ui --bin rank
cargo test --locked --offline -p engine --test ranking
cargo test --offline --locked --workspace --no-fail-fast
cargo test --release --offline --locked --workspace --no-fail-fast
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --offline --locked -p engine
node --check crates/web-ui/static/ranked.js
node --test crates/web-ui/static/navigation.test.cjs
python3 -m unittest discover -s scripts -p 'test_*.py'
```

The Rust integration suite includes a two-language, eleven-document-per-language
fixture that exercises the complete engine path without Python. The first
manual CLI smoke also used a four-document corpus. To make a minimal
separate snapshot, use a new path in the scratch directory.

```sh
cat > "$LAB/tiny.jsonl" <<'JSONL'
{"id":99,"title":"Café","text":"Red red blue","url":"https://fr.wikipedia.org/wiki/Caf%C3%A9"}
{"id":5,"title":"Red","text":"blue","url":"https://en.wikipedia.org/wiki/Red"}
{"id":4294967295,"title":"Blue red","text":"Red blue","url":""}
{"id":17,"title":"Café","text":"blue green red","url":""}
JSONL
"$CARGO_TARGET_DIR/release/rank" build "$LAB/tiny.jsonl" "$LAB/tiny.rank"
printf '%s\n' '{"query":"CAFÉ green","runs":[{"limit":2}],"details":true}' |
  "$CARGO_TARGET_DIR/release/rank" batch "$LAB/tiny.rank"
```

The ordered IDs are 17 and 99. Compare the real Boolean entry points
with the original executable without changing branches.

```sh
mkdir "$LAB/base"
git archive 768d2e0 Cargo.toml Cargo.lock crates | tar -x -C "$LAB/base"
cargo build --manifest-path "$LAB/base/Cargo.toml" --target-dir "$LAB/base-target" \
  -p web-ui --offline --locked
cargo build -p web-ui --offline --locked
for profile in debug release; do
  python3 scripts/smoke_web_ui.py "$CARGO_TARGET_DIR/$profile/web-ui" \
    --baseline "$LAB/base-target/debug/web-ui"
done
git diff --check 768d2e0
```

Both profiles passed **165 Rust tests** each, including doctests. Both
executables passed the fixture HTTP checks, RAM and disk ordering, exact
caps and lookahead, errors, session/trace pages, index bytes, cross-opening
and recovery. Node navigation and all five standard-library Python tests
passed. The only checks on the large article index remain the bounded
[foundation probes](miracl-audit.md#bounded-identity-check). This later
work did not open that index.

With matching Clippy installed, use the following checks. This host
used the [private tool setup](engine-foundation.md) for Clippy 1.100.1.

```sh
cargo clippy --workspace --all-targets --offline --locked --message-format=short
cargo clippy --locked --offline --all-targets -p web-ui --no-deps -- -D warnings
# Known failure on pre-existing engine diagnostics
cargo clippy --workspace --all-targets --offline --locked -- -D warnings
```

The first two passed. Strict workspace Clippy failed with 18 engine
library diagnostics, 20 including the library tests. An isolated copy
of `60cbd76` had the same 23 source warnings across all targets plus
the same unused `bytemuck` manifest warning. The comparison ignored
line/column numbers.

```sh
mkdir "$LAB/foundation"
git archive 60cbd76 Cargo.toml Cargo.lock crates | tar -x -C "$LAB/foundation"
cargo clippy --manifest-path "$LAB/foundation/Cargo.toml" \
  --target-dir "$LAB/base-target" --workspace --locked --offline \
  --all-targets --message-format=short
```

## Train and replay

Use the environment from the build section. Set `PY` to a Python 3.14.6
interpreter with the pinned dependencies. The measured run reused cached
wheels through a process-local `PYTHONPATH`, without installing packages.
For an existing environment or a fresh, isolated one, choose the corresponding
setup below. The optional install may need a separate dependency download
budget. Serving and inspecting the demo do not require it.

```sh
PY=python3.14
# Optional fresh environment if those packages are missing
# python3.14 -m venv "$LAB/venv"
# PY="$LAB/venv/bin/python"
# "$PY" -m pip install -r scripts/ranking/requirements.txt
"$PY" -B scripts/ranking/test_protocol.py
```

All five protocol tests passed. To audit the **existing** package,
use the source revision covered by its freeze. The following reads the
selected models, evidence and original public qrels without retrieval
or training. Point `DEMO` at the existing package and set `PY` to an
absolute interpreter path if using a local environment.

```bash
set -eo pipefail
DEMO=$(realpath "${DEMO:-data/ranking-demo-v1}")
audit=$(mktemp -d)
git archive 4a3efa7 | tar -x -C "$audit"
(
  export CARGO_TARGET_DIR="$DEMO"
  "$PY" -B "$audit/scripts/ranking/evaluate.py" verify "$DEMO"
  "$PY" -B "$audit/scripts/ranking/audit.py" validation "$DEMO/source" "$DEMO"
  "$PY" -B "$audit/scripts/ranking/audit.py" test "$DEMO/source" "$DEMO"
)
```

For a fresh replay use a **new** output directory. The package's public
input cache supports an offline run. Without that cache, use the commented
alternative with `--fetch` once. It fetched 32,284,339 bytes here with a
64,000,000-byte total payload budget. Requests are limited to official
train TSV files and small rows pages. The live preview must still serve
the pinned revision. If it changes, use the saved cache. The code rejects
different prepared inputs.

```sh
export ROOT="$LAB/retrained"
CACHE=data/ranking-demo-v1/source
"$PY" -B -u scripts/ranking/reproduce.py "$CACHE" "$ROOT"
# Alternative for a fresh checkout without the local package
# CACHE="$LAB/source"
# "$PY" -B -u scripts/ranking/reproduce.py "$CACHE" "$ROOT" --fetch
python3 scripts/smoke_rank_ui.py "$ROOT"
SEARCH_ADDR=127.0.0.1:0 "$CARGO_TARGET_DIR/release/web-ui" --rank-demo "$ROOT/bundle"
```

Stop the foreground server before continuing. The training wrapper runs
`prepare.py`, `rank build` for each language, `lexical.py`, `quorum.py`,
`rerank.py`, `blend.py`, `dense.py`, `hybrid.py` and `configure.py` in that
order. Each individual training script after preparation accepts `"$ROOT"`.
The tested clean replay produced byte-identical input files, all 13 bundle
files including ablations, the ordered training pools and the selection
reports. Numeric libraries or CPU changes can alter floating-point output.
The freeze records the actual binaries and hashes for each run.

The next commands give the order used to validate, lock and score. The
original code was committed at `4a3efa7` and the pre-test manifest and
models at `e18aab0`. Each assessment requires a fresh output directory
under the experiment root. Use `verify` and `audit.py` on an existing run.
Only replay the same locked analysis on the retired test. Further tuning
requires another independent holdout for a new claim.

```sh
"$PY" -B -u scripts/ranking/evaluate.py validation "$ROOT"
"$PY" -B -u scripts/ranking/audit.py validation "$CACHE" "$ROOT"
"$PY" -B scripts/ranking/evaluate.py freeze "$ROOT"
"$PY" -B scripts/ranking/evaluate.py verify "$ROOT"
"$PY" -B -u scripts/ranking/evaluate.py test "$ROOT"
"$PY" -B -u scripts/ranking/audit.py test "$CACHE" "$ROOT"
"$PY" -B scripts/ranking/evaluate.py verify "$ROOT"
```

The published validation archive was independently regenerated before
freezing. Both copies had the same hash. The test run scored each test
query once across the predeclared comparisons. The subsequent audits
read saved IDs and labels. Their source files are in the local package.

| Artifact | SHA-256 |
| --- | --- |
| `freeze.json` | `b8261ed45040e5dda6eb82b56435d3ca64bf2c373743cb4f92aec0ec70fea9cd` |
| `assessment-validation/orders.jsonl.gz` | `31207e7cd48674b186f61b73b3fabd72fa384689eae383a323664ebf77b8a09d` |
| `assessment-test/orders.jsonl.gz` | `1c12fef3cf3bfd2836c207f7dbb4ce91e086f10cea039a030553424762fa508e` |

The HTTP parity test checks 68 combinations of language, source, gate
and reranking with two training questions. It verified every page,
6,641 IDs in total, and invalid requests. Chrome checks during development
exercised score expansion, passage expansion, pagination, empty results
and recovery from a query over 64 tokens. The 390 × 844 layout starts with
the ranking panel collapsed. A final Chrome check of the packaged launcher
covered both languages, a typed question, learned gating and hybrid fusion.
All test servers were stopped.

## Reproduce the performance checks

Profiling followed hybrid and demo implementation. The first unpinned
trial showed large changes even for unaffected methods. We repeated the
comparison with process-local CPU affinity on logical CPUs 2 and 4 of a
Core i7-13700KF, Linux 6.8 x86-64. Use two available CPUs on another host.
No existing process or global setting was changed.

| Build label | Revision | Change tested | Median stage before → after, ms |
| --- | --- | --- | ---: |
| `before` | `a8efacf` | First timed implementation | — |
| `cache` | `23f8929` | Reuse tree predictions for identical per-query title/body bitsets | Count-threshold gate + L1 13.48 → 1.36 |
| `prefix` | `8c8f5b0` | Partition by score and ID before sorting just the required top-k | Lexical ordering 2.44 → 1.41 |
| `rows` | `08badd6` | Replace per-document match allocations with a contiguous array and row offsets | Lexical query preparation 1.12 → .41 |
| `tiled` | `7ab8bb7` | Transpose the projection in groups of eight in memory, keep dot-product order | Dense scan 1.99 → .93 |

The trials are sequential snapshots of this host. Bootstrap intervals
quantify variation across sampled queries, with no adjustment for load
drift between builds. There was no speed tuning of the Boolean index or
the L2 model. Each trial uses 128 validation groups (64 per language),
one representative per group, 66 warmup requests and 4,224 measured
requests. Query and method rotations use deterministic hash order with
seed 4001. Server runtime uses two Tokio threads. Each serial request
starts a new HTTP connection, posts a plan and reads and parses the first
ten results. The timer includes client work. The engine clock excludes
dispatch and display document access, both timed separately. The trial
checks exact scores and IDs for all repeated first pages.

To repeat just the final trial with the frozen binaries and the packaged
reference data, use a new destination on the same host.

```sh
DEMO=data/ranking-demo-v1
taskset --cpu-list 2,4 python3 -u scripts/rank_latency.py measure \
  "$DEMO" "$LAB/trial.json" --binary "$DEMO/release/web-ui"
"$PY" scripts/rank_latency.py describe "$LAB/trial.json" "$LAB/summary.json" \
  --reference "$DEMO/timing/pin-before.json"
```

To recreate the full experiment from the local commit history, first build
the current executables and train a fresh `ROOT` as above. The following
rebuilds the four historical executables in isolated source trees while
sharing a private comparison target directory. Run each measurement by
itself. Check available space first.

```sh
df -h . /tmp
TIMES="$LAB/timing"
mkdir "$TIMES"
for spec in before-a8efacf cache-23f8929 prefix-8c8f5b0 rows-08badd6; do
  name=$(printf '%s' "$spec" | cut -d- -f1)
  revision=$(printf '%s' "$spec" | cut -d- -f2)
  mkdir "$TIMES/$name"
  git archive "$revision" Cargo.toml Cargo.lock crates | tar -x -C "$TIMES/$name"
  cargo build --manifest-path "$TIMES/$name/Cargo.toml" \
    --target-dir "$LAB/perf-target" --release --offline --locked \
    -p web-ui -p engine --bin web-ui --bin rank
  cp "$LAB/perf-target/release/web-ui" "$TIMES/web-ui-$name"
  if test "$name" = before; then cp "$LAB/perf-target/release/rank" "$TIMES/rank-before"; fi
done
cp "$CARGO_TARGET_DIR/release/web-ui" "$TIMES/web-ui-tiled"
for name in before cache prefix rows tiled; do
  taskset --cpu-list 2,4 python3 -u scripts/rank_latency.py measure \
    "$ROOT" "$TIMES/pin-$name.json" --binary "$TIMES/web-ui-$name"
  ref=()
  if test "$name" != before; then ref=(--reference "$TIMES/pin-before.json"); fi
  "$PY" scripts/rank_latency.py describe "$TIMES/pin-$name.json" \
    "$TIMES/metrics-$name.json" "${ref[@]}"
done
python3 scripts/rank_report.py "$ROOT" "$TIMES" "$LAB/review-tables"
```

[rank_latency.py](../scripts/rank_latency.py) resamples groups within
each language 10,000 times with PCG64 seed 4001. Keep all three repeats
together. Recompute differences of client p50 and p95 with the same draws
for each method and version. Report p99 descriptively. The deadline
sensitivity is computed on the validation workload only. It compares the
recorded pages to the offline ranking archive before applying the same
5 ms and 10 ms client limits to each method.

The following validation fingerprint covers full score lists, feature
rows, gate inspection, model margins and both fusion budgets. It excludes
clocks. The pre-optimization and final implementations produced the same
digest on this host.

```sh
EXPECTED=1b8605779d0b9c7f7a9b9fdd60e044e43db5225210d81399d4bd82713dee74f5
python3 scripts/ranking/parity.py "$ROOT" --binary "$TIMES/rank-before" --expected "$EXPECTED"
python3 scripts/ranking/parity.py "$ROOT" --expected "$EXPECTED"
```
