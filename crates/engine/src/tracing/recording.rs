//! Ordered in-memory recording. Persistence errors are returned to the caller.
use super::{DataId, Tracer};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashSet},
    fmt::Debug,
    io,
    sync::{Arc, Mutex, MutexGuard},
    time::Instant,
};

/// Profile records stage spans; Trace omits batch payloads; Full is replayable.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RecordingLevel {
    Profile,
    Trace,
    #[default]
    Full,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Record {
    pub sequence: u64,
    pub context: u64,
    pub timestamp_ns: u64,
    pub thread_id: String,
    pub thread_name: Option<String>,
    #[serde(flatten)]
    pub kind: RecordKind,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RecordKind {
    Open {
        parent: Option<u64>,
        name: String,
    },
    Close,
    Diagnostic {
        message: String,
    },
    Attribute {
        name: String,
        value: String,
    },
    Structured {
        value: Value,
    },
    Capture {
        namespace: String,
        key: String,
        value: Value,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Recording {
    pub version: u32,
    pub level: RecordingLevel,
    pub records: Vec<Record>,
    pub dropped_records: u64,
    pub serialization_failures: u64,
    pub failures: Vec<String>,
    pub open_contexts: Vec<u64>,
}

impl Recording {
    /// Completeness of the recorded history, not query success. A cancelled or
    /// failed query can have a complete trace that explicitly records its end.
    pub fn is_complete(&self) -> bool {
        self.dropped_records == 0
            && self.serialization_failures == 0
            && self.failures.is_empty()
            && self.open_contexts.is_empty()
    }

    pub fn is_replayable(&self) -> bool {
        self.level == RecordingLevel::Full && self.is_complete()
    }

    pub fn write_json(&self, writer: impl io::Write) -> io::Result<()> {
        serde_json::to_writer_pretty(writer, self).map_err(io::Error::other)
    }
}

struct State {
    started: Instant,
    level: RecordingLevel,
    records: Vec<Record>,
    sequence: u64,
    next_context: u64,
    open: BTreeSet<u64>,
    captures: HashSet<(String, String)>,
    limit: usize,
    dropped: u64,
    serialization_failures: u64,
    failures: Vec<String>,
}

impl State {
    fn append(&mut self, context: u64, kind: RecordKind) -> bool {
        let sequence = self.sequence;
        self.sequence += 1;

        if self.records.len() >= self.limit {
            self.dropped += 1;
            return false;
        }
        self.records.push(Record {
            sequence,
            context,
            timestamp_ns: self.started.elapsed().as_nanos().min(u64::MAX as u128) as u64,
            thread_id: format!("{:?}", std::thread::current().id()),
            thread_name: std::thread::current().name().map(str::to_owned),
            kind,
        });
        true
    }

    fn snapshot(&self) -> Recording {
        Recording {
            version: 2,
            level: self.level,
            records: self.records.clone(),
            dropped_records: self.dropped,
            serialization_failures: self.serialization_failures,
            failures: self.failures.clone(),
            open_contexts: self.open.iter().copied().collect(),
        }
    }
}

/// Explicit contexts sharing one globally ordered sink. IDs are local to this
/// recording; forks and spans never reuse identities. No clock is needed for
/// causal order. Use one root per session, or fork it for concurrent queries.
pub struct RecordingTracer {
    state: Arc<Mutex<State>>,
    context: u64,
    level: RecordingLevel,
    active: bool,
}

impl Default for RecordingTracer {
    fn default() -> Self {
        Self::new()
    }
}

impl RecordingTracer {
    pub fn new() -> Self {
        Self::with_record_limit(usize::MAX)
    }

    /// Once full, record loss is counted and the recording is incomplete.
    pub fn with_record_limit(limit: usize) -> Self {
        Self::with_options(RecordingLevel::Full, limit)
    }

    pub fn with_options(level: RecordingLevel, limit: usize) -> Self {
        let mut state = State {
            started: Instant::now(),
            level,
            records: Vec::new(),
            sequence: 0,
            next_context: 1,
            open: BTreeSet::from([0]),
            captures: HashSet::new(),
            limit,
            dropped: 0,
            serialization_failures: 0,
            failures: Vec::new(),
        };
        state.append(
            0,
            RecordKind::Open {
                parent: None,
                name: "session".into(),
            },
        );
        Self {
            state: Arc::new(Mutex::new(state)),
            context: 0,
            level,
            active: true,
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|error| {
            let mut state = error.into_inner();
            if state.failures.is_empty() {
                state.failures.push("recording mutex was poisoned".into());
            }
            state
        })
    }

    pub fn snapshot(&self) -> Recording {
        self.state().snapshot()
    }

    /// Close this context and snapshot the sink. Drop executors and child
    /// contexts first; any surviving context makes this snapshot incomplete.
    pub fn finish(self) -> Recording {
        let sink = self.state.clone();
        drop(self);
        let state = sink.lock().unwrap_or_else(|e| e.into_inner());
        state.snapshot()
    }

    fn child(&self, name: &str) -> Self {
        if !self.active
            || (self.level == RecordingLevel::Profile && matches!(name, "cursor" | "branch"))
        {
            return Self {
                state: self.state.clone(),
                context: self.context,
                level: self.level,
                active: false,
            };
        }

        let mut state = self.state();
        let context = state.next_context;
        state.next_context += 1;
        state.open.insert(context);
        state.append(
            context,
            RecordKind::Open {
                parent: Some(self.context),
                name: name.into(),
            },
        );
        Self {
            state: self.state.clone(),
            context,
            level: self.level,
            active: true,
        }
    }

    fn serialize<D: Serialize>(&self, value: D) -> Option<Value> {
        match serde_json::to_value(value) {
            Ok(value) => Some(value),
            Err(error) => {
                let mut state = self.state();
                state.serialization_failures += 1;

                if state.failures.len() < 16 {
                    state.failures.push(error.to_string());
                }
                None
            }
        }
    }
}

impl Drop for RecordingTracer {
    fn drop(&mut self) {
        if !self.active {
            return;
        }

        let mut state = self.state();
        state.open.remove(&self.context);
        state.append(self.context, RecordKind::Close);
    }
}

impl Tracer for RecordingTracer {
    fn enabled(&self) -> bool {
        self.active && self.level != RecordingLevel::Profile
    }

    fn buffers_enabled(&self) -> bool {
        self.active && self.level == RecordingLevel::Full
    }

    fn fork(&self) -> Self {
        self.child("branch")
    }

    fn span(&self, name: &'static str) -> Self {
        self.child(name)
    }

    fn event<F: FnOnce() -> D, D: Debug>(&self, make: F) {
        if !self.enabled() {
            return;
        }

        let message = format!("{:?}", make());
        self.state()
            .append(self.context, RecordKind::Diagnostic { message });
    }

    fn record<F: FnOnce() -> D, D: Debug + Serialize>(&self, make: F) {
        if !self.enabled() {
            return;
        }

        if let Some(mut value) = self.serialize(make()) {
            if self.level == RecordingLevel::Trace {
                omit_buffers(&mut value);
            }
            self.state()
                .append(self.context, RecordKind::Structured { value });
        }
    }

    fn set_span_attr<F: FnOnce() -> D, D: Debug>(&self, name: &'static str, make: F) {
        if !self.enabled() {
            return;
        }

        let value = format!("{:?}", make());
        self.state().append(
            self.context,
            RecordKind::Attribute {
                name: name.into(),
                value,
            },
        );
    }

    fn capture<F: FnOnce() -> D, D: Serialize>(&self, id: DataId<'_>, make: F) {
        if !self.active || self.level != RecordingLevel::Full {
            return;
        }

        let key = (id.namespace.to_owned(), id.key.to_owned());
        if self.state().captures.contains(&key) {
            return;
        }

        // Run user serialization outside the mutex. Concurrent duplicate calls
        // may both serialize, but only one successful capture is committed.
        if let Some(value) = self.serialize(make()) {
            let mut state = self.state();
            if state.captures.contains(&key) {
                return;
            }

            if state.append(
                self.context,
                RecordKind::Capture {
                    namespace: key.0.clone(),
                    key: key.1.clone(),
                    value,
                },
            ) {
                state.captures.insert(key);
            }
        }
    }
}

// Trace retains control-flow events, but not complete input/output buffers.
// Full remains lossless. Omission is explicit and never claims replayability.
fn omit_buffers(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            for key in ["before", "after"] {
                if let Some(Value::Array(buffer)) = fields.get(key) {
                    let len = buffer.len();
                    fields.remove(key);
                    fields.insert("buffer_len".into(), len.into());
                    fields.insert("payload_omitted".into(), true.into());
                }
            }

            for value in fields.values_mut() {
                omit_buffers(value);
            }
        }
        Value::Array(values) => {
            for value in values {
                omit_buffers(value);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn levels_preserve_spans_and_make_payload_omission_explicit() {
        let profile = RecordingTracer::with_options(RecordingLevel::Profile, 100);
        profile.record(|| -> () { panic!("profile evaluated payload") });
        profile.capture(
            DataId {
                namespace: "test",
                key: "1",
            },
            || -> () { panic!("profile evaluated capture") },
        );
        drop(profile.span("execute"));
        drop(profile.span("cursor"));
        let recording = profile.finish();
        assert!(recording.is_complete());
        assert!(!recording.is_replayable());
        assert_eq!(recording.records.len(), 4);

        for level in [RecordingLevel::Trace, RecordingLevel::Full] {
            let tracer = RecordingTracer::with_options(level, 100);
            tracer.record(|| serde_json::json!({"reply": {"after": [1, u64::MAX], "count": 1}, "before": "keep"}));
            let recording = tracer.finish();
            assert!(recording.is_complete());
            assert_eq!(recording.is_replayable(), level == RecordingLevel::Full);
            let RecordKind::Structured { value } = &recording.records[1].kind else {
                panic!()
            };
            assert_eq!(value["before"], "keep");
            assert_eq!(value["reply"]["count"], 1);

            if level == RecordingLevel::Trace {
                assert!(value["reply"].get("after").is_none());
                assert_eq!(value["reply"]["buffer_len"], 2);
                assert_eq!(value["reply"]["payload_omitted"], true);
            } else {
                assert_eq!(value["reply"]["after"][1], u64::MAX);
            }
        }
    }

    #[test]
    fn ordered_contexts_captures_and_json_roundtrip() {
        let root = RecordingTracer::new();
        let a = root.fork();
        let b = root.fork();
        let first = std::thread::spawn(move || {
            for n in 0..20 {
                a.record(|| ("a", n));
            }
        });
        let second = std::thread::spawn(move || {
            for n in 0..20 {
                b.record(|| ("b", n));
            }
        });
        first.join().unwrap();
        second.join().unwrap();
        let id = DataId {
            namespace: "block",
            key: "snapshot-1/list-1/0",
        };
        root.capture(id, || [0u64, u64::MAX]);
        root.capture(id, || -> [u64; 0] { panic!("duplicate capture evaluated") });
        let result = root.finish();
        assert!(result.is_complete());
        assert!(
            result
                .records
                .windows(2)
                .all(|pair| pair[0].timestamp_ns <= pair[1].timestamp_ns)
        );
        assert_eq!(
            result
                .records
                .iter()
                .map(|r| &r.thread_id)
                .collect::<HashSet<_>>()
                .len(),
            3
        );
        assert!(
            result
                .records
                .iter()
                .enumerate()
                .all(|(n, r)| r.sequence == n as u64)
        );
        assert_eq!(
            result
                .records
                .iter()
                .filter(|r| matches!(r.kind, RecordKind::Structured { .. }))
                .count(),
            40
        );
        assert_eq!(
            result
                .records
                .iter()
                .filter(|r| matches!(r.kind, RecordKind::Capture { .. }))
                .count(),
            1
        );
        let mut json = Vec::new();
        result.write_json(&mut json).unwrap();
        let read: Recording = serde_json::from_slice(&json).unwrap();
        assert!(read.is_complete());
        assert_eq!(read.records.len(), result.records.len());
    }

    #[test]
    fn incomplete_sessions_are_explicit() {
        let root = RecordingTracer::with_record_limit(1);
        root.record(|| "lost");
        let result = root.finish();
        assert!(!result.is_complete());
        assert_eq!(result.dropped_records, 2);
        let root = RecordingTracer::new();
        let child = root.fork();
        let result = root.finish();
        assert!(!result.is_complete());
        assert_eq!(result.open_contexts.len(), 1);
        drop(child);
    }

    #[test]
    fn serialization_failures_and_noop_laziness() {
        #[derive(Debug)]
        struct Bad;
        impl Serialize for Bad {
            fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
                Err(serde::ser::Error::custom("cannot capture"))
            }
        }

        let root = RecordingTracer::new();
        root.record(|| Bad);
        root.capture(
            DataId {
                namespace: "bad",
                key: "0",
            },
            || Bad,
        );
        let result = root.finish();
        assert!(!result.is_complete());
        assert_eq!(result.serialization_failures, 2);
        let noop = crate::tracing::NoopTracer;
        assert!(!noop.enabled());
        noop.record(|| -> u64 { panic!("disabled trace evaluated") });
        noop.capture(
            DataId {
                namespace: "bad",
                key: "0",
            },
            || -> u64 { panic!("disabled capture evaluated") },
        );
    }
}
