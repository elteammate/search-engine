# Engine and UI checkpoint

This checkpoint moves corpus operations below HTTP. The baseline is `768d2e0`.
It keeps the Boolean planner, cursor operators, analyzer, on-disk formats,
classic scoring and browser assets in place. The [evaluation plan](evaluation.md)
and subsequent [ranked passage experiment](ranking.md) are separate from this checkpoint.

## Calling the engine

The [public module and runnable example](../crates/engine/src/corpus/mod.rs)
use one concrete `Corpus`. The [integration tests](../crates/engine/tests/corpus.rs)
exercise it without starting a server.

| Owner | Contract |
| --- | --- |
| `engine::corpus::build_index` | Stream JSONL or `.zst` into a **new** directory, spill and merge field runs, store complete records and publish the manifest last. |
| `engine::corpus::resume_index` | Validate a saved merge plan and complete document store in an incomplete directory. Success consumes the run names there. Use disposable aliases to retain originals. |
| `Corpus::open(path, &config).await` | A file loads plain JSONL into RAM. A directory opens an existing snapshot read-only. Prepare any explicitly requested complements before returning. `AuxConfig::default()` disables them. |
| `Corpus::from_index(index)` | Reuse one classic RAM index and its documents. Reject zero or duplicate IDs. Build distinct title/content Boolean postings in ascending ID order. |
| `Corpus::run(&request, &tracer).await` | Evaluate Rhai, resolve terms against the snapshot, plan and execute. Return IDs, the plan and explanation, phase durations, truncation and any staged error. The caller supplies a tracer such as `NoopTracer` or `RecordingTracer` and owns recording completion. |
| `Corpus::documents()` | Share an `Arc<Documents>` across threads. `get` borrows a RAM record or decodes an owned disk record. `text` returns the full text. `classic_index` is available for RAM only. |
| `web-ui` | Parse CLI and environment, run Monoio on a dedicated worker and bridge to Axum. Own the bounded queue, trace level and export, HTTP errors, sessions, view models, page selection and display prefixes. |

Open and poll the disk corpus on the same Monoio runtime. Only share the
synchronous document handle with blocking readers. Boolean execution never
fetches article bodies. Opening a directory reads metadata including the
document directory, shard directories and skip data. A small result cap does
**not** bound startup memory or all posting work.

### Compatibility decisions

- `QueryRequest::new(script, cap, batch)` enforces a 256 KiB script limit, a cap of
  1–1,000,000 and a batch of 1–4,096 before queueing. The web defaults remain
  100,000 and 32. The executor checks the 30-second budget between batches.
- The outer cap reads at most one extra match **after** a script's root limit.
  An exact fit leaves `truncated` false. A lookahead can appear in Full trace
  replies but stays out of the result list. All Boolean IDs are nonzero `u32`.
- Invalid request limits return HTTP 400. Language, planner and executor
  failures remain completed runs with a staged error and no partial IDs.
  A completed plan survives executor failure. The web worker measures queue
  time separately. Its total includes trace finalization and serialization,
  excludes queue wait, and excludes subsequent document reads.
- Workbench rows use string IDs and 260 Unicode scalar values of text. Classic
  search returns up to 20 hits, breaks score ties in input order, and uses
  300 scalar values. The disk path retains HTTP 501 for classic search.
- RAM reads JSONL once. For the legacy RAM banner the first input URL now
  selects `enwiki` or the fallback `simplewiki`. Previously a hash-map iteration
  chose an arbitrary row. Mixed RAM inputs may display a different banner.
  Disk identity still comes from the manifest. Use source metadata for joins.
- The disk reader also rejects impossible directory counts, inconsistent decoded
  frame lengths and mismatched record IDs. This prevents returning the wrong
  document or slicing past a corrupt frame. It does no whole-index integrity scan.
  The [storage description](../README.md#disk-storage) covers the unchanged codec.

## Reproduce the checks

Run from the repository root on Linux. This run used Rust and Cargo 1.100.1,
Node 22.23.2, Python 3.12.3 and zstd 1.5.5. Check available space first.
The scratch budget was 2 GiB for the dependency cache, debug and release
binaries, tests, documentation and an isolated reconstruction of the baseline.
Observed usage was about 1.7 GiB. No Wikipedia download is needed.

```sh
git status --short --branch
git rev-parse master
df -h . /tmp
free -h
export CHECKPOINT="$(mktemp -d /tmp/engine-foundation.XXXXXXXX)"
export CARGO_TARGET_DIR="$CHECKPOINT/target" TMPDIR="$CHECKPOINT"
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
export CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=3 PYTHONDONTWRITEBYTECODE=1

# Skip these next two lines if all locked dependencies are already cached.
export CARGO_HOME="$CHECKPOINT/cargo"
cargo fetch --locked --target x86_64-unknown-linux-gnu

# Reconstruct the original executable without switching branches.
mkdir "$CHECKPOINT/base"
git archive 768d2e0 Cargo.toml Cargo.lock crates | tar -x -C "$CHECKPOINT/base"
cargo build --manifest-path "$CHECKPOINT/base/Cargo.toml" --target-dir "$CHECKPOINT/base-target" -p web-ui --offline --locked

cargo fmt --all -- --check
cargo test -p engine --test corpus --offline --locked
cargo test -p engine --locked --offline --doc
cargo test --workspace --locked --offline --no-fail-fast
cargo test --workspace --release --locked --offline --no-fail-fast
RUSTDOCFLAGS="-D warnings" cargo doc -p engine --no-deps --locked --offline
node --test crates/web-ui/static/navigation.test.cjs
python3 -m unittest discover -s scripts -p 'test_*.py'
cargo build --locked --offline -p web-ui
cargo build --locked --offline --release -p web-ui
python3 scripts/smoke_web_ui.py "$CARGO_TARGET_DIR/debug/web-ui" --baseline "$CHECKPOINT/base-target/debug/web-ui"
python3 scripts/smoke_web_ui.py "$CARGO_TARGET_DIR/release/web-ui" --baseline "$CHECKPOINT/base-target/debug/web-ui"
git diff --check 768d2e0
```

The workspace passed 148 Rust tests including doctests in each of debug and
release (143 in the baseline debug suite), the Node navigation test and both
Python extraction tests. The engine tests cover
RAM/disk parity across three batch sizes, complements, Unicode, sparse IDs,
error stages, missing/corrupt data, analyzer rejection, interrupted recovery
inputs and source-free reopen. Failures are injected only in temporary files.

[The HTTP smoke test](../scripts/smoke_web_ui.py) starts only its own processes
on `127.0.0.1:0`. It clears inherited auxiliary settings in those children.
The four-document fixture checks routes, classic ordering, truncation,
pagination, filtering, raw text, events, timeline, storage, recording export,
errors, eviction and opt-in complements. With `--baseline` it compares stable
API fields including scores, plans, rows and error messages, compares every
fixture index file byte for byte and cross-opens both versions. A 33-document
fixture crosses the compressed-list threshold. The current
`--resume-index` reconstructs the reference index byte for byte after
removing the temporary source. Both debug and release passed the fixture checks.

To exercise the optional bilingual smoke mode locally, use this tiny fixture.
The hashes of all five files matched before and after. The wildcard here is
limited to the new two-document directory.

```sh
d="$(mktemp -d "$CHECKPOINT/bilingual.XXXXXXXX")"
cat > "$d/input.jsonl" <<'JSONL'
{"id":10,"title":"Astronomy","url":"https://en.wikipedia.org/wiki/Astronomy","text":"Stars"}
{"id":20,"title":"Électromagnétisme","url":"https://fr.wikipedia.org/wiki/Électromagnétisme","text":"Physique"}
JSONL
"$CARGO_TARGET_DIR/release/web-ui" --build-index "$d/input.jsonl" "$d/index"
sha256sum "$d/index/"* >"$d/input.sha256"
python3 scripts/smoke_web_ui.py "$CARGO_TARGET_DIR/release/web-ui" --read-only-index "$d/index"
sha256sum -c "$d/input.sha256"
```

### Lint status

Skip this setup if Clippy is installed. For this host's Rust 1.100.1 on
x86-64 Linux, the component URL and hash came from
`$(rustc --print sysroot)/lib/rustlib/multirust-channel-manifest.toml`.
The optional 5.2 MiB archive and tools stay in the scratch directory.

```sh
(
  set -e
  cd "$CHECKPOINT"
  curl --fail --silent --show-error --connect-timeout 8 --max-time 60 --max-filesize 20000000 \
    https://static.rust-lang.org/dist/2026-11-27/clippy-1.100.1-x86_64-unknown-linux-gnu.tar.xz -o clippy.tar.xz
  echo "b52b5e99cefde12a46f861c39f335a4fc441e5c56bddf1f4884536ebf29a6fd7  clippy.tar.xz" | sha256sum --check
  tar -xf clippy.tar.xz --no-same-owner
)
export PATH="$CHECKPOINT/clippy-1.100.1-x86_64-unknown-linux-gnu/clippy-preview/bin:$PATH" LD_LIBRARY_PATH="$(rustc --print sysroot)/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
```

The following commands run from the repository root.

```sh
cargo clippy --workspace --all-targets --locked --offline --message-format=short
cargo clippy -p web-ui --all-targets --no-deps --locked --offline -- -D warnings
cargo clippy --workspace --all-targets --locked --offline -- -D warnings
```

The first two commands pass. The last fails on existing engine warnings
(18 library diagnostics, 20 including library tests, also present at baseline).
Comparing non-strict diagnostics by file and message gave 27 Rust locations
before and 23 after, with no additions. Cargo also flags the existing unused
`bytemuck` dependency.

### Browser checks

The following small manual fixture uses the same four IDs as the automated
test and shorter text. Run one server at a time, use the printed loopback URL
and stop that process with Ctrl-C before switching inputs.

```sh
cat > "$CHECKPOINT/fixture.jsonl" <<'JSONL'
{"id":42,"title":"Science","url":"https://en.wikipedia.org/wiki/Science","text":"Astronomy history physics café.","metadata":{"revision_id":1777,"source_wiki":"enwiki","source_page_id":201}}
{"id":1,"title":"Astronomy","url":"https://en.wikipedia.org/wiki/Astronomy","text":"Science astronomy physics."}
{"id":11,"title":"Café","url":"https://en.wikipedia.org/wiki/Caf%C3%A9","text":"Science history astronomy."}
{"id":4294967295,"title":"Rust","url":"https://en.wikipedia.org/wiki/Rust","text":"Café astronomy science."}
JSONL
"$CHECKPOINT/base-target/debug/web-ui" --build-index "$CHECKPOINT/fixture.jsonl" "$CHECKPOINT/baseline-index"
SEARCH_ADDR=127.0.0.1:0 TOKIO_WORKER_THREADS=2 "$CARGO_TARGET_DIR/release/web-ui" "$CHECKPOINT/fixture.jsonl"
# Stop the RAM fixture above before running the disk fixture.
SEARCH_ADDR=127.0.0.1:0 TOKIO_WORKER_THREADS=2 "$CARGO_TARGET_DIR/release/web-ui" "$CHECKPOINT/baseline-index"
```

In Chrome the default Intersection at `/` produced Science (42) and six
execution cursors in both modes. In RAM, `load(CONTENT,"astronomy",NONE)`
with Full, cap 2 and batch 1 gave IDs 1 and 11. The inspector included the
lookahead 42. Filtering the results by `CAFÉ` left one row. At `/search`,
`astronomy` returned 1, 42, 11, 4294967295. Opening the last raw document
showed its original text. On the baseline disk fixture,
`load(TITLE,"rust",POSITIONS)` displayed the planner error. The next run of
`load(CONTENT,"CAFÉ",NONE).and_not(load(TITLE,"science",NONE))` returned
4294967295. The automatic favicon request returned 404. App assets and
expected API requests loaded.

### Scope of the large-index check

The [read-only audit](miracl-audit.md#local-snapshot) details the single
startup, six capped title queries, provenance reads and metadata comparison.
The browser's automatic example was confined to temporary fixtures. No full
rebuild, exhaustive parity scan, large-scale recovery, load testing, relevance
experiment or latency benchmark was performed.
