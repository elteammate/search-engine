# Shared article snapshot v2

Builds and queries use the original v5 `documents.idx` and `documents.zst` in
read-only mode. They contain complete JSON records grouped into seekable zstd
frames. The Boolean posting files and v1 passage demo are separate. Keep the
original store at its recorded path. The sidecar binds the path, v5 format,
analyzer, count, file sizes and modification times of the manifest and document
pair. This local identity check cannot detect all same-size changes.

## Pilot and resource decision

The input has 10,031,579 records totaling 98,681,829,537 uncompressed bytes
(sum of the final little-endian u32 in each 28-byte v5 directory entry after
the 16-byte header). Sampling a centered 6,000-document window from each ID
decile covers early and late articles independently of any query judgments.
The pilot has 42,000 English and 18,000 French articles. It includes raw
wikitext, templates, references and markup.

[Preflight measurements](../experiments/article-v2/preflight.json) show
23,273,739 verified postings in 15.28 seconds of construction, 28.05 CPU
seconds and a 1,095,256 KiB high-water mark. The deep reader checked every
posting and compared both fields of 192 sampled term records to the source
analyzer. A second build paused after one dictionary partition. Resuming
produced byte-identical files. Scaling by raw bytes gives about 62 GB
including spills, 84 CPU-minutes and 46 minutes elapsed. The pilot has only
three inputs to merge. Budget 1–3 hours wall time for extra HDD seeks and
the larger vocabulary. Cap the process at 4.5 GiB virtual memory and 18,000
CPU seconds. Reserve 1 TiB of free HDD space in addition to a 160 GiB sidecar
budget. No v5 rebuild, full dump download or global configuration is needed.

## Completed side-by-side build

The [full build record](../experiments/article-v2/full-build.json) covers
7,249,099 English and 2,782,480 French pages, all with timestamps. With
three workers and 192 MiB input ranges, publication took 2,600.91 s wall
and 4,999.79 s CPU, or 3,857 articles/s and 37.94 MB/s of uncompressed
input. Process high water was 1,415,792 KiB. The result contains 491 page
ranges, 101 dictionary partitions, 95,224,178 distinct terms and
4,116,471,962 term/article postings.

| Component | Logical bytes |
| --- | ---: |
| Original v5 index, unchanged | 59,903,442,328 |
| Of which shared forward store | 31,178,531,205 |
| New coordinate data and skip tables | 22,378,476,655 |
| New FST dictionaries | 863,461,765 |
| New page directory | 491,128,390 |
| New serving manifest | 222,239 |
| **Increment for serving** | **23,733,289,049** |
| Increment including retained sorted runs and checkpoints | 56,033,437,818 |

These are additive sizes. The new index shares the original document
store and cannot replace or move it. The 340.46 s completion check walked
all postings and skip tables and reconciled 29,359,922 title tokens and
12,873,384,315 body tokens with the per-page lengths. The source audit
re-analyzed 256 evenly spaced original records and checked 768 term
records, including both frequencies and their capped coordinates.
The source inventory agreed before and after. This compares inode, byte
size and nanosecond mtime, plus SHA-256 for files up to 1 MiB. It does
not hash every byte of the original dump or inverted files.

The [source audit](../experiments/article-v2/source-audit.json) also
recounted `curie` from the public `analyze` command on the two Marie
Curie biographies. The title contained the word once at token 1 in
each edition. The 17,341-token English body had 486 occurrences, starting
at offsets 19, 45 and 48. The 12,232-token French body had 308, starting
at 6, 8 and 12. All counts and stored coordinates matched `article coords`.
These offsets are zero-based and count analyzed wikitext tokens.

I repeated the entire [deep check](../experiments/article-v2/final-check.json)
with the optimized reader. It decoded all 4,116,471,962 postings and
checked the same 768 sampled term records in 249.68 seconds, with exactly
the published counts. The two checks ran at different times and cache
states. Use the paired query replays to assess speed.

For the v2 additions, a separate SHA-256 list covers all 694 serving
files, including the manifest. The list is outside the snapshot. Its
own SHA-256 is
`1435135b6f769269932e018ab4b356917882af6defa79f503b68d32897da4112`.
Check it on the reference host with the commands below. The second
command streams the full 23.73 GB addition. The command never opens
any Boolean posting files.

```bash
H=/hdd/search-engine/ranking-scale-20261213
sha256sum "$H/serving.sha256"
(cd "$H/articles-v2" && sha256sum --quiet -c "$H/serving.sha256")
```

## Reproduction and recovery

Use Linux, the locked Rust workspace and Python 3.11+ for measurement.
Keep binaries in a private temporary target, and all large outputs under `H`.
The offline build assumes the Linux crates in Cargo.lock are cached.
The completed run lives in `/hdd/search-engine/ranking-scale-20261213`.
Reuse that published snapshot for searches. For a fresh build, first
choose a different, dedicated HDD directory on a volume with sufficient
space. These commands refuse to replace the initial inventory.

```bash
set -euo pipefail
: "${H:?Set H to a fresh dedicated HDD directory}"
test -d "$H" && test ! -e "$H/source-before.json" || exit 1
export ORIG=/hdd/search-engine/wikipedia-en-fr-unicode-v1
export IDX="$ORIG/index" SNAP="$H/articles-v2" PILOT="$H/pilot-60k"
export CARGO_TARGET_DIR="$(mktemp -d)/target" CARGO_BUILD_JOBS=3 CARGO_INCREMENTAL=0
df -h . "$H" /tmp
python3 scripts/article/inventory.py "$ORIG" > "$H/source-before.json"
(cd data/ranking-demo-v1 && sha256sum --quiet -c SHA256SUMS)
cargo test -p engine --offline --locked --lib article::
cargo test -p engine --offline --locked --test article
cargo build -p engine --release --bin article --locked --offline
A="$CARGO_TARGET_DIR/release/article"
pilot=(python3 scripts/article/measure.py --memory-mib 4608 --cpu-seconds 1200 "$A")
opts=(--pilot 6000 --workers 3 --run-mib 192 --budget-gib 32 --reserve-gib 1024)
"${pilot[@]}" build "$IDX" "$PILOT" "${opts[@]}" 2>&1 | tee "$H/pilot-build.log"
"${pilot[@]}" check "$PILOT" --deep --samples 64 2>&1 | tee "$H/pilot-check.log"
"${pilot[@]}" build "$IDX" "$H/resume-60k" "${opts[@]}" --stop-segments 1
"${pilot[@]}" build "$IDX" "$H/resume-60k" "${opts[@]}"
diff -qr "$PILOT" "$H/resume-60k"
```

For the full build, run the same command below on initial construction
and on restart.
Only a published snapshot with a passing completion check is ready to use.

```bash
df -h "$H"
python3 scripts/article/measure.py --memory-mib 4608 --cpu-seconds 18000 \
  "$A" build "$IDX" "$SNAP" --workers 3 --run-mib 192 --budget-gib 160 --reserve-gib 1024 \
  2>&1 | tee -a "$H/full-build.log"
python3 scripts/article/measure.py --memory-mib 4608 --cpu-seconds 3600 \
  "$A" check "$SNAP" --deep --samples 256 2>&1 | tee -a "$H/full-check.log"
python3 scripts/article/inventory.py "$ORIG" | cmp - "$H/source-before.json"
test ! -e "$H/serving.sha256"
(cd "$SNAP" && LC_ALL=C bash -c 'sha256sum manifest.json pages/*.bin segments/*.bin segments/*.fst') \
  > "$H/serving.pending"
mv -- "$H/serving.pending" "$H/serving.sha256"
```

`--stop-after N` limits new sorted runs. `--runs-only` pauses before the
merge. `--stop-segments N` limits new merge partitions. Check `published` in
the report. An exclusive file lock protects the destination. Checkpoints
sync payloads and publish a new JSON marker last by a same-directory
hard link. Restart verifies the plan and completed lengths, reuses the
runs and seeks each merge input to its first unconsumed term.

A planned pause resumes directly. After a crash the builder now refuses
occupied output names, including uncheckpointed payloads. Keep the
original directory intact. Resume in a fresh private copy with the same
plan and lock file, only the ranges with completed run JSON markers and
their matching page files, and the contiguous prefix of completed segment
triples. Leave out any pending files. If uncertain, rebuild into a new
directory. Never edit the source or a published sidecar.

## Disk layout and validation

* `plan.json` fixes the source, sampling, cap and range size. Each worker
  analyzes at most one input batch, with at most one oversized record in a
  batch of its own. The v5 row directory and selected ID array are resident.
  The builder rejects plans with over 2,048 runs. The merge shares 1 GiB of
  read-ahead across runs and buffers one term at a time. Checkpoints and the
  Linux process limit protect against unexpectedly large inputs.
* `pages/*.bin` starts with `ARTDOC02`. Row order stores original u32 document
  ID, u64 source page ID, u8 wiki (0 EN, 1 FR), u32 UTC edit day YYYYMMDD
  (zero missing), u32 lengths for both fields, u32 title byte length and UTF-8
  title. Counts and fixed-width fields use little endian. Rows are one-based
  across all languages. Duplicate (wiki, page ID) pairs are rejected on open. The same
  number in two wikis denotes two valid articles.
* `runs/*.bin` contains sorted term fragments and is restart workspace.
  Each `segments/*.fst` maps a term to its absolute offset in the matching
  `ARTPST02` file. Each list starts with three u32s giving payload bytes,
  document frequency and number of skip triples. Triples contain cumulative
  last row, posting count and encoded byte end at a run boundary. Frequent
  lists include these checkpoints for seeking.
* The remaining bytes are unsigned base-128 little-endian varints with
  continuation in bit 7. Each posting holds a positive row delta, twice the
  full body term frequency plus a title-present bit, then, when present,
  full title frequency and title positions, then body positions. Each field
  stores the first min(frequency, 3) zero-based Unicode token offsets, first
  absolute then positive gaps. Title and body never share coordinates.
  These are early position features only. A later phrase can be absent from
  this payload even when the exact source contains it.
* `check` validates version, analyzer, original identity, range/partition
  coverage, FST checksums, page identities and totals. `--deep` decodes the
  complete stream, validates the acceleration table and totals frequencies
  separately for every field of every page. `--samples` checks actual tokens
  against independently read forward records. This samples source agreement
  rather than reanalyzing ten million pages.

## Date coverage

The source receipts are both labeled `20261001`. The last revision
present on each page determines eligibility, even if its timestamp falls
after that label. None of the 10,031,579 rows is undated. An inclusive
upper bound of `2026-10-01` would exclude 460,741 English pages.

| Wiki | Pages | Earliest stored edit day | Latest stored edit day | After 2026-10-01 |
| --- | ---: | --- | --- | ---: |
| English | 7,249,099 | 2008-06-15 | 2026-10-08 | 460,741 |
| French | 2,782,480 | 2006-10-30 | 2026-10-01 | 0 |

This check reads the v2 page headers and skips the variable-length titles.
It prints the edition, row count, number of undated rows, date range and
number of rows beyond the nominal date. Run it with `SNAP` set as above.

```bash
python3 scripts/article/measure.py --memory-mib 256 --cpu-seconds 120 python3 - "$SNAP" <<'PY'
import collections, datetime, json, pathlib, sys
sys.path.insert(0, "scripts/article")
from collection import PAGE
root = pathlib.Path(sys.argv[1])
meta = json.loads((root/"manifest.json").read_text())
assert meta["plan"]["version"] == 2 and not meta["plan"]["sample_per_decile"]
days = {w:collections.Counter() for w in ("enwiki", "frwiki")}
for run in meta["runs"]:
    data = (root/"pages"/f"{run['number']:05}.bin").read_bytes()
    assert data[:8] == b"ARTDOC02" and len(data) == run["pages_bytes"]
    pos = 8
    for _ in range(run["count"]):
        _, _, wiki, day, _, _, length = PAGE.unpack_from(data, pos)
        days[("enwiki", "frwiki")[wiki]][day] += 1
        pos += PAGE.size + length
    assert pos == len(data)
assert sum(c.total() for c in days.values()) == meta["plan"]["documents"]
for wiki, counts in days.items():
    dates = [datetime.date.fromisoformat(str(key)) for key in counts if key]
    print(wiki, counts.total(), counts[0], min(dates), max(dates),
          sum(n for d, n in counts.items() if d > 20261001))
PY
```
