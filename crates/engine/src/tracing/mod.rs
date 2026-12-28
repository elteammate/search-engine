//! Lazy, query-scoped tracing with optional data snapshots.
//!
//! A [`Tracer`] value is an explicit execution context. Events belong to that
//! context, so concurrent futures do not rely on a shared "current span" stack.
//! Implementations choose how to store, display, or discard the information.
//! [`RecordingTracer`] records a versioned, ordered JSON-compatible session.
//! Structured [`Tracer::record`] events are suitable for reconstruction;
//! diagnostic Debug strings are not a lossless serialization.
//!
//! [`Tracer::event`] and [`Tracer::set_span_attr`] accept arbitrary `Debug`
//! values. Use [`Tracer::capture`] for structured data that a future analysis or
//! replay tool might need. Debug output alone is not a lossless serialization.
//! A sufficiently detailed trace could support reconstruction, provided callers
//! capture every relevant input (including query/configuration, index metadata,
//! and accessed data) and record the operations and dependencies of interest.
//!
//! All payload closures are synchronous and lazy: an implementation may invoke
//! each closure at most once, or skip it entirely. Payloads may borrow local
//! data. Recorders must format or serialize them before returning; they must not
//! retain the closure or borrowed payload. Expensive work belongs *inside* the
//! closure so disabled tracing and duplicate captures can avoid it.
//!
//! Recording failures must not be silently presented as a complete trace.
//! Implementations that drop events or fail to capture data must expose that
//! incompleteness through their recording/session API. These methods do not
//! propagate recording errors into query execution.
//!
//! ```
//! use engine::tracing::{DataId, NoopTracer, Tracer};
//!
//! let trace = NoopTracer;
//! let query = trace.span("query");
//! query.set_span_attr("query", || "example search");
//! let [left, right] = query.fork_n::<2>();
//! let seek = left.span("advance");
//! seek.event(|| ("target", 42_u64, "block before", 3_u64));
//! let docs = vec![40_u64, 42, 47];
//! let id = DataId { namespace: "posting-block", key: "generation-7/list-9/block-3" };
//! seek.capture(id, || &docs);
//! seek.event(|| ("block used", id, "document offset", 1_u64));
//! drop(seek); // A recording implementation closes the span here.
//! drop(right);
//! ```

use std::fmt::Debug;

use serde::Serialize;

mod recording;
pub use recording::{Record, RecordKind, Recording, RecordingLevel, RecordingTracer};

/// Identity of immutable captured data within a recording session.
///
/// Both fields participate in identity. A block key should distinguish its
/// source/index generation, posting list, and block ordinal. Different contents
/// or representations must use different IDs. Do not use allocation addresses:
/// they can be reused, and they do not identify the underlying data.
///
/// The strings are borrowed only for the call. A recorder must copy them if it
/// stores the ID. This ID can also appear in events to link operations to data.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
pub struct DataId<'a> {
    pub namespace: &'a str,
    pub key: &'a str,
}

/// An explicit tracing context for a query, branch, or span.
///
/// Contexts use static dispatch: generic payload methods intentionally make this
/// trait unsuitable for `dyn Tracer`. Implementations typically share a sink
/// while carrying distinct context IDs. Shared methods allow nested operations
/// and independent concurrent branches; implementations provide any necessary
/// synchronization internally.
///
/// A recording context created by [`span`](Self::span) closes that span on
/// `Drop`, including normal early returns and cancellation that drops the
/// context. Closing denotes the end of its lifetime, not successful completion;
/// record success or failure explicitly as an event or attribute. Child contexts
/// must keep their sink alive independently of the parent context's lifetime.
/// A no-op implementation need not allocate IDs or implement `Drop`.
pub trait Tracer: Send + Sync + Sized {
    /// Whether instrumentation should wrap hot-path operations. Disabled
    /// tracers must also skip payload closures in the methods below.
    fn enabled(&self) -> bool {
        true
    }

    /// Whether batch events should include their buffers. Producers can avoid
    /// copying/serializing omitted payloads. Custom tracers default to full data.
    fn buffers_enabled(&self) -> bool {
        self.enabled()
    }

    /// Create an independent child branch linked to this context.
    ///
    /// A recorder assigns it a distinct identity. This is an ownership-producing
    /// operation, not a reference to shared implicit span state. Branching alone
    /// does not imply that either branch executes before the other.
    fn fork(&self) -> Self;

    /// Create independent child branches in array order.
    fn fork_n<const N: usize>(&self) -> [Self; N] {
        std::array::from_fn(|_| self.fork())
    }

    /// Begin a named child span and return its context.
    ///
    /// Keep the returned value alive for the operation's duration and pass it to
    /// nested operations. Recorders close this span when its context is dropped.
    /// This does not change the context associated with `self` or other tasks.
    #[must_use = "keep the returned context alive for the span's duration"]
    fn span(&self, name: &'static str) -> Self;

    /// Record an arbitrary diagnostic event in this context.
    ///
    /// No event enum or serialization schema is required. Tuples, structs, and
    /// borrowed values all work. Recorders attach context identity and preserve
    /// local event order; timestamps alone do not establish cross-branch causal
    /// order. Callers may include operation IDs to describe such dependencies.
    fn event<F, D>(&self, make: F)
    where
        F: FnOnce() -> D,
        D: Debug;

    /// An ordered, structured event. Recorders supporting reconstruction must
    /// serialize this payload losslessly before returning. The default keeps
    /// older diagnostic-only implementations compatible, but is not replayable.
    fn record<F, D>(&self, make: F)
    where
        F: FnOnce() -> D,
        D: Debug + Serialize,
    {
        self.event(make);
    }

    /// Set a named attribute on this context; later values replace earlier ones.
    ///
    /// Use events instead when the history of attribute changes matters.
    fn set_span_attr<F, D>(&self, name: &'static str, make: F)
    where
        F: FnOnce() -> D,
        D: Debug;

    /// Offer a structured snapshot of immutable data, identified by `id`.
    ///
    /// A recorder may skip `make` if capture is disabled or this ID has already
    /// been captured successfully anywhere in the session. Each access still
    /// needs an event if its occurrence matters: deduplicated data is not an
    /// access history. Concurrent recorders coordinate deduplication themselves.
    ///
    /// Call this at the storage boundary for cache hits as well as disk loads.
    /// Return the stored values or encoded bytes plus the metadata needed to
    /// interpret them. Borrowing a block's contents avoids cloning its handle;
    /// do not consume or advance the query's live iterator to obtain a snapshot.
    /// Serialization must finish before this call returns, although a recorder
    /// may buffer owned serialized output for later persistence.
    fn capture<F, D>(&self, id: DataId<'_>, make: F)
    where
        F: FnOnce() -> D,
        D: Serialize;
}

/// Tracing disabled: never evaluates payload closures or retains input data.
#[derive(Default, Debug)]
pub struct NoopTracer;

impl Tracer for NoopTracer {
    #[inline]
    fn enabled(&self) -> bool {
        false
    }

    #[inline]
    fn fork(&self) -> Self {
        Self
    }

    #[inline]
    fn span(&self, _: &'static str) -> Self {
        Self
    }

    #[inline]
    fn event<F, D>(&self, _: F)
    where
        F: FnOnce() -> D,
        D: Debug,
    {
    }

    #[inline]
    fn set_span_attr<F, D>(&self, _: &'static str, _: F)
    where
        F: FnOnce() -> D,
        D: Debug,
    {
    }

    #[inline]
    fn capture<F, D>(&self, _: DataId<'_>, _: F)
    where
        F: FnOnce() -> D,
        D: Serialize,
    {
    }
}
