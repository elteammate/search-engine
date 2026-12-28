//! Completed runs stay on the server. Page requests never execute a query again.
use super::RunResponse;
use engine::{
    corpus::Documents,
    tracing::{Record, RecordKind, RecordingLevel},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::Arc,
    time::{Duration, Instant},
};

const TTL: Duration = Duration::from_secs(30 * 60);
const MAX_RUNS: usize = 3;

// Accounting includes serialized data and a conservative multiplier for the
// recording and derived intervals. This is a retention budget, not an RSS cap.
const BUDGET: usize = 512 * 1024 * 1024;

// Timeline arrows and storage pages must agree about the valid prefix of a
// batch. A seek reports a position. Pending responses and stale slots do not.
fn observations(out: &Value, mut visit: impl FnMut(u64, &str)) -> u64 {
    if out["completion"]["status"] != "ready" {
        return 0;
    }

    let result = &out["completion"]["value"];
    let values = match out["operation"].as_str() {
        Some("next" | "advance") => std::slice::from_ref(result),
        Some("next_batch" | "advance_batch") => {
            let count = result.as_u64().unwrap_or(0);
            let Some(after) = out["after"].as_array() else {
                return count;
            };
            &after[..after.len().min(count as usize)]
        }
        _ => return 0,
    };

    let seek = matches!(out["operation"].as_str(), Some("advance" | "advance_batch"));

    for value in values {
        if seek {
            if let (Some(id), Some(kind @ ("found" | "not_found"))) =
                (value["doc"].as_u64(), value["result"].as_str())
            {
                visit(id, kind);
            }
        } else if let Some(id) = value.as_u64() {
            visit(id, "returned");
        }
    }
    0
}

fn flow_docs(out: &Value) -> (usize, Vec<Value>) {
    let mut count = 0;
    let mut docs = Vec::new();
    observations(out, |id, kind| {
        count += 1;
        if docs.len() < 8 {
            docs.push(json!({"id":id.to_string(),"kind":kind}));
        }
    });
    (count, docs)
}

#[derive(Default)]
pub struct Sessions {
    runs: VecDeque<(String, Instant, usize, Arc<Session>)>,
    next: u64,
}

impl Sessions {
    pub fn insert(&mut self, session: Session) -> Result<Value, String> {
        self.expire();
        let bytes = session.weight();

        if bytes > BUDGET {
            return Err(
                "Run exceeds the server retention budget; reduce the result cap or tracing level"
                    .into(),
            );
        }

        while self.runs.len() >= MAX_RUNS
            || self.runs.iter().map(|r| r.2).sum::<usize>() + bytes > BUDGET
        {
            self.runs.pop_front();
        }
        self.next += 1;
        let id = format!(
            "{:x}-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
            self.next
        );
        let summary = session.summary(&id);
        self.runs
            .push_back((id, Instant::now(), bytes, Arc::new(session)));
        Ok(summary)
    }

    fn expire(&mut self) {
        self.runs.retain(|r| r.1.elapsed() < TTL);
    }

    pub fn get(&mut self, id: &str) -> Option<Arc<Session>> {
        self.expire();
        self.runs.iter().find(|r| r.0 == id).map(|r| r.3.clone())
    }
}

#[derive(Default, Deserialize)]
pub struct PageRequest {
    #[serde(default)]
    pub page: usize,
    pub size: Option<usize>,
    #[serde(default)]
    pub q: String,
    pub physical: Option<usize>,
    pub cursor: Option<u64>,
    pub through: Option<u64>,
    #[serde(default)]
    pub execution_only: bool,
    pub start: Option<u64>,
    pub end: Option<u64>,
    pub pixels: Option<usize>,
    pub mode: Option<String>,
}

impl PageRequest {
    fn size(&self, default: usize, max: usize) -> Result<usize, String> {
        let size = self.size.unwrap_or(default);
        if size == 0 || size > max || self.q.len() > 256 {
            return Err(format!(
                "Page size must be 1–{max}; filter must be at most 256 bytes"
            ));
        }

        Ok(size)
    }
}

fn bounds(total: usize, requested: usize, size: usize) -> (usize, usize, usize) {
    let page = requested.min(total.saturating_sub(1) / size);
    let start = page * size;
    (page, start, (start + size).min(total))
}

fn paged(items: &[Value], req: &PageRequest, default: usize, max: usize) -> Result<Value, String> {
    let size = req.size(default, max)?;
    let (page, start, end) = bounds(items.len(), req.page, size);
    Ok(json!({"items": &items[start..end], "total": items.len(), "page": page, "size": size}))
}

#[derive(Serialize, Default)]
struct Counts {
    instances: u64,
    polls: u64,
    duration_ns: u64,
    pending: u64,
}

#[derive(Serialize, Default)]
struct Cursor {
    physical: usize,
    #[serde(skip)]
    parent: Option<u64>,
    #[serde(flatten)]
    counts: Counts,
}

fn event(record: &Record) -> &Value {
    match &record.kind {
        RecordKind::Structured { value } => value,
        _ => &Value::Null,
    }
}

pub struct Session {
    run: RunResponse,
    cursors: HashMap<u64, Cursor>,
    intervals: Vec<Value>,
    stages: Vec<Value>,
    stats: HashMap<usize, Counts>,
    events: Vec<usize>,
}

impl Session {
    pub fn new(run: RunResponse) -> Result<Self, String> {
        let mut session = Self {
            run,
            cursors: HashMap::new(),
            intervals: vec![],
            stages: vec![],
            stats: HashMap::new(),
            events: vec![],
        };

        let mut opened = HashMap::new();
        let mut polls = HashMap::new();
        let records = &session.run.recording.records;

        for (index, record) in records.iter().enumerate() {
            // RecordingTracer keeps a contiguous prefix even when truncated.
            let sequence = record.sequence;
            if sequence != index as u64 {
                return Err("Discontinuous trace sequence".into());
            }

            let time = record.timestamp_ns;
            let thread = record.thread_name.as_ref().unwrap_or(&record.thread_id);

            if let RecordKind::Open { name, .. } = &record.kind
                && matches!(name.as_str(), "language" | "plan" | "execute")
            {
                opened.insert(record.context, (record, name));
            }

            if matches!(record.kind, RecordKind::Close)
                && let Some((start, name)) = opened.remove(&record.context)
            {
                session
                    .stages
                    .push(json!({"start":start.timestamp_ns,"end":time,"label":name,
                    "thread":thread,"threadId":record.thread_id,"stage":true,
                    "sequence":sequence,"request_sequence":start.sequence}));
            }

            let RecordKind::Structured { value: e } = &record.kind else {
                continue;
            };
            session.events.push(index);
            let cursor = e["cursor"].as_u64().unwrap_or(0);
            let poll = e["poll"].as_u64().unwrap_or(0);

            match e["event"].as_str() {
                Some("cursor_created") => {
                    let physical = e["physical"].as_u64().unwrap_or(0) as usize;
                    session.stats.entry(physical).or_default().instances += 1;
                    session.cursors.insert(cursor, Cursor {
                        physical,
                        parent: e["parent"].as_u64(),
                        counts: Counts { instances: 1, ..Default::default() },
                    });
                }

                Some("cursor_poll") => {
                    polls.insert((cursor, poll), record);
                }

                Some("cursor_returned") => {
                    let Some(start) = polls.remove(&(cursor, poll)) else {
                        continue;
                    };

                    let pending = e["outcome"]["completion"]["status"] == "pending";

                    // Count each completed poll once per instance and per physical node.
                    let parent = if let Some(c) = session.cursors.get_mut(&cursor) {
                        for counts in [&mut c.counts, session.stats.get_mut(&c.physical).unwrap()] {
                            counts.polls += 1;
                            counts.duration_ns += time.saturating_sub(start.timestamp_ns);
                            counts.pending += u64::from(pending);
                        }
                        c.parent
                    } else {
                        None
                    };

                    // Match the parent's concrete invocation on this thread.
                    let parent_request = polls.iter().find_map(|(&(id, _), r)| {
                        (Some(id) == parent && r.thread_id == record.thread_id).then_some(r.sequence)
                    });
                    session.intervals.push(json!({
                        "start": start.timestamp_ns, "end": time, "cursor": cursor,
                        "thread": thread, "threadId": record.thread_id,
                        "label": event(start)["request"]["operation"],
                        "sequence": sequence, "request_sequence": start.sequence,
                        "parent_request": parent_request, "pending": pending
                    }));
                }

                Some("wake") => session.intervals.push(json!({
                    "start": time, "end": time, "cursor": cursor, "thread": thread,
                    "threadId": record.thread_id, "label": "wake", "sequence": sequence, "wake": true
                })),
                _ => {}
            }
        }

        if session.events.is_empty() {
            session.events = (0..records.len()).collect();
        }
        session.intervals.sort_by_key(|i| {
            (
                i["start"].as_u64().unwrap_or(0),
                i["end"].as_u64().unwrap_or(0),
            )
        });
        Ok(session)
    }

    fn weight(&self) -> usize {
        self.run.trace_json.len().saturating_mul(8)
            + self.run.query.results.capacity() * std::mem::size_of::<u64>()
    }

    fn execution_plan(&self) -> Value {
        let Some(plan) = &self.run.query.plan else {
            return Value::Null;
        };

        let original = serde_json::to_value(plan).unwrap();

        // Match executor instantiation order, including repeated DAG children.
        // Profile has no cursor events: this is the inferred instance layout.
        fn expand(
            original: &Value,
            physical: usize,
            nodes: &mut Vec<Value>,
            stats: &HashMap<u64, Cursor>,
        ) -> usize {
            let id = nodes.len();
            nodes.push(original["nodes"][physical].clone());
            nodes[id]["physical"] = json!(physical);
            nodes[id]["cursor"] = json!(id);
            nodes[id]["recorded"] = json!(stats.contains_key(&(id as u64)));
            nodes[id]["stats"] = json!(stats.get(&(id as u64)));

            for input in ["lhs", "rhs", "input"] {
                if let Some(child) = nodes[id]["operation"][input].as_u64() {
                    let instance = expand(original, child as usize, nodes, stats);
                    nodes[id]["operation"][input] = json!(instance);
                }
            }
            id
        }

        let mut nodes = Vec::new();
        let root = expand(&original, plan.root, &mut nodes, &self.cursors);
        json!({"root":root,"nodes":nodes})
    }

    pub fn summary(&self, id: &str) -> Value {
        let query = &self.run.query;
        let recording = &self.run.recording;
        let ms = |duration: Duration| duration.as_secs_f64() * 1000.0;
        json!({
            "id": id,
            "result_count": query.results.len(),
            "plan": query.plan,
            "execution_plan": self.execution_plan(),
            "plan_text": query.plan_text,
            "timings": {
                "queue_ms": ms(self.run.queued),
                "build_ms": ms(query.timings.build),
                "plan_ms": ms(query.timings.plan),
                "execute_ms": ms(query.timings.execute),
                "total_ms": ms(self.run.elapsed),
            },
            "error": query.error,
            "truncated": query.truncated,
            "trace_complete": recording.is_complete(),
            "replayable": recording.is_replayable(),
            "recording": {
                "level": recording.level,
                "count": recording.records.len(),
                "last_sequence": recording.records.last().map(|r| r.sequence),
                "dropped_records": recording.dropped_records,
                "open_contexts": recording.open_contexts,
                "serialization_failures": recording.serialization_failures,
            },
            "stats": self.stats,
            "expires_in_seconds": TTL.as_secs(),
        })
    }

    pub fn record(&self, sequence: u64) -> Option<&Record> {
        self.run
            .recording
            .records
            .get(usize::try_from(sequence).ok()?)
    }

    pub fn export(&self) -> &str {
        &self.run.trace_json
    }

    /// Hydrate only the selected result page, outside the query worker. Title
    /// filtering is an explicit UI operation and may inspect all result rows.
    pub fn results_page(&self, documents: &Documents, req: &PageRequest) -> Result<Value, String> {
        let size = req.size(50, 200)?;
        let filter = req.q.to_lowercase();
        let filtered;
        let ids = if filter.is_empty() {
            self.run.query.results.as_slice()
        } else {
            filtered = self
                .run
                .query
                .results
                .iter()
                .copied()
                .try_fold(Vec::new(), |mut matches, id| {
                    if id.to_string().contains(&filter)
                        || documents.get(id)?.title.to_lowercase().contains(&filter)
                    {
                        matches.push(id);
                    }
                    Ok::<_, std::io::Error>(matches)
                })
                .map_err(|e| e.to_string())?;
            &filtered
        };

        let (page, start, end) = bounds(ids.len(), req.page, size);
        let rows = ids[start..end]
            .iter()
            .map(|&id| {
                let doc = documents.get(id)?;
                Ok(json!({
                    "id": id.to_string(),
                    "title": doc.title,
                    "url": doc.url,
                    "snippet": doc.text.chars().take(260).collect::<String>(),
                }))
            })
            .collect::<std::io::Result<Vec<_>>>()
            .map_err(|e| e.to_string())?;
        Ok(json!({"items":rows,"total":ids.len(),"page":page,"size":size}))
    }

    pub fn page(&self, view: &str, req: &PageRequest) -> Result<Value, String> {
        match view {
            "events" => {
                let size = req.size(70, 200)?;
                let filter = req.q.to_lowercase();
                let rows: Vec<_> = self
                    .events
                    .iter()
                    .map(|i| &self.run.recording.records[*i])
                    .filter(|r| {
                        let e = event(r);
                        let matches = req.physical.is_none_or(|physical| {
                            e["physical"].as_u64() == Some(physical as u64)
                                || e["cursor"]
                                    .as_u64()
                                    .and_then(|c| self.cursors.get(&c))
                                    .is_some_and(|c| c.physical == physical)
                        });
                        matches
                            && req.cursor.is_none_or(|c| e["cursor"].as_u64() == Some(c))
                            && (filter.is_empty()
                                || json!(r).to_string().to_lowercase().contains(&filter))
                    })
                    .collect();
                let (page, start, end) = bounds(rows.len(), req.page, size);
                let items:Vec<_>=rows[start..end].iter().map(|r| {
                    let kind = event(r)["event"].clone();
                    json!({"sequence":r.sequence,"context":r.context,"timestamp_ns":r.timestamp_ns,
                        "thread_id":r.thread_id,"thread_name":r.thread_name,
                        "event":if kind.is_string() { kind } else { json!(r)["kind"].clone() }})
                }).collect();
                Ok(json!({"items":items,"total":rows.len(),"page":page,"size":size}))
            }
            "timeline" => self.timeline(req),
            "storage" => self.storage(req),
            _ => Err("Unknown page view".into()),
        }
    }

    // A full-run layout and bounded, pixel-binned viewport. Payloads remain in
    // the recording; aggregate cells are explicitly marked, never sampled away.
    fn timeline(&self, req: &PageRequest) -> Result<Value, String> {
        let pixels = req.pixels.unwrap_or(800);
        if !(32..=2048).contains(&pixels) || req.start.zip(req.end).is_some_and(|(a, b)| a >= b) {
            return Err("Invalid timeline viewport".into());
        }

        let by_thread = match req.mode.as_deref().unwrap_or("cursor") {
            "thread" => true,
            "cursor" => false,
            _ => return Err("Invalid track mode".into()),
        };

        let intervals: Vec<_> = self
            .intervals
            .iter()
            .chain(
                self.stages
                    .iter()
                    .filter(|_| !req.execution_only || self.intervals.is_empty()),
            )
            .collect();
        let min = intervals
            .iter()
            .filter_map(|i| i["start"].as_u64())
            .min()
            .unwrap_or(0);
        let max = intervals
            .iter()
            .filter_map(|i| i["end"].as_u64())
            .max()
            .unwrap_or(min)
            .max(min.saturating_add(1));
        let start = req.start.unwrap_or(min).clamp(min, max - 1);
        let end = req.end.unwrap_or(max).clamp(start + 1, max);
        let lane = |item: &Value| {
            let thread = item["thread"].as_str().unwrap_or("unknown").to_owned();
            let thread_id = item["threadId"].as_str().unwrap_or("unknown").to_owned();
            let stage = item["stage"] == true;
            let cursor = item["cursor"].as_u64().unwrap_or(0);
            let label = item["label"].as_str().unwrap_or("stage");
            let key = (
                thread.clone(),
                thread_id.clone(),
                if by_thread || stage { 0 } else { 1 },
                if by_thread { 0 } else { cursor },
                if !by_thread && stage {
                    label.to_owned()
                } else {
                    String::new()
                },
            );
            let mut depth = 0;

            if by_thread && !stage {
                depth = 1;
                let mut id = cursor;
                let mut seen = std::collections::HashSet::new();

                while seen.insert(id) {
                    let Some(parent) = self.cursors.get(&id).and_then(|c| c.parent) else {
                        break;
                    };
                    depth += 1;
                    id = parent;
                }
            }

            let name = if by_thread {
                format!("{thread} · {thread_id}")
            } else if stage {
                format!("{thread} · {label}")
            } else {
                format!("{thread} · cursor #{cursor}")
            };
            (key, name, depth)
        };

        // Compute ordering from the whole run, not the visible time window.
        let mut tracks = BTreeMap::new();
        for item in &intervals {
            let (key, name, depth) = lane(item);
            let entry = tracks.entry(key).or_insert((name, depth));
            entry.1 = entry.1.max(depth);
        }

        let track_ids: BTreeMap<_, _> = tracks
            .keys()
            .cloned()
            .enumerate()
            .map(|(id, key)| (key, id))
            .collect();
        let tracks: Vec<_> = tracks
            .into_iter()
            .map(|(key, (name, depth))| json!({"id":track_ids[&key],"name":name,"depth":depth,"cursor":if !by_thread && key.2==1 {Some(key.3)} else {None}}))
            .collect();
        let mut cells: BTreeMap<_, Value> = BTreeMap::new();
        let mut visible = 0;

        for item in &intervals {
            let a = item["start"].as_u64().unwrap_or(0);
            let b = item["end"].as_u64().unwrap_or(a);

            if b < start || a > end {
                continue;
            }
            visible += 1;
            let (key, _, depth) = lane(item);
            let track = track_ids[&key];
            let bin = ((a.saturating_sub(start) as u128 * pixels as u128) / (end - start) as u128)
                .min(pixels as u128) as usize;
            let kind = if item["wake"] == true {
                2
            } else if item["pending"] == true {
                1
            } else {
                0
            };

            let entry = cells
                .entry((
                    track,
                    depth,
                    bin,
                    kind,
                    item["label"].as_str().unwrap_or("").to_owned(),
                ))
                .or_insert_with(|| {
                    let mut value = (*item).clone();
                    value["operation"] = item["label"].clone();
                    value["track"] = json!(track);
                    value["depth"] = json!(depth);
                    value["count"] = json!(0);
                    value
                });
            let count = entry["count"].as_u64().unwrap() + 1;
            entry["count"] = json!(count);
            entry["start"] = json!(entry["start"].as_u64().unwrap().min(a));
            entry["end"] = json!(entry["end"].as_u64().unwrap().max(b));

            if count > 1 {
                entry.as_object_mut().unwrap().remove("sequence");
                entry.as_object_mut().unwrap().remove("request_sequence");

                if entry["cursor"] != item["cursor"] {
                    entry.as_object_mut().unwrap().remove("cursor");
                }
                entry["label"] = json!(format!("{count} intervals — zoom in"));
            }
        }

        let items: Vec<_> = cells.into_values().collect();
        let mut flows = Vec::new();
        let mut flow_count = 0;
        let zoomed = (max - min) / (end - start) >= 4;

        if zoomed && self.run.recording.level == RecordingLevel::Full {
            let exact: HashMap<_, _> = items
                .iter()
                .filter(|i| i["count"] == 1)
                .filter_map(|i| Some((i["request_sequence"].as_u64()?, i)))
                .collect();
            for child in &items {
                if child["count"] != 1 {
                    continue;
                }

                let Some(parent) = child["parent_request"].as_u64().and_then(|s| exact.get(&s))
                else {
                    continue;
                };

                let time = child["end"].as_u64().unwrap_or(0);

                if time < start || time > end {
                    continue;
                }

                let Some(record) = child["sequence"].as_u64().and_then(|s| self.record(s)) else {
                    continue;
                };

                let (count, docs) = flow_docs(&event(record)["outcome"]);

                if count == 0 {
                    continue;
                }
                flow_count += 1;
                if flows.len() < (pixels / 8).min(160) {
                    flows.push(json!({"time":time,"start":child["start"],"end":child["end"],"from_track":child["track"],"from_depth":child["depth"],
                        "to_track":parent["track"],"to_depth":parent["depth"],"from":child["cursor"],"to":parent["cursor"],
                        "count":count,"docs":docs,"operation":child["operation"],"sequence":child["sequence"],
                        "request_sequence":child["request_sequence"]}));
                }
            }
        }

        // Never sample an apparently complete flow diagram. Reveal it once it fits.
        let flow_dense = flow_count > flows.len();
        if flow_dense {
            flows.clear();
        }

        Ok(
            json!({"items":items,"tracks":tracks,"total":intervals.len(),"visible":visible,
            "min":min,"max":max,"start":start,"end":end,"flows":flows,"flow_dense":flow_dense}),
        )
    }

    fn storage(&self, req: &PageRequest) -> Result<Value, String> {
        let size = req.size(200, 200)?;
        let physical = req.physical.ok_or("Select a Load node")?;
        let node = self
            .run
            .query
            .plan
            .as_ref()
            .and_then(|p| p.nodes.get(physical))
            .ok_or("Unknown node")?;
        let engine::query::trace::OperationSnapshot::Load { field, term } = &node.operation else {
            return Err("Select a Load node".into());
        };

        let through = req.through.unwrap_or(u64::MAX);
        let mut metadata = Value::Null;
        let mut docs = BTreeMap::<u64, (u64, u64)>::new();
        let mut omitted = 0u64;

        for r in self
            .run
            .recording
            .records
            .iter()
            .take_while(|r| r.sequence <= through)
        {
            let e = event(r);
            if e["event"] == "resolved" && e["field"] == *field && e["term"] == term.as_str() {
                metadata = e.clone();
            }

            let cursor = e["cursor"].as_u64().unwrap_or(u64::MAX);
            if e["event"] != "cursor_returned"
                || self
                    .cursors
                    .get(&cursor)
                    .is_none_or(|c| c.physical != physical)
                || req.cursor.is_some_and(|c| c != cursor)
            {
                continue;
            }
            omitted += observations(&e["outcome"], |id, _| {
                docs.entry(id).or_insert((r.sequence, cursor));
            });
        }

        let observed = docs.len();
        let items:Vec<_>=docs.into_iter().filter(|(id,_)|id.to_string().contains(&req.q)).map(|(id,(sequence,cursor))|json!({"id":id.to_string(),"sequence":sequence,"cursor":cursor})).collect();
        let mut result = paged(&items, req, size, 200)?;
        result["metadata"] = metadata.clone();
        result["observed"] = json!(observed);
        result["unseen"] = metadata["docs"]
            .as_u64()
            .map(|n| json!(n.saturating_sub(observed as u64).to_string()))
            .unwrap_or(Value::Null);
        result["omitted"] = json!(omitted);
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn run() -> RunResponse {
        let mut records = vec![
            json!({"sequence":0,"kind":"structured","value":{"event":"resolved","field":"title","term":"x","docs":3,"blocks":1}}),
            json!({"sequence":1,"kind":"structured","value":{"event":"cursor_created","cursor":0,"physical":0,"parent":null}}),
            json!({"sequence":2,"kind":"structured","value":{"event":"cursor_poll","cursor":0,"poll":1,"request":{"operation":"next_batch","before":[null,null,null]}}}),
            json!({"sequence":3,"kind":"structured","value":{"event":"cursor_returned","cursor":0,"poll":1,"outcome":{"operation":"next_batch","completion":{"status":"ready","value":2},"after":[1,u64::MAX,999]}}}),
        ];
        for (i, r) in records.iter_mut().enumerate() {
            r["timestamp_ns"] = json!(i * 10);
            r["context"] = json!(0);
            r["thread_id"] = json!("worker");
        }

        let recording: engine::tracing::Recording = serde_json::from_value(json!({
            "version":2,"level":"full","records":records,"dropped_records":0,
            "open_contexts":[],"serialization_failures":0,"failures":[]
        }))
        .unwrap();
        RunResponse {
            query: engine::corpus::QueryResult {
                results: (1..106).map(|id| engine::core::DocId::new(id).unwrap()).collect(),
                plan: Some(serde_json::from_value(json!({"root":0,"nodes":[{"operation":{"operator":"load","field":"title","term":"x"},"estimated_docs":3}]})).unwrap()),
                ..Default::default()
            },
            queued: Duration::ZERO,
            elapsed: Duration::ZERO,
            trace_json: serde_json::to_string(&recording).unwrap(),
            recording,
        }
    }

    #[test]
    fn docid_arrows_match_nested_invocations_and_are_zoom_gated() {
        let mut response = run();
        let events = vec![
            json!({"event":"cursor_created","cursor":0,"physical":0,"parent":null}),
            json!({"event":"cursor_created","cursor":1,"physical":0,"parent":0}),
            json!({"event":"cursor_poll","cursor":0,"poll":1,"request":{"operation":"next_batch"}}),
            json!({"event":"cursor_poll","cursor":1,"poll":1,"request":{"operation":"next_batch"}}),
            json!({"event":"cursor_returned","cursor":1,"poll":1,"outcome":{"operation":"next_batch","completion":{"status":"ready","value":2},"after":[1,u64::MAX,999]}}),
            json!({"event":"cursor_returned","cursor":0,"poll":1,"outcome":{"operation":"next_batch","completion":{"status":"ready","value":2},"after":[1,u64::MAX]}}),
            json!({"event":"wake","cursor":0}),
        ];
        let records: Vec<_> = events.into_iter().enumerate().map(|(i,e)|json!({"sequence":i,"timestamp_ns":if i==6 {1000} else {i*10},"kind":"structured","context":0,"thread_id":"worker","value":e})).collect();
        response.recording.records = serde_json::from_value(json!(records)).unwrap();
        let mut session = Session::new(response).unwrap();
        assert_eq!(session.cursors[&0].counts.duration_ns, 30);
        assert_eq!(session.cursors[&1].counts.duration_ns, 10);
        assert_eq!(
            session.summary("test")["stats"]["0"],
            json!({"instances":2,"polls":2,"duration_ns":40,"pending":0})
        );
        assert!(
            session.timeline(&PageRequest::default()).unwrap()["flows"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        let req = PageRequest {
            start: Some(20),
            end: Some(80),
            ..Default::default()
        };

        let data = session.timeline(&req).unwrap();
        let flows = data["flows"].as_array().unwrap();
        assert_eq!(flows.len(), 1);
        assert_eq!(flows[0]["from"], 1);
        assert_eq!(flows[0]["to"], 0);
        assert_eq!(flows[0]["count"], 2);
        assert_eq!(flows[0]["docs"][1]["id"], u64::MAX.to_string());
        assert_eq!(flows[0]["sequence"], 4);
        session.run.recording.level = RecordingLevel::Trace;
        assert!(
            session.timeline(&req).unwrap()["flows"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn incomplete_trace_keeps_only_the_contiguous_prefix() {
        let mut response = run();
        response.recording.dropped_records = 2;
        let session = Session::new(response).unwrap();
        assert_eq!(session.summary("test")["replayable"], false);
        assert_eq!(session.record(3).unwrap().sequence, 3);
        assert!(session.record(4).is_none());
        let mut broken = run();
        broken.recording.records[1].sequence = 5;
        assert!(Session::new(broken).is_err());
    }

    #[test]
    fn flow_payloads_ignore_pending_and_stale_slots() {
        assert_eq!(
            flow_docs(
                &json!({"operation":"next_batch","completion":{"status":"pending"},"after":[42]})
            )
            .0,
            0
        );
        assert_eq!(flow_docs(&json!({"operation":"next_batch","completion":{"status":"ready","value":10},"payload_omitted":true})).0,0);
        let (count, docs) = flow_docs(
            &json!({"operation":"advance_batch","completion":{"status":"ready","value":3},"after":[{"result":"found","doc":1},{"result":"not_found","doc":8},{"result":"end"},{"result":"found","doc":999}]}),
        );
        assert_eq!(count, 2);
        assert_eq!(docs[1]["kind"], "not_found");
    }

    #[test]
    fn execution_tree_duplicates_shared_nodes_in_cursor_creation_order() {
        let mut response = run();
        response.query.plan=Some(serde_json::from_value(json!({"root":3,"nodes":[
            {"operation":{"operator":"load","field":"title","term":"x"},"estimated_docs":3},
            {"operation":{"operator":"load","field":"title","term":"y"},"estimated_docs":3},
            {"operation":{"operator":"and","lhs":0,"rhs":1,"strategy":"LeftFirst"},"estimated_docs":3},
            {"operation":{"operator":"or","lhs":2,"rhs":0},"estimated_docs":6}
        ]})).unwrap());
        let mut session = Session::new(response).unwrap();
        session.cursors.clear();

        for (cursor, physical) in [3, 2, 0, 1, 0].into_iter().enumerate() {
            session.cursors.insert(
                cursor as u64,
                Cursor {
                    physical,
                    ..Default::default()
                },
            );
        }

        let tree = session.execution_plan();
        assert_eq!(tree["nodes"].as_array().unwrap().len(), 5);
        assert_eq!(tree["root"], 0);
        assert_eq!(tree["nodes"][0]["operation"]["rhs"], 4);
        assert_eq!(tree["nodes"][1]["operation"]["lhs"], 2);
        assert_eq!(tree["nodes"][2]["physical"], tree["nodes"][4]["physical"]);
        assert_ne!(tree["nodes"][2]["cursor"], tree["nodes"][4]["cursor"]);
        assert!(
            tree["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .all(|n| n["recorded"] == true)
        );
        session.cursors.clear();
        assert!(
            session.execution_plan()["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .all(|n| n["recorded"] == false)
        );
    }

    #[test]
    fn instance_filters_do_not_merge_sibling_cursor_observations() {
        let session = Session::new(run()).unwrap();
        let absent = PageRequest {
            cursor: Some(9),
            physical: Some(0),
            ..Default::default()
        };
        assert_eq!(session.page("storage", &absent).unwrap()["observed"], 0);
        assert_eq!(session.page("events", &absent).unwrap()["total"], 0);
        let present = PageRequest {
            cursor: Some(0),
            physical: Some(0),
            ..Default::default()
        };
        assert_eq!(session.page("storage", &present).unwrap()["observed"], 2);
    }

    fn documents(first: u32) -> Arc<Documents> {
        let mut index = engine::Index::default();
        for id in first..106 {
            index.insert(engine::Document {
                id,
                title: format!("Document {id}"),
                url: String::new(),
                text: String::new(),
                metadata: Default::default(),
            });
        }
        engine::corpus::Corpus::from_index(index)
            .unwrap()
            .documents()
    }

    #[test]
    fn summary_is_small_and_pages_are_stable_filtered_and_bounded() {
        let session = Session::new(run()).unwrap();
        let summary = session.summary("test");
        assert!(summary.get("results").is_none());
        assert!(summary.get("trace_json").is_none());
        assert!(summary["recording"].get("records").is_none());
        let page = session
            .results_page(
                &documents(1),
                &PageRequest {
                    page: usize::MAX,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(page["page"], 2);
        assert_eq!(page["items"].as_array().unwrap().len(), 5);
        assert_eq!(page["items"][0]["id"], "101");
        let filtered = session
            .results_page(
                &documents(1),
                &PageRequest {
                    q: "104".into(),
                    page: 9,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(filtered["total"], 1);
        assert_eq!(filtered["page"], 0);
        assert!(
            session
                .results_page(
                    &documents(1),
                    &PageRequest {
                        size: Some(1000),
                        ..Default::default()
                    }
                )
                .is_err()
        );
        assert!(
            session
                .results_page(
                    &documents(1),
                    &PageRequest {
                        size: Some(0),
                        ..Default::default()
                    }
                )
                .is_err()
        );
        let events = session.page("events", &Default::default()).unwrap();
        assert!(events["items"][3].get("value").is_none());
        assert_eq!(
            event(session.record(3).unwrap())["outcome"]["after"][1],
            u64::MAX
        );
        assert!(session.record(99).is_none());
    }

    #[test]
    fn result_pages_do_not_read_documents_outside_the_requested_page() {
        let session = Session::new(run()).unwrap();
        let docs = documents(101);
        let page = session
            .results_page(
                &docs,
                &PageRequest {
                    page: 2,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(page["total"], 105);
        assert_eq!(page["items"].as_array().unwrap().len(), 5);
        assert!(
            session
                .results_page(&docs, &PageRequest::default())
                .is_err()
        );
    }

    #[test]
    fn projections_preserve_counts_and_hide_future_and_stale_slots() {
        let session = Session::new(run()).unwrap();
        let request = PageRequest {
            physical: Some(0),
            ..Default::default()
        };

        let data = session.page("storage", &request).unwrap();
        assert_eq!(data["observed"], 2);
        assert_eq!(data["unseen"], "1");
        assert_eq!(data["items"][1]["id"], u64::MAX.to_string());
        let before = session
            .page(
                "storage",
                &PageRequest {
                    through: Some(2),
                    ..request
                },
            )
            .unwrap();
        assert_eq!(before["observed"], 0);
        let timeline = session.page("timeline", &Default::default()).unwrap();
        assert_eq!(timeline["total"], 1);
        assert!(timeline["items"][0].get("outcome").is_none());
        assert_eq!(timeline["items"][0]["request_sequence"], 2);
    }

    #[test]
    fn timeline_aggregation_preserves_operation_colors() {
        let mut session = Session::new(run()).unwrap();
        session.stages.clear();
        session.intervals = ["next", "next", "advance_batch"]
            .into_iter()
            .map(|op| {
                json!({
                    "start":1,"end":100,"cursor":0,"thread":"worker","threadId":"1",
                    "label":op,"sequence":3,"request_sequence":2
                })
            })
            .collect();
        let data = session.timeline(&PageRequest::default()).unwrap();
        let items = data["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        let reads = items.iter().find(|i| i["operation"] == "next").unwrap();
        assert_eq!(reads["count"], 2);
        assert!(reads.get("request_sequence").is_none());
        let seeks = items
            .iter()
            .find(|i| i["operation"] == "advance_batch")
            .unwrap();
        assert_eq!(seeks["count"], 1);
        assert_eq!(seeks["request_sequence"], 2);
    }

    #[test]
    fn timeline_covers_full_run_and_keeps_tracks_stable_across_viewports() {
        let mut session = Session::new(run()).unwrap();
        session.stages.clear();
        session.intervals = (0..10000u64).map(|n| json!({
            "start":n*10,"end":n*10+5,"cursor":0,"thread":if n%2==0 {"z-worker"} else {"a-worker"},
            "threadId":if n%2==0 {"2"} else {"1"},"label":"next","sequence":n,"request_sequence":n
        })).collect();
        let request = PageRequest {
            pixels: Some(32),
            mode: Some("thread".into()),
            ..Default::default()
        };

        let full = session.timeline(&request).unwrap();
        assert_eq!(full["total"], 10000);
        assert_eq!(full["min"], 0);
        assert_eq!(full["max"], 99995);
        assert!(full["items"].as_array().unwrap().len() <= 66);
        assert_eq!(
            full["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v["count"].as_u64().unwrap())
                .sum::<u64>(),
            10000
        );
        assert!(
            full["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|v| v.get("sequence").is_none())
        );
        assert_eq!(full["tracks"][0]["name"], "a-worker · 1");
        let zoom = session
            .timeline(&PageRequest {
                start: Some(99980),
                end: Some(99995),
                ..request
            })
            .unwrap();
        assert_eq!(zoom["tracks"], full["tracks"]);
        assert_eq!(zoom["visible"], 2);
        assert!(
            zoom["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|v| v["count"] == 1 && v.get("sequence").is_some())
        );
        session.intervals.push(json!({"start":0,"end":99995,"thread":"parent","threadId":"3","stage":true,"label":"execute","sequence":10001}));
        let overlap = session
            .timeline(&PageRequest {
                start: Some(50000),
                end: Some(50001),
                ..Default::default()
            })
            .unwrap();
        assert!(
            overlap["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["label"] == "execute")
        );
        assert!(
            session
                .timeline(&PageRequest {
                    start: Some(10),
                    end: Some(10),
                    ..Default::default()
                })
                .is_err()
        );
    }

    #[test]
    fn runs_are_evicted_and_expired_explicitly() {
        let mut store = Sessions::default();
        let first = store.insert(Session::new(run()).unwrap()).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        for _ in 0..MAX_RUNS {
            store.insert(Session::new(run()).unwrap()).unwrap();
        }
        assert!(store.get(&first).is_none());
        let last = store.runs.back_mut().unwrap();
        let id = last.0.clone();
        last.1 = Instant::now() - TTL;
        assert!(store.get(&id).is_none());
    }
}
