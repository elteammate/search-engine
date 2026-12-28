# Run the optional article block experiment

Use Bash at the repository root. [Method, tradeoffs and results](article-blocks.md) ·
[Independent quorum interpretation](quorum-monoforest.md)

## Try the measured version on this machine

The published launcher `./data/article-demo-v2/run` still runs the
original. These commands use a private copy of the experimental binaries.
The HDD is mounted noexec. Only the derived directory and logs go there.
Opening it adds about 1 GB of resident tables per process. Do not put a
new file under either published index.

```bash
set -euo pipefail
H=/hdd/search-engine/ranking-scale-20261213
F="$H/followup-81PP5W1h"
SNAP="$H/articles-v2"
PILOT="$H/pilot-60k"
MODEL="$H/model"
PAN="$H/panels"
V1=data/ranking-demo-v1
PKG=data/article-demo-v2
B="$PKG/release/article"
PREWEB="$PKG/release/web-ui"
df -h . /tmp "$F"
(cd "$PKG" && sha256sum --quiet -c SHA256SUMS)
(cd "$F/selected" && echo '227d197499b260031bcc8ab83a5ecc1a439c9cec2ce239d10220cf387a889d8e  SHA256SUMS' |
  sha256sum --quiet -c - && sha256sum --quiet -c SHA256SUMS)
sha256sum --quiet -c "$F/directories.sha256"
RUN=$(mktemp -d)
export TMPDIR="$RUN" MALLOC_ARENA_MAX=2 RAYON_NUM_THREADS=2 TOKIO_WORKER_THREADS=2
export PYTHONDONTWRITEBYTECODE=1 OPENBLAS_NUM_THREADS=1 OMP_NUM_THREADS=1 MKL_NUM_THREADS=1
A="$RUN/article"
WEB="$RUN/web-ui"
install -m 700 "$F/selected/article" "$A"
install -m 700 "$F/selected/web-ui" "$WEB"
capped() {
  local mem=$1 sec=$2
  shift 2
  python3 scripts/article/measure.py --memory-mib "$mem" --cpu-seconds "$sec" "$@"
}
capped 4900 300 "$A" check-blocks "$SNAP" "$F/full.ab1"
capped 4900 300 "$A" audit-search "$SNAP" --model "$MODEL" --blocks "$F/full.ab1" <<'JSONL'
{"query":"What is the largest asteroid?","ranking":"learned","limit":3}
{"query":"histoire de la musique française","quorum":"adaptive","ranking":"learned","limit":3,"filters":{"wiki":"frwiki","edited_from":"2024-01-01","edited_to":"2026-07-01"}}
JSONL
SEARCH_ADDR=127.0.0.1:0 "$WEB" --articles "$SNAP" --model "$MODEL" --blocks "$F/full.ab1"
```

Open the printed URL. The optional `blocks` field in `GET /api/articles`
confirms activation. `POST /api/articles` is unchanged. Stop the foreground
process with Ctrl+C. Omit `--blocks FILE` to disable acceleration.
`check-blocks` fails on stale metadata. The server and `search` instead
warn and continue with ordinary traversal. In the offline `audit-search`
output, `audit.lexical` contains the complete pre-L2 pool even when the
requested display limit is smaller. `audit.blocks` is zero for ordinary
traversal, including phrase predicates. `audit.payload_bytes` includes
the original payloads of **all distinct query terms**.

The first example returned **Asteroid** followed by **Asteroid belt**
and **Colonization of the asteroid belt**. It read 823 of 308,986
available blocks. The second returned **Musique baroque française** at
rank one, required three distinct words and read 1,390 of 312,053
blocks. Both audits had 50 candidates and displayed three hits.

For the browser check, open the URL, select **Marie Curie**, then enter
the first example above and follow **Next**. For the second example set
**Language** to Français, set the From and To dates, pick **Learned
minimum** and **Apply options**. Visit all five pages. Expand **Search
details** to see the minimum and the original non-timing counters.
The saved observations contain the three actual input objects and
the edition/page IDs, dates and overlap counts from each displayed row.
This replay checks the observations directly against the published binary.

```bash
capped 4900 240 python3 - "$F/chrome.dom.json" "$B" "$SNAP" "$MODEL" <<'PY'
import json, subprocess, sys
with open(sys.argv[1]) as f:
    cases = json.load(f)
inputs = "".join(json.dumps(c["request"])+"\n" for c in cases)
out = subprocess.check_output([sys.argv[2], "search", sys.argv[3], "--model", sys.argv[4]],
                              input=inputs, text=True)
for case, line in zip(cases, out.splitlines(), strict=True):
    top = json.loads(line)["hits"][:len(case["ids"])]
    assert [h["wiki"][:2]+"-"+str(h["source_page_id"]) for h in top] == case["ids"]
    assert [h["edited_on"] for h in top] == case["dates"]
    assert [h["matched_words"] for h in top] == case["counts"]
    print(case["request"]["query"], len(top))
PY
```

## Rebuild the programs if desired

Use the local cached numeric packages from
[the existing replay guide](article-reproduction.md#preparing-a-fresh-replay)
to set `PY` and `PYTHONPATH` for the bootstrap. Scripts that call
`python3` here use standard library Python. To build the two programs
instead of using the copies, keep the setup above and use a private Cargo
cache and target. Check space before building. The measured run used
Rust 1.100.1 and three build workers. Allow at least 2 GiB of temporary
space for the cache, release binaries, examples and workspace tests.

```bash
df -h . /tmp "$H"
export CARGO_HOME="$RUN/cargo" CARGO_TARGET_DIR="$RUN/target"
export CARGO_BUILD_JOBS=3 CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
(cd "$H/tooling" && sha256sum --quiet -c SHA256SUMS)
mkdir "$CARGO_HOME"
tar -C "$CARGO_HOME" -xf "$H/tooling/cargo-linux.tar" --no-same-owner
capped 4096 1200 cargo build --offline --locked -p engine --bin article --release
capped 3800 1200 cargo build --offline --locked -p web-ui --bin web-ui --release
A="$CARGO_TARGET_DIR/release/article"
WEB="$CARGO_TARGET_DIR/release/web-ui"
```

## Reproduce the sidecar and measurements

The same accelerator file works for every implementation measured here.
Use the retained files for a short replay. The alternative build below
only streams the existing dictionaries and decodes selected lists. It
creates new metadata with an exclusive filename. A different filesystem,
copy of the snapshot, or replacement of any posting segment requires
new metadata. The on-disk binding uses Unix file identity. This build
leaves `SNAP`, its underlying source and the demo unchanged. Set
`REPLAY_HOME` to a writable HDD directory outside the published trees.

```bash
REPLAY_HOME=${REPLAY_HOME:-/hdd/search-engine}
df -h "$REPLAY_HOME" /tmp .
test "$(df -B1 --output=avail "$REPLAY_HOME" | tail -1)" -gt 68719476736
test "$(awk '/MemAvailable:/{print $2}' /proc/meminfo)" -gt 10485760
D=$(mktemp -d "$REPLAY_HOME/block-replay-XXXXXXXX")
SMALL="$F/pilot.ab1"
FULL="$F/full.ab1"
# Optional, to regenerate into this new directory, first on the pilot.
# SMALL="$D/pilot.ab1"
# capped 1400 120 "$A" build-blocks "$PILOT" "$SMALL" 2>&1 | tee "$D/pilot-make.log"
capped 1400 120 "$A" check-blocks "$PILOT" "$SMALL"
capped 1650 300 python3 scripts/blocks/smoke.py "$B" "$A" "$WEB" "$PILOT" "$MODEL" "$SMALL"
```

Use a separate output name for each run. Both processes inherit the
memory and CPU limits **per process**. A full pair can require about
5–6 GiB combined. Keep timing runs serial. Each script checks responses
as they arrive. A nonzero exit invalidates the measurement.

```bash
compare_article_blocks() {
  local snap=$1 directory=$2 label=$3
  shift 3
  capped 4900 3600 python3 scripts/blocks/bench.py "$B" "$A" "$snap" "$MODEL" \
    "$directory" "$V1/data" "$PAN" "$D/$label" "$@" 2>&1 | tee "$D/$label.log"
}
report_article_blocks() {
  capped 1800 180 "$PY" scripts/blocks/report.py "$1" "$D/$2" "$D/$3" "$D/$3/report.json"
}
compare_article_blocks "$PILOT" "$SMALL" pilot-proof
compare_article_blocks "$PILOT" "$SMALL" pilot-pairs --repeats 8
report_article_blocks "$PILOT" pilot-proof pilot-pairs

# Optional after checking the pilot and free space.
# FULL="$D/full.ab1"
# capped 4900 900 "$A" build-blocks "$SNAP" "$FULL" 2>&1 | tee "$D/full-make.log"
capped 4900 300 "$A" check-blocks "$SNAP" "$FULL"
compare_article_blocks "$SNAP" "$FULL" full-proof6
compare_article_blocks "$SNAP" "$FULL" release-cli --repeats 4
report_article_blocks "$SNAP" full-proof6 release-cli
compare_article_blocks "$SNAP" "$FULL" late-cli --ordinary --repeats 4 \
  --panels questions aliases filtered title body
report_article_blocks "$SNAP" full-proof6 late-cli

capped 4900 2400 python3 scripts/blocks/http_pair.py "$PREWEB" "$WEB" \
  "$SNAP" "$MODEL" "$FULL" "$V1/data" "$PAN" "$D/full-proof6" "$D/final-http" \
  --repeats 2 --panels questions adaptive filtered half aliases date title body
report_article_blocks "$SNAP" full-proof6 final-http

# Follow-up to the two-pass title tail. Use the same controls with eight passes.
capped 4900 2400 python3 scripts/blocks/http_pair.py "$PREWEB" "$WEB" \
  "$SNAP" "$MODEL" "$FULL" "$V1/data" "$PAN" "$D/full-proof6" "$D/phrase-http" \
  --repeats 8 --panels title body
report_article_blocks "$SNAP" full-proof6 phrase-http
```

`bench.py` records `/proc/PID/io` only when accessible for its own
children. In a restricted sandbox the I/O fields can be absent. The
original timings used normal reviewed local execution. No permission
or machine settings need to change. The HTTP harness creates two
temporary loopback services. It compares HTTP responses against CLI
evidence and stops only those two children.

### Extra exactness controls

The standalone [block audit](../crates/engine/examples/block_audit.rs)
reads each directory span from the original v2 segments. It independently
decodes the row deltas, two field frequencies and up to three positions
per field. A proposed cut must end on a posting boundary, contain only
the stated rows and reproduce both masks and maxima. This verifies the
entire selected directory outside the query path. It uses one FST and
one list at a time. Run it after the source binding checks with the
private Cargo setup above, outside the timing comparison.

```bash
df -h . /tmp "$H"
capped 3900 400 cargo test --offline --locked -p engine --example block_audit
capped 3900 600 cargo build --offline --locked -p engine --example block_audit --release
capped 1200 120 "$CARGO_TARGET_DIR/release/examples/block_audit" "$PILOT" "$SMALL" \
  --frequencies > "$D/frequencies-pilot.json"
capped 1200 450 "$CARGO_TARGET_DIR/release/examples/block_audit" "$SNAP" "$FULL" \
  --frequencies > "$D/frequencies.json"
```

Each retuned check uses `audit-search --bm25 K1 TITLE_B BODY_B` with
and without the sidecar on the same snapshot. Learned scoring stays
fixed. The stress requests use frequent single words only. They are
outside the 488-request reference panels.

```bash
values=('1.9 0.1 0.95' '0 1 0' '5.0 0.95 0.05')
for i in 0 1 2; do
  read -r k title body <<<"${values[i]}"
  settings=(--panels questions adaptive aliases filtered --bm25 "$k" "$title" "$body")
  compare_article_blocks "$PILOT" "$SMALL" "final-pilot-retune$i" "${settings[@]}"
  compare_article_blocks "$SNAP" "$FULL" "retuned-full-$i" "${settings[@]}"
done
compare_article_blocks "$SNAP" "$FULL" stress-proof --panels single
compare_article_blocks "$SNAP" "$FULL" stress-cli --panels single --repeats 4
capped 1800 180 "$PY" scripts/blocks/report.py "$SNAP" "$D/stress-proof" \
  "$D/stress-cli" "$D/stress-cli/report.json" --frequencies "$D/frequencies.json"
capped 4900 2400 python3 scripts/blocks/validation.py "$H" "$A" "$FULL" "$D/validation-verified"
compare_article_blocks "$SNAP" "$FULL" validation-cli --panels validation --repeats 4
report_article_blocks "$SNAP" validation-verified validation-cli
```

The single-word report checks the selected strings, DF and posting
bytes against the separate frequency audit. Its TF slices use the
actual total number of title and body occurrences, including repeats
beyond the first three stored positions.

The [validation control](../scripts/blocks/validation.py) uses the
existing `final-retrieval/validation` outputs and checks the original
plans, group panel, snapshot manifest and published model files. The
`pool` files supply ordered early-position candidates for learned
search. The script compares all the lexical and final scores as binary64
values. Other lexical policies have their own original scored outputs.
The paired CLI replay uses all validation queries in original file
order. It rechecks the final responses directly against the published
binary, including fields such as URLs absent from the historical files.
The only inputs to timing slices are the earlier query group, language
and type plus the frequency and work measurements. No test run is
necessary.

To check query reuse, tokenize the timing requests with the published
analyzer and compare token sequences to validation. The minimum and
filter variants repeat strings already covered by the question and
entity panels.

```bash
python3 - "$PAN" "$V1/data" "$B" <<'PY'
import json, subprocess, sys
from pathlib import Path
sys.path.insert(0, "scripts/blocks")
from bench import traffic
from retrieve import load_panel
panels, v1, binary = map(Path, sys.argv[1:])
controls = [req["query"] for name in ("questions", "aliases", "date", "single")
            for _, _, _, req in traffic(name, v1, panels)]
inputs = "".join(json.dumps(q)+"\n" for q in controls)
words = subprocess.check_output([binary, "analyze"], input=inputs, text=True).splitlines()
assert len(words) == len(controls) == 260
seen = {tuple(json.loads(line)) for line in words}
rows = load_panel(panels, "validation")
assert len(rows) == 3222 and not any(tuple(t["engine_words"]) in seen for t in rows)
PY
```

### Trace provenance

The original run directory `$F` contains `plan.json`, process logs,
`events.jsonl` and, for timed runs, `report.json` in the corresponding
subdirectories. Warm observations record which arm ran first. The
original release CLI and web hashes are in the paired reports. The
intermediate pairs used the same directory in both processes and
`--compare PREVIOUS_ARTICLE_BINARY`, which replaces the old CLI in
timings only. Their separate checks use the published CLI as usual.

| Version | Implementation commit | Archived article CLI | Full proof | Direct timing |
|---|---|---|---|---|
| Prefix | `3dd959b` | `$F/quick-r1/article` | `full-proof1` | `full-first` |
| Membership | `930d597` | `$F/article-r2` | `full-proof2` | `full-refine-pair` |
| Length and TF | `763c228` | `$F/article-r3` | `full-proof3` | `full-local-pair` |
| Date masks | `ba88301` | `$F/bin/article` | `full-proof4` | `full-mask-pair`, `final-cli`, `default-cli` |
| Inlined admission | `69c50fa` | `$F/article-r5` | `full-proof5` | `inline-cli` |
| Deferred row slicing | `3744f69` | `$F/selected/article` | `full-proof6` | `late-cli`, `release-cli` |

The three controls `default-cli`, `inline-cli` and `late-cli` disable the
directory and pair against the published CLI. The other numbered
implementations are historical controls. `release-cli` is the final
paired measurement with the directory enabled. The first-pass table
covers the earliest run with physical I/O, both direct comparisons
on the full question panel and the first grouped validation pass.

To regenerate the compact tables from the original evidence, keep `F`
pointing to the original run. Use brace expansion in Bash. A new build
can have a different binary hash. Compare ordered output digests by
snapshot, panel and tuning. Repeated timings will vary.

```bash
# No engine launch. Recompute the paired bootstrap and check each result.
verify_article_report() {
  local proof=$1 run=$2 label=$3
  shift 3
  capped 1800 180 "$PY" scripts/blocks/report.py "$SNAP" "$F/$proof" \
    "$F/$run" "$D/recalculated-$label.json" "$@"
  cmp "$D/recalculated-$label.json" "experiments/article-blocks/$label.json"
}
verify_article_report full-proof6 release-cli cli
verify_article_report full-proof6 final-http http
verify_article_report full-proof6 phrase-http phrase-http
verify_article_report stress-proof stress-cli single --frequencies "$F/frequencies.json"
verify_article_report validation-verified validation-cli grouped-cli
cmp "$F/validation-verified/verified.json" experiments/article-blocks/validation.json
"$PY" scripts/blocks/summary.py proofs \
  "$F"/{pilot-proof2,pilot-refine-proof,pilot-local-proof,pilot-mask-proof,pilot-inline-proof,pilot-late-proof} \
  "$F"/full-proof{1,2,3,4,5,6} "$F"/pilot-retune{0,1,2} \
  "$F"/final-pilot-retune{0,1,2} "$F"/retuned-full-{0,1,2} "$F/stress-proof" "$F/validation-verified" |
  cmp - experiments/article-blocks/checks.json
"$PY" scripts/blocks/summary.py contrasts \
  "$F"/{pilot-io1,pilot-refine-pair,pilot-local-pair,pilot-mask-pair} \
  "$F"/{pilot-inline-default,pilot-inline-pair,pilot-late-default,pilot-late-pair} \
  "$F"/{full-first,full-refine-pair,full-local-pair,full-mask-pair} \
  "$F"/{default-cli,final-cli,inline-cli,late-cli,release-cli,stress-cli,validation-cli} |
  cmp - experiments/article-blocks/contrasts.tsv
"$PY" scripts/blocks/summary.py initial "$F"/{full-first,final-cli,release-cli,validation-cli} |
  cmp - experiments/article-blocks/initial.tsv
```

## Regression and preservation checks

Use the private Cargo setup above. The Boolean fixture has its own
temporary corpus and compares index bytes in both directions. The
existing Boolean smoke reads only three hits for each of two title
terms. The passage comparison uses the packaged v1 batch executable as
the reference. All HTTP subprocesses bind to `127.0.0.1:0`.

```bash
df -h . /tmp "$H"
cargo fmt --all -- --check
RUST_TEST_THREADS=2 capped 3900 1200 cargo test --offline --locked --workspace
capped 900 300 python3 -m unittest discover -s scripts -p 'test_*.py'
capped 1400 200 "$PY" scripts/quorum/check.py
capped 2400 600 python3 scripts/smoke_articles.py "$WEB" "$A"
capped 4900 600 python3 scripts/smoke_articles.py "$WEB" "$A" --snapshot "$SNAP" --model "$MODEL"
capped 2400 600 python3 scripts/smoke_web_ui.py "$WEB" --baseline "$PREWEB"
CARGO_TARGET_DIR="$V1" capped 1800 300 python3 scripts/smoke_rank_ui.py "$V1" --binary "$WEB"
ORIG=/hdd/search-engine/wikipedia-en-fr-unicode-v1
test "$(awk '/MemAvailable:/{print $2}' /proc/meminfo)" -gt 14680064
capped 8192 360 python3 scripts/smoke_web_ui.py "$WEB" --read-only-index "$ORIG/index"
(cd "$PKG" && sha256sum --quiet -c SHA256SUMS)
(cd "$V1" && sha256sum --quiet -c SHA256SUMS)
python3 scripts/article/inventory.py "$ORIG" | cmp - "$H/source-before.json"
# Sequential read of 23.73 GB. Run outside timing measurements.
(cd "$SNAP" && sha256sum --quiet -c "$H/serving.sha256")
```

The earlier experiment's source guard should still reject modified
engine code for its frozen test. To check those 44 paths at the original
revision without changing branches or executing test queries, use

```bash
python3 - <<'PY'
import json,hashlib,subprocess
from pathlib import Path
freeze=json.loads(Path("experiments/article-v2/freeze.json").read_bytes())
for name,want in freeze['files'].items():
    data=subprocess.check_output(['git','show','f5d8f2d:'+name])
    assert hashlib.sha256(data).hexdigest()==want,name
print('Verified',len(freeze['files']),'frozen inputs at f5d8f2d')
PY
```
