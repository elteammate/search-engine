# Query language and execution

Status: a working first implementation for DocId-only posting lists. This pipeline
powers the query workbench at `/`; the original ranked search remains at `/search`.

## Language

Rhai evaluates ordinary variables, functions, expressions, and control flow to
construct immutable query nodes. It performs no index lookup or posting I/O.
The final script value must be a `Query`:

```rust
let title = load(TITLE, "astronomy", NONE);
let content = load(CONTENT, "cosmology", NONE);
(title | content).limit(100)
```

| Expression | Meaning |
| --- | --- |
| `load(field, term, properties)` | Request a posting list in a document-field namespace |
| `a & b` | Intersect document IDs |
| `a \| b` | Union document IDs, removing duplicates |
| `a.and_not(b)`, `a - b`, `a & !b` | Documents matching a but not b |
| `q.limit(n)` | Return at most `n` documents; allowed only at the root |
| `empty()` | Empty result |

`TITLE` and `CONTENT` are string constants `"title"` and `"content"`. A catalog
registers field names explicitly; additional names can be supplied as strings.
Fields are distinct indexes, so identical terms in title and content do not
alias. No field is automatically registered. `load` analyzes exactly one Unicode
word using the same analyzer as text indexing: NFKC, full Unicode case folding,
NFKC, then UAX #29 word boundaries. Zero or multiple words are an error; compose
separate loads explicitly. Accents, stopwords and repetitions are retained; there
is no stemming. Missing terms are empty; unknown fields are planning errors.

An exclusion `!b` can only be combined with a positive query using `&` (or negated
again). Standalone NOT and unions with a negative operand are rejected; there is
no implicit corpus-wide complement scan. Rhai uses `!`, not `~`. Difference is
at document level: it removes the entire document, not individual occurrences.

Document IDs are always returned. The nonnegative integer property mask selects
additional posting data. `NONE` is 0, `FREQUENCY` is 1, and `POSITIONS` is 2; flags
compose with bitwise `|`. Only `NONE` is supported by today's storage and executor.
Every nonzero mask, including unknown bits, is rejected during planning. Frequency
and positions would describe occurrences of the term in the selected field, not
stored document text.

Queries use `&` and `|`, not short-circuit boolean `&&` and `||`. Parentheses are
recommended when mixing operators. Reusable functions can construct queries:

```rust
fn title_or_content(word) {
    load(TITLE, word, NONE) | load(CONTENT, word, NONE)
}
(title_or_content("rust") & load(CONTENT, "search", NONE)).limit(20)
```

Limits must be nonnegative and fit `usize`; zero returns nothing. Results are
strictly ascending DocIds, without relevance ranking. A limit returns the first
IDs in that order. Nested limits are rejected because the current `Limit` cursor
counts consumption but not documents skipped by seeks. The executor exposes only
reads, so its root limit cannot be bypassed with a seek.

## Building a DAG

`query::language::evaluate` returns a `QueryDag`. Rust callers can also construct
one with `QueryDraft::load`, `Query::and`, `Query::or`, `Query::and_not`, `Query::limit`, and
`Query::finish`. Handles share an append-only draft; combining separate drafts is
an error. Cloning a handle does not clone a cursor or a document step.

The draft interns equal nodes in an arena. Children precede parents and node IDs
are local to the DAG. This prevents cycles and shares both reused variables and
identical loads. `finish` makes a frozen snapshot. Only nodes reachable from the
returned root are planned; unused script values are not executed.

The language uses Rhai's custom Rust types and native function/operator
registration. It does not introduce a separate parser. Scripts cannot import
modules. Script size, operations, collection sizes, and call/expression depths
are bounded. Drafts allow at most 4096 distinct nodes and depth 128. These are
initial implementation limits, not part of query algebra semantics.

## Planning

`query::plan::Catalog` borrows a separate inverted index per field.
[`engine::corpus::Corpus`](engine-foundation.md) opens the `title-N.bin` and
`content-N.bin` shards once. Its `run` method resolves the referenced terms,
registers both fields and any prepared complements, then plans and executes
the query. Low-level callers can still construct a catalog directly.

`plan(&dag, &catalog)` produces a bound `Plan` using directory metadata only. It:

1. Validates all reachable loads and root-only limit placement, even in branches
   that will later be simplified away.
2. Resolves loads to borrowed posting sources and maps missing/zero-length lists
   to `Empty`.
3. Canonicalizes document-level AND/OR by flattening, exact structural sorting,
   deduplication and interning. Ordering is independent of source encounter order.
   It applies empty identities, idempotence, subset absorption, `X AND_NOT X`,
   required-negative contradictions and `(A AND_NOT B) AND_NOT C = A AND_NOT (B OR C)`.
   Original reachable fields, property masks and limits are validated before folds.
4. Estimates AND size with `min`, OR size with saturating addition, difference
   size with its positive side, and limit size with `min(input, limit)`.
   These are upper bounds, not selectivity statistics.
5. Orders flattened conjunction operands by estimated cardinality and builds a
   balanced physical tree, preserving bounded traversal depth. Binary AND chooses
   its smaller candidate side. Difference always keeps its positive driver.

No distributive DNF/CNF expansion or positional rewrites are performed. The
normalized DAG is included in the `query_normalized` planner trace event; later
logical IDs refer to that DAG. The trace schema is version 2.

The plan borrows sources, keeping the selected indexes alive and preventing their
replacement through these borrowed index values. It cannot be rebound to a
different catalog accidentally. `Plan::explain()` lists reachable physical nodes,
estimates, and chosen strategies without opening cursors.

For DocId execution, LeftFirst and RightFirst use bounded candidate batches and
`advance_batch` probes (`BatchedAnd`). Generic non-Clone step intersections keep
the scalar `And` implementation. Disk sources opened from v4 files use shared RAM block maxima to skip directly to a candidate
block. Cursor positions and buffers remain private to each execution branch.

`AndNot` reuses bounded positive batches and monotonic negative probes. Negative
`NotFound` preserves the positive candidate; negative EOF passes through the rest
of the positives. Rejected positives are consumed once, without recursive calls.
A small or empty result can still require linear work in the input postings.

There is no codec cost model or relevance ranking in this pipeline. The planner
rejects DAGs whose expansion would require more than 16384 cursor instances.
The separate classic `Index::search` API still provides its original ranking.

## Explicit common-term complements

`Catalog::prepare_complements(live_docs, terms, ComplementOptions)` optionally
prepares selected common-term inverses. It performs work only when explicitly
called; queries never populate the cache automatically. `live_docs` must be a
strictly sorted, unique list of actual live IDs, including sparse/deleted-ID
handling. Configuring this snapshot also filters every query to its live universe,
including before a root limit. A cached `A AND_NOT term` becomes an intersection
with that term's prepared complement. Ordinary difference remains the fallback.

Defaults: 90% document frequency, 32 selected terms, and 16 MiB of retained DocId
arrays including the universe. Preparation has explicit work/time/cancellation
bounds. The byte cap is a payload cap, not an RSS guarantee. The source indexes
and catalog are immutably borrowed while a plan exists; replacing a catalog field
invalidates the entire cache. Prepare again with a new live universe after updates.
Failed preparation preserves the previous snapshot. No complement files are
created by this API. See [measurements and tradeoffs](and-not-benchmark.md).

## Execution

Executions default to a 30-second cooperative deadline, 100 million requested
cursor-edge document/probe slots, and a 4096-slot leaf quantum per poll.
`execute_with_options` / `execute_traced_with_options` accept `ExecutionOptions`,
including a shared atomic cancellation flag. Rejection loops yield and check the
shared budget through child edges; this covers work even when no results emerge.
Cancellation or exceeded bounds return an error, not exhaustion. These are
cooperative bounds, not preemption of an individual storage operation or syscall.


`query::execute::execute(&plan)` constructs an `Executor`. Construction opens
independent cursor traversals but performs no posting reads. `next()` and
`next_batch(&mut [Option<DocId>])` drive the existing cursor operators. A batch
writes only its returned prefix; zero means exhaustion for nonempty output.
An empty buffer is a no-op. Short batches may retain a pending read, which the
next read resumes. I/O failures propagate as errors; discard the batch on error.

A shared DAG node gets a distinct cursor for each consumer. Sharing mutable
cursor state would make one branch consume another branch's input. Repeated
executions of the same plan also have independent state. Sharing computation via
materialization can be a later planning decision.

Run and poll disk-backed executors on the Monoio runtime that owns their sources.
They do not require `Send`. Rhai executes only during DAG construction, never in
the per-document path.

## Running the prototype

```sh
cargo run -p engine --example query_index -- /tmp/query-demo
# Or supply your own script over the same demo posting lists:
cargo run -p engine --example query_index -- /tmp/query-demo-custom my-query.rhai
```

The directory must not already exist. The example creates two field files, opens
them, evaluates/plans the query, prints the plan, and streams DocIds. The default
script is `crates/engine/examples/query.rhai`; it returns `3`, `5`, and `9`.

## Tracing and reconstruction

The untraced APIs still use `NoopTracer`. To record a run, pass the same explicit
tracer to each stage:

```rust
let trace = engine::tracing::RecordingTracer::new();
let query = engine::query::language::evaluate_traced(script, &trace)?;
let plan = engine::query::plan::plan_traced(&query, &catalog, &trace)?;
{
    let mut executor = engine::query::execute::execute_traced(&plan, &trace);
    let mut out = [None; 64];
    loop {
        let count = executor.next_batch(&mut out).await?;
        if count == 0 { break; }
        // Consume out[..count] here.
    }
} // Close cursor contexts before finishing the recording.
let recording = trace.finish();
assert!(recording.is_complete());
recording.write_json(output_file)?;
```

The `query_index` example records by default and writes `trace.json` in its new
output directory, including failures during script evaluation or planning. Its
exit status also reports incomplete recordings or persistence failures.

The session format (version 2) and query-event schema (version 2) are versioned
independently. Each record has a globally ordered sequence number, monotonic
nanoseconds since session start, the recording thread ID/name, and an explicit
context ID. Context-open records link parents and children. IDs are
never derived from memory addresses. Cursor IDs, poll IDs and request IDs are
local to their execution context; multiple executions may share the same sink.

Planner tracing is deliberately small: original script and logical DAG,
resolution metadata (including missing terms and list/block counts), memo reuse,
simplifications, physical nodes, estimates, selected strategies, final plan, or
failure. It performs no extra index reads or traversals.

Full executor tracing records:

- The physical plan and a unique instance/parent/edge for every execution cursor.
  Two consumers of one DAG node are distinct instances.
- Every cursor-boundary poll and return, including seek targets, exact DocIds,
  `Found`/`NotFound`/`End`, `Pending`, and errors (kind, OS code, message).
- Complete before/after batch buffers and their returned counts. This includes
  stale tail slots and partial writes on errors; batch overrides remain intact.
- Forwarded wake callbacks linked to the poll that supplied the waker. A retained
  waker can wake after its request or cursor has been dropped.
- Caller request starts, polls, completions, abandonment, and cursor/executor
  teardown. Dropping a Pending future abandons the caller request but does not
  cancel the underlying cursor operation. Drops also identify panic unwinding.

These events are sufficient to reconstruct execution **at the cursor protocol
boundary**. The source-independent replay inputs are the leaf cursor replies,
not a later lookup in a possibly changed index. Recreate the physical graph,
assign independent transcripts to its leaf instances, drive the recorded caller
requests/polls, and deliver recorded wake callbacks in causal order. Internal
operator results can then be checked against the trace. An integration test
rebuilds an execution from a JSON-roundtripped recording after discarding the
original sources and compares the entire execution-event sequence.

This does not reconstruct filesystem syscalls, block-cache behavior, kernel
scheduling, or reproduce timing exactly. Recorded monotonic timestamps support
profiling and timeline visualization, including instrumentation overhead. Unread posting data is not captured. I/O errors
retain their observable kind/code/message, not arbitrary concrete Rust error
objects. There is no public replay UI or replay engine yet; the event schema and
reconstruction test establish the necessary query-level record.

`Tracer::record` is the structured event interface; its compatibility default
uses diagnostic events. Reconstruction requires a tracer that overrides it to
serialize the payload, such as `RecordingTracer`. Existing `event` and span
attributes remain arbitrary Debug diagnostics; `capture` supports deduplicated,
structured immutable snapshots. Disabled tracing never evaluates their payload
closures and does not install cursor/waker wrappers.

`RecordingTracer::finish()` closes its own context, then snapshots the session.
Drop executors and child contexts first. `is_complete()` is false if contexts
remain open, serialization failed, or records were dropped. It describes history
completeness, not query success: an explicitly failed or abandoned query can
have a complete trace. `with_record_limit(n)` bounds stored record count and
reports overflow rather than silently truncating. The default retains the full
recording in RAM; full batch snapshots can make it large. JSON write failures
are returned to the caller. A runtime may retain a waker until outstanding I/O
is released; finish after that if a closed session is required.

## Recording levels and browser workbench

`RecordingTracer::with_options(level, record_limit)` selects:

- `Profile`: language, planning, and execution stage spans. Structured payload
  closures are skipped and cursor/waker wrappers are disabled.
- `Trace`: planner and cursor control-flow events, including seeks, scalar
  replies, pending polls, and wakes. Batch buffers are replaced by explicit
  `payload_omitted` and `buffer_len` fields; immutable captures are skipped.
  Buffer snapshots are currently constructed before omission, so this primarily
  reduces stored data, rather than all instrumentation overhead.
- `Full` (the default): all structured payloads, including exact batch buffers.

`is_complete()` checks loss and context closure at any level. `is_replayable()`
additionally requires Full. A complete Profile or Trace recording is intentionally
insufficient for source-independent reconstruction.

The web workbench shows the physical DAG even in Profile mode, using a separate
plan snapshot. It supports node inspection, results, cursor and actual-thread
lanes, event filtering, and raw JSON download. Node poll times are inclusive:
nested operations overlap, so their durations must not be summed as CPU time.
The browser preserves 64-bit IDs; exports use the original serialized recording.

The server opens persisted posting lists on a dedicated Monoio thread when given
an index directory. JSONL input retains the original RAM mode and classic ranked
search. Completed runs stay in a bounded server cache; results, events, timelines,
and posting observations are fetched by page. Payload details and exports are
separate requests. There is no trace
replay control in the browser yet. See the README for run and resource limits.

## Extending it

Add a logical node and a language registration, define its validation/estimation
and physical form, then instantiate its cursor in the executor. Property masks
remain runtime requests: supporting richer masks requires explicit step-shape
validation and typed physical/execution variants. The existing Rust `DocStep`,
`Union`, and `Intersect` traits continue to govern the concrete cursor types.

Rhai references: [custom types](https://rhai.rs/book/rust/custom-types.html),
[operator registration](https://rhai.rs/book/rust/operators.html), and
[engine limits](https://rhai.rs/book/engine/options.html).

### Correlating execution in the workbench

The Execution view expands the physical DAG into the same pre-order cursor tree
that the executor instantiates. Shared subqueries appear once per consumer;
`cN` labels identify cursor instances, and the inspector retains the original
physical node ID. Profile shows the inferred layout without cursor events.
Trace and Full use per-instance statistics, event filters, and storage views.
Binary nodes have separate L/R input ports.

Plan and timeline are displayed together, with linked hover highlighting.
Focus execution hides the editor to give both views more room. Timeline hover
loads only that interval's request/reply; clicking pins semantic details and
provides the raw records. Full distinguishes consumed results, non-consuming
seek matches, missing targets (with the next available ID), exhaustion, and
unfinished target suffixes. Only completed buffer prefixes count as results.
Pending/error replies and aggregated intervals do not imply returned IDs, and
internal skipped IDs or final-query rejection reasons are not inferred.

## Analyzer compatibility and HDD storage

Text-derived corpus manifests now require version 5 and analyzer identity
`uax29-17-nfkc-18-casefold-16-v1`. Analyzer crate versions are pinned; changing
Unicode tables or analysis rules requires a new identity and a rebuild. Old
corpus manifests are rejected with an explicit rebuild message. The v4
posting-file writer accepts opaque keys. Callers supplying those keys must use
the shared analyzer for text search.

Indexing, classic query text, Rhai/Rust loads, the disk corpus builder and Lucene
term export share `engine::tokenizer`. Normalization occurs before segmentation;
ordinal word order/repetitions survive, while normalized byte offsets need not
match source offsets. Positional postings remain unsupported.

The web binary defaults to `/hdd/search-engine/index-unicode-v1`. Its build command
uses that same new-directory destination unless another is supplied. The sample
and full-corpus download/build scripts default to separate `/hdd/search-engine/`
paths. Keep binaries/build files on an executable SSD. Rebuild into a NEW directory;
never rewrite a legacy index in place. No full-corpus rebuild or service restart
is performed automatically.

## Auxiliary lists in web UI startup

The CLI parses the environment into `engine::corpus::AuxConfig`. On the query
worker, `Corpus::open` prepares selected lists once before the HTTP listener opens.
An example for a separately budgeted startup follows.

```sh
SEARCH_ADDR=127.0.0.1:3000 \
SEARCH_AUX_TERMS=content:the,content:of \
SEARCH_AUX_MEMORY_MIB=128 SEARCH_AUX_MIN_DF=0.5 \
SEARCH_AUX_TIMEOUT_SECS=120 SEARCH_AUX_MAX_WORK=100000000 \
./target/release/web-ui /hdd/search-engine/wikipedia-en-fr-unicode-v1/index
```

`SEARCH_AUX_TERMS` is unset by default (disabled); entries are explicit
`title:word` or `content:word`. At most 32 distinct analyzed terms are accepted.
The retained DocId payload budget defaults to 128 MiB and is limited to 1–1024 MiB;
it includes the actual live-ID universe. Preparation defaults to 120 seconds and
100 million probes/validation steps. Frequency defaults to 0.9; the combined
English/French example uses 0.5 because language-specific words cover a smaller
fraction of the combined corpus. No downloaded/index files are rewritten.

Startup fails clearly if the budget is insufficient, preparation errors, or no
requested term qualifies. If only some qualify, readiness reports the actual
prepared names and skipped count. `/api/playground` includes `auxiliary.enabled`,
`ready`, `requested`, `prepared`, `skipped`, `memory_limit_bytes`, `retained_bytes`
and `prepare_ms`; the UI displays the prepared-list count. The worker sends its
ready signal only after preparation completes, so the HTTP listener does not
advertise an unprepared corpus. Normal difference handles unprepared exclusions.

Immutable prepared arrays are shared across query-specific field catalogs using
one application snapshot ID. Applications must generate a fresh ID for any index
reload or live-document update. A mismatched ID is rejected. The engine keeps
its corpus fields and ID immutable for the lifetime of the snapshot. Lists are
memory-only and are rebuilt on explicit startup. Preparation logs go to stderr.
