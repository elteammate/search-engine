# Portable Lucene / L0 comparison

Lucene is an embedded Java library, not a server. `setup.py` downloads the pinned
Apache Lucene 10.5.2 core JAR from Maven Central and checks its SHA-512. It uses an
installed JDK 21+ `jlink` to build a private runtime, including the compiler. No
sudo, Maven, Gradle, service, global Java settings, or system installation is used.
Setup also uses a local C compiler and JDK headers to build the small Linux
thread-affinity helper. The resulting directory can be moved to another compatible Linux x86-64 machine;
its `lucene` launcher resolves everything relative to itself. Other platforms
should build their own runtime. The runtime retains its license notices; the JAR
contains Apache's license and notice files.

## Setup and indexing

From the repository root:

```sh
python3 benchmarks/lucene/setup.py data/lucene-portable
cargo build --release -p engine --example lucene_bench --locked --offline
mkdir -p /mnt/E/search-engine/lucene-200k
target/release/examples/lucene_bench export \
  /mnt/E/search-engine/enwiki-200k/documents.jsonl \
  /mnt/E/search-engine/lucene-200k/tokens.bin
data/lucene-portable/lucene index \
  /mnt/E/search-engine/lucene-200k/tokens.bin \
  /mnt/E/search-engine/lucene-200k/index-ordered
```

Export and indexing refuse to overwrite their output. A failed partial export or
index must be moved aside before retrying. The intermediate token stream can be
removed after successful indexing. Export reproduces the existing disk index's
Rust Unicode alphanumeric splitting, lowercase conversion and per-document
deduplication. Source IDs must be strictly ascending; otherwise it fails rather
than silently changing limited query results. This corpus contains raw Wikipedia
wikitext, not rendered article text. Both engines see exactly the same terms.

Lucene stores title/content with `IndexOptions.DOCS`, no frequencies, positions,
norms or stored text. A numeric `source_order` DocValues field enforces original
document order across Lucene segment merges, so root limits have the same meaning.
It is validated before timing and is not read during queries. A separate 8-byte-per-document ID map translates
Lucene's contiguous internal IDs back to our source IDs. It is loaded before
measurement. Indexing uses 256 MiB flush buffers, a 1.5 GiB heap cap and an explicit
one-segment force merge. Indexing and merge times are logged separately from queries.

## Run

```sh
python3 benchmarks/lucene/compare.py \
  --l0-index /mnt/E/search-engine/enwiki-200k/index-v2 \
  --lucene-index /mnt/E/search-engine/lucene-200k/index-ordered \
  --output data/lucene-comparison
```

The default is three fresh-process trials per engine, 500 warmup executions per
query and 100 measured executions per query. Engines run sequentially with their
order alternated between trials; query order rotates between rounds. Both benchmark
processes are pinned to the same logical CPU (lowest allowed by default; override
with `--cpu N`) to avoid P-core/E-core scheduling differences. Reports
include every raw sample, per-process logs, environment, source revision/dirty
status, counts, order-sensitive wrapping 64-bit hashes and size totals. A mismatch
aborts reporting. Hash checking is a strong regression check, not a byte-for-byte
proof. Edit `queries.tsv` for additional postfix expressions (`field:term`, `&`,
`|`), with a root limit of zero meaning unlimited.

## What is measured

- L0: preplanned query, new executor, 256-entry batches, NoopTracer, DocIds consumed
  into a count and rolling checksum. Native Monoio disk sources and RAM skip indexes.
- Lucene: pre-rewritten query and prebuilt Weight, fresh scorers/iterators,
  `COMPLETE_NO_SCORES`, disabled query cache, one query thread, identical count and
  rolling checksum. This uses Lucene's low-level `DocIdSetIterator` path, not a
  top-k collector or the optimized bulk-scoring/count-only path.
- Timing includes cursor/scorer construction and exhausting/limiting iteration.
  It excludes corpus/index opening, language parsing, planning/weight creation,
  warmup, UI, HTTP, tracing, result lists, snippets and JSON output.
- Lucene may rewrite equivalent Boolean expressions and choose different execution
  strategies. This compares complete execution paths, not individual identical
  operator implementations. Lucene's external-ID array lookup is inside its timing.
- Both indexes live on the same HDD. Warmup makes this a warmed OS-cache throughput
  comparison, **not cold HDD latency**, concurrent throughput, or a full search
  product benchmark. Caches are never dropped. Lucene uses `MMapDirectory`; L0 uses
  explicit asynchronous reads, so even cached I/O overhead differs.
- L0 size totals include posting shards/skip sidecars, exclude forward snippets;
  Lucene totals include index files and the external ID map. Lucene compresses
  postings and packs small lists; L0 currently uses uncompressed 4 KiB list blocks.
- JVM warmup/JIT, GC, background processes and the current memory pressure can cause
  outliers. Inspect distributions and repeat before treating tiny differences as
  meaningful. The UI server need not be stopped but its memory footprint remains.

Sources: [Apache Lucene](https://lucene.apache.org/core/),
[Lucene release notes](https://lucene.apache.org/core/corenews.html),
[Java jlink](https://docs.oracle.com/en/java/javase/21/docs/specs/man/jlink.html).

## Validation

After building the example, web-ui binary and bundle, run
`python3 benchmarks/lucene/smoke.py`. It checks both engines against known IDs for
Unicode lowercase expansion, non-ASCII terms, IDs above `i64::MAX`, AND/OR,
limits, and missing terms. This is a correctness test; its tiny warmup counts are
not performance measurements.

## Profiling phase controls

Both benchmark harnesses accept optional `BENCH_PERF_CONTROL` and
`BENCH_PERF_ACK` environment variables naming perf control/acknowledgement FIFOs.
With perf started disabled (`-D -1 --control fifo:CONTROL,ACK`), the harness
enables counters after warmup and disables them before reporting and teardown.
The acknowledged commands run outside per-query timers. Without these variables,
only phase markers are written to stderr; benchmark execution is unchanged.
Native plan explanations are also printed before warmup.

## Random-query load comparison

Build the native example and recompile the Java harness after changing it:

```sh
cargo build --release -p engine --example lucene_bench --locked --offline
data/lucene-portable/runtime/bin/javac \
  -cp data/lucene-portable/lucene-core-10.5.2.jar \
  -d data/lucene-portable/classes benchmarks/lucene/LuceneBench.java
python3 benchmarks/lucene/random_load.py \
  --l0-index /mnt/E/search-engine/enwiki-200k/index-v2 \
  --lucene-index /mnt/E/search-engine/lucene-200k/index-ordered \
  --output data/lucene-random-load
```

The default seed generates 160 expressions, each with unlimited and 100-result
variants: 320 cases total. Eight equally weighted families cover single terms,
balanced AND, skewed AND, OR, three-way AND, nested AND/OR, cross-field AND and
three-way OR. Terms are sampled from the actual native index directory using
bounded reservoirs, restricted to lowercase ASCII alphabetic terms of length
3–24 with at least 10 documents. Frequency buckets are 10–999, 1,000–19,999 and
20,000+ documents. This is a synthetic operation mix over raw Wikipedia
wikitext, not a model of real user queries; some combinations have zero matches.

Each worker receives a reproducible, independently shuffled permutation of the
cases per round, identical between engines. Default warmup is 40 complete rounds,
followed by 200 measured rounds; three trials alternate engine order at each
concurrency level. One and two independent process workers run on CPUs 0 and 2
(distinct P-cores on the test machine). Override `--workers` and `--cpus` on other
machines, accounting for each native worker's full index-metadata footprint.

Workers open and warm sequentially, then wait at a common start barrier. Each
worker continuously executes one query at a time. This is **closed-loop load**:
reported latency excludes an external request queue and does not measure
overload behavior or an HTTP service SLA. Throughput spans the workers' combined
measurement window; startup, warmup and teardown are excluded. Millisecond wall
timestamps align workers, with monotonic clocks measuring their durations.

Reports contain aggregate throughput, p50/p95/p99 request latency, separate
family/limit breakdowns, correctness digests, all per-query samples, selected
vocabulary frequencies and exact schedules. Every query's count and ordered
hash must match across engines, workers and trials before a report is emitted.
The retained query set is repeatedly warmed, not a cold-cache scan over the
entire vocabulary.

The harness controls `BENCH_ORDER`, `BENCH_READY`, `BENCH_GO` and
`BENCH_METRICS` are benchmark-only. They leave the production execution path
unchanged.


## Shared-index threaded load

Use `--threaded` to run all workers in one process per engine. L0 loads every
directory entry once using `loader::open_shared` and retains the entire shared
index throughout the run. Each worker binds its own Monoio file descriptors
and the posting sources needed for its prepared plans; it does not retain a
private copy of the directory. Skip maxima use shared immutable Arc slices.
Lucene shares one DirectoryReader and external-ID array, with independent
scorers and per-worker prepared weights. Workers warm concurrently and wait
at the same measurement start gate.

Linux thread affinity for Java uses the small benchmark-only JNI helper in
`affinity.c`. Build it against your JDK headers (adjust the JDK path as needed):

```sh
cc -shared -fPIC -O2 -Wall -Wextra -Werror   -I/usr/lib/jvm/java-21-openjdk-amd64/include   -I/usr/lib/jvm/java-21-openjdk-amd64/include/linux   benchmarks/lucene/affinity.c -o data/lucene-portable/libbench-affinity.so
python3 benchmarks/lucene/random_load.py   --l0-index /mnt/E/search-engine/enwiki-200k/index-v2   --lucene-index /mnt/E/search-engine/lucene-200k/index-ordered   --output data/lucene-shared-16 --threaded --workers 1 16   --cpus 0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15
```

On the test i7-13700KF, logical CPUs 0–15 are both SMT siblings on eight
physical P-cores, not sixteen physical cores. The runner pins each query thread
individually and records a thread-affinity snapshot before measurement. JVM
background threads may run on the process CPU mask. Sampled process RSS and
swap peaks (including preparation) are retained per trial in report.json.
The same request schedules, timing boundaries and digest checks apply as in
process-worker mode. The smoke test now covers both modes and needs the JNI
helper for its threaded Java cases.
