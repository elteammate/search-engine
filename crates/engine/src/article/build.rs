//! Resumable external construction. One bounded batch of raw articles per
//! worker, one sorted spill per range. Only a final manifest enables serving.
use super::{POSITION_CAP, Wiki, coordinate, date, format::*, invalid, merge};
use crate::{Document, Term, core::DocId, corpus::Documents};
use serde::Serialize;
use std::{
    collections::{HashMap, VecDeque},
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
    time::Instant,
};

#[derive(Clone, Debug)]
pub struct BuildOptions {
    pub workers: usize,
    pub run_mib: u64,
    /// Zero selects the whole input. Otherwise take a centered window of
    /// this many documents from each tenth, independent of query labels.
    pub sample_per_decile: u32,
    pub budget_gib: u64,
    pub reserve_gib: u64,
    pub runs_only: bool,
    /// Limit the number of *new* runs, e.g. to test recovery.
    pub stop_after: Option<usize>,
    /// Limit the number of *new* merge segments, for scheduled pauses.
    pub stop_segments: Option<usize>,
}
impl Default for BuildOptions {
    fn default() -> Self {
        Self {
            workers: 2,
            run_mib: 192,
            sample_per_decile: 0,
            budget_gib: 160,
            reserve_gib: 64,
            runs_only: false,
            stop_after: None,
            stop_segments: None,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct BuildReport {
    pub published: bool,
    pub documents: u32,
    pub runs: u32,
    pub runs_total: u32,
    pub segments: usize,
    pub input_bytes: u64,
    pub run_bytes: u64,
    pub serving_bytes: u64,
    pub seconds: f64,
}

#[derive(Debug, Clone)]
struct Batch {
    number: u32,
    first_row: u32,
    count: u32,
    bytes: u64,
}

fn plan(
    source: Source,
    docs: &Documents,
    opts: &BuildOptions,
) -> io::Result<(Plan, Vec<u32>, Vec<Batch>)> {
    let n = source.count as u64;
    let width = opts.sample_per_decile as u64;
    if width > n / 10 {
        return Err(invalid("pilot window exceeds a tenth of the input"));
    }
    let mut ids = Vec::with_capacity(if width == 0 { n } else { width * 10 } as usize);
    let mut batches: Vec<Batch> = Vec::new();
    let mut input_bytes = 0;
    for (ordinal, (id, len)) in docs.disk_records()?.enumerate() {
        if width > 0 {
            let k = ((ordinal as u64 + 1) * 10 - 1) / n;
            let start = (n * (k * 2 + 1) / 20)
                .saturating_sub(width / 2)
                .clamp(n * k / 10, n * (k + 1) / 10 - width);
            if !(start..start + width).contains(&(ordinal as u64)) {
                continue;
            }
        }
        if batches
            .last()
            .is_none_or(|b| b.bytes + len as u64 > opts.run_mib * MIB)
        {
            batches.push(Batch {
                number: batches.len() as u32,
                first_row: ids.len() as u32 + 1,
                count: 0,
                bytes: 0,
            });
        }
        let b = batches.last_mut().unwrap();
        b.count += 1;
        b.bytes += len as u64;
        ids.push(id);
        input_bytes += len as u64;
    }
    if width > 0 && ids.len() as u64 != width * 10 {
        return Err(invalid("invalid pilot sampling interval"));
    }
    if batches.len() > 2048 {
        return Err(invalid(
            "too many sorted runs for the bounded merge: increase --run-mib",
        ));
    }
    let plan = Plan {
        version: VERSION,
        position_cap: POSITION_CAP,
        source,
        sample_per_decile: opts.sample_per_decile,
        run_mib: opts.run_mib,
        documents: ids.len() as u32,
        input_bytes,
        runs: batches.len() as u32,
    };
    Ok((plan, ids, batches))
}

pub(super) struct Space {
    root: PathBuf,
    budget: u64,
    reserve: u64,
    used: Mutex<u64>,
}

fn footprint(root: &Path) -> io::Result<u64> {
    let mut n = 0;
    for e in fs::read_dir(root)? {
        let e = e?;
        let kind = e.file_type()?;
        if kind.is_symlink() {
            return Err(invalid("links are not allowed in the build directory"));
        }
        n += if kind.is_dir() {
            footprint(&e.path())?
        } else {
            e.metadata()?.len()
        };
    }
    Ok(n)
}

impl Space {
    fn new(root: &Path, opts: &BuildOptions) -> io::Result<Self> {
        Ok(Self {
            root: root.to_owned(),
            budget: opts.budget_gib << 30,
            reserve: opts.reserve_gib << 30,
            used: Mutex::new(footprint(root)?),
        })
    }

    /// Leave room for all workers in flight and check actual filesystem
    /// availability at each checkpoint, even if another process is writing.
    pub fn require(&self, headroom: u64) -> io::Result<()> {
        let used = *self.used.lock().unwrap();
        if used.saturating_add(headroom) > self.budget {
            return Err(invalid(
                "sidecar disk budget reached; previous checkpoints are safe",
            ));
        }
        let out = Command::new("df")
            .args(["-B1", "--output=avail", "--"])
            .arg(&self.root)
            .output()?;
        let free: u64 = std::str::from_utf8(&out.stdout)
            .ok()
            .and_then(|s| s.split_whitespace().next_back()?.parse().ok())
            .filter(|_| out.status.success())
            .ok_or_else(|| invalid("cannot check free space"))?;
        if free < self.reserve.saturating_add(headroom) {
            return Err(invalid(
                "insufficient free space; previous checkpoints are safe",
            ));
        }
        Ok(())
    }

    pub fn account(&self, n: u64) {
        *self.used.lock().unwrap() += n;
    }
}

#[derive(Default)]
struct Posting {
    bytes: Vec<u8>,
    last: u32,
    count: u32,
}

fn spill(root: &Path, b: &Batch, docs: Vec<Document>) -> io::Result<Run> {
    let mut pages = writer(&name(root, "pages", b.number, "bin"))?;
    pages.write_all(PAGES)?;
    let mut vocab: HashMap<Term, Posting> = HashMap::new();
    let mut local = HashMap::new();
    let mut run = Run {
        number: b.number,
        first_row: b.first_row,
        count: b.count,
        first_id: docs[0].id,
        last_id: docs.last().unwrap().id,
        input_bytes: b.bytes,
        terms: 0,
        postings: 0,
        tokens: [0; 2],
        languages: [0; 2],
        undated: 0,
        pages_bytes: 0,
        run_bytes: 0,
    };
    for (offset, doc) in docs.into_iter().enumerate() {
        let row = b.first_row + offset as u32;
        let lengths = coordinate::analyze(&doc, &mut local);
        let wiki = Wiki::from_doc(&doc)?;
        let day = date::from_revision(doc.metadata.last_edited_at.as_deref())?;
        let page_id = doc
            .metadata
            .source_page_id
            .filter(|&n| n != 0)
            .ok_or_else(|| invalid(format!("missing source page ID for document {}", doc.id)))?;
        pages.write_all(&doc.id.to_le_bytes())?;
        pages.write_all(&page_id.to_le_bytes())?;
        pages.write_all(&[wiki as u8])?;
        pages.write_all(&day.to_le_bytes())?;
        for (i, n) in lengths.into_iter().enumerate() {
            pages.write_all(&n.to_le_bytes())?;
            run.tokens[i] += u64::from(n);
        }
        bytes_out(&mut pages, &doc.title)?;
        run.languages[wiki as usize] += 1;
        run.undated += u32::from(day == 0);
        run.postings += local.len() as u64;
        for (term, hit) in local.drain() {
            let list = vocab.entry(term).or_default();
            crate::varint::put(&mut list.bytes, row - list.last);
            hit.encode(&mut list.bytes);
            list.last = row;
            list.count += 1;
        }
    }
    run.pages_bytes = finish(pages)?;
    let mut out = writer(&name(root, "runs", b.number, "bin"))?;
    out.write_all(RUN)?;
    let mut terms: Vec<_> = vocab.into_iter().collect();
    terms.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    run.terms = terms.len() as u32;
    for (term, list) in terms {
        bytes_out(&mut out, &term)?;
        let len: u32 = list.bytes.len().try_into().map_err(io::Error::other)?;
        for word in [list.count, list.last, len] {
            out.write_all(&word.to_le_bytes())?;
        }
        out.write_all(&list.bytes)?;
    }
    run.run_bytes = finish(out)?;
    File::open(root.join("pages"))?.sync_all()?;
    publish(&name(root, "runs", b.number, "json"), &run)?;
    Ok(run)
}

fn check_run(root: &Path, b: &Batch, ids: &[u32]) -> io::Result<Option<Run>> {
    let path = name(root, "runs", b.number, "json");
    if !path.try_exists()? {
        return Ok(None);
    }
    let r: Run = read_json(&path)?;
    if r.number != b.number
        || r.first_row != b.first_row
        || r.count != b.count
        || r.input_bytes != b.bytes
        || r.first_id != ids[b.first_row as usize - 1]
        || r.last_id != ids[(b.first_row - 1 + b.count - 1) as usize]
    {
        return Err(invalid("run checkpoint differs from input range"));
    }
    for (kind, len, header) in [("runs", r.run_bytes, RUN), ("pages", r.pages_bytes, PAGES)] {
        let mut f = sized(&name(root, kind, r.number, "bin"), len)?;
        magic(&mut f, header)?;
    }
    Ok(Some(r))
}

fn construct(
    root: &Path,
    docs: &Documents,
    ids: &[u32],
    batches: &[Batch],
    space: &Space,
    opts: &BuildOptions,
) -> io::Result<Vec<Run>> {
    let mut complete = Vec::new();
    let mut todo = VecDeque::new();
    for b in batches {
        if let Some(r) = check_run(root, b, ids)? {
            complete.push(r);
        } else if todo.len() < opts.stop_after.unwrap_or(usize::MAX) {
            todo.push_back(b);
        }
    }
    eprintln!(
        "resolved {} existing runs; building {} / {}",
        complete.len(),
        todo.len(),
        batches.len()
    );
    let queue = Mutex::new(todo);
    let results = Mutex::new(complete);
    let run_workers = || -> io::Result<()> {
        loop {
            // Serialize access to the document store so one frame is reused
            // across adjacent records. Only analysis and encoding run in parallel.
            let started = Instant::now();
            let (batch, records) = {
                let mut pending = queue.lock().unwrap();
                let Some(b) = pending.pop_front() else {
                    return Ok(());
                };
                space.require((opts.run_mib * 24 + 128) * opts.workers as u64 * MIB)?;
                let first = (b.first_row - 1) as usize;
                let mut records = Vec::with_capacity(b.count as usize);
                for &id in &ids[first..first + b.count as usize] {
                    records.push(docs.get(DocId::new(id).unwrap())?.into_owned());
                }
                (b, records)
            };
            let run = spill(root, batch, records)?;
            space.account(run.run_bytes + run.pages_bytes + 4096);
            eprintln!(
                "run={} ids={}..{} docs={} input={} spill={} pages={} postings={} tokens={:?} elapsed={:.3}s",
                run.number,
                run.first_id,
                run.last_id,
                run.count,
                run.input_bytes,
                run.run_bytes,
                run.pages_bytes,
                run.postings,
                run.tokens,
                started.elapsed().as_secs_f64()
            );
            results.lock().unwrap().push(run);
        }
    };
    std::thread::scope(|scope| -> io::Result<()> {
        let handles: Vec<_> = (0..opts.workers)
            .map(|_| {
                scope.spawn(|| {
                    let outcome = run_workers();
                    if outcome.is_err() {
                        queue.lock().unwrap().clear();
                    }
                    outcome
                })
            })
            .collect();
        for h in handles {
            h.join()
                .map_err(|_| io::Error::other("article worker panicked"))??;
        }
        Ok(())
    })?;
    let mut runs = results.into_inner().unwrap();
    runs.sort_unstable_by_key(|r| r.number);
    Ok(runs)
}

fn report(
    start: Instant,
    plan: &Plan,
    runs: &[Run],
    segments: &[Segment],
    published: bool,
) -> BuildReport {
    BuildReport {
        published,
        documents: runs.iter().map(|r| r.count).sum(),
        runs: runs.len() as u32,
        runs_total: plan.runs,
        segments: segments.len(),
        input_bytes: runs.iter().map(|r| r.input_bytes).sum(),
        run_bytes: runs.iter().map(|r| r.run_bytes).sum(),
        serving_bytes: runs.iter().map(|r| r.pages_bytes).sum::<u64>()
            + segments
                .iter()
                .map(|s| s.fst_bytes + s.data_bytes)
                .sum::<u64>(),
        seconds: start.elapsed().as_secs_f64(),
    }
}

struct BuildGuard(File);

impl Drop for BuildGuard {
    fn drop(&mut self) {
        // Explicitly release the lock on all exits. A concurrent fork may
        // briefly hold a duplicate descriptor until its close-on-exec.
        let _ = self.0.unlock();
    }
}

fn prepare(source: &Source, root: &Path) -> io::Result<(PathBuf, BuildGuard)> {
    let path = if root.try_exists()? {
        root.canonicalize()?
    } else {
        let parent = root
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        parent.canonicalize()?.join(
            root.file_name()
                .ok_or_else(|| invalid("invalid snapshot path"))?,
        )
    };
    if path.starts_with(&source.path) || source.path.starts_with(&path) {
        return Err(invalid("snapshot must be separate from the original index"));
    }
    if !path.try_exists()? {
        fs::create_dir(&path)?;
    }
    if !path.join("plan.json").try_exists()?
        && fs::read_dir(&path)?.any(|e| {
            e.map_or(true, |entry| {
                entry.file_name() != "build.lock" && entry.file_name() != "plan.pending"
            })
        })
    {
        return Err(invalid(
            "refusing to build in a nonempty directory without a plan",
        ));
    }
    let lock_path = path.join("build.lock");
    let lock = if lock_path.try_exists()? {
        File::open(lock_path)?
    } else {
        File::create_new(lock_path)?
    };
    lock.try_lock()
        .map_err(|e| io::Error::other(format!("snapshot busy: {e}")))?;
    Ok((path, BuildGuard(lock)))
}

pub fn build(index: &Path, root: &Path, opts: &BuildOptions) -> io::Result<BuildReport> {
    let start = Instant::now();
    if !(1..=4).contains(&opts.workers)
        || !(1..=256).contains(&opts.run_mib)
        || !(1..=4096).contains(&opts.budget_gib)
        || !(1..=4096).contains(&opts.reserve_gib)
    {
        return Err(invalid(
            "use 1..4 workers, 1..256 MiB runs and 1..4096 GiB disk limits",
        ));
    }
    let source = Source::inspect(index)?;
    let (root, _lock) = prepare(&source, root)?;
    let space = Space::new(&root, opts)?;
    let manifest = root.join("manifest.json");
    if manifest.try_exists()? {
        let m: Manifest = read_json(&manifest)?;
        if m.plan.source != source
            || m.plan.sample_per_decile != opts.sample_per_decile
            || m.plan.run_mib != opts.run_mib
        {
            return Err(invalid("snapshot already published with a different plan"));
        }
        m.validate(&root)?;
        return Ok(report(start, &m.plan, &m.runs, &m.segments, true));
    }
    space.require(MIB)?;
    let docs = Documents::open(&source.path, source.count as usize)?;
    let (plan, ids, batches) = plan(source, &docs, opts)?;
    let path = root.join("plan.json");
    if path.try_exists()? {
        if read_json::<Plan>(&path)? != plan {
            return Err(invalid(
                "incompatible checkpoint: verify source, analyzer, run size and pilot width",
            ));
        }
    } else {
        publish(&path, &plan)?;
    }
    for sub in ["runs", "pages", "segments"] {
        fs::create_dir_all(root.join(sub))?;
    }
    eprintln!(
        "plan docs={} bytes={} runs={} workers={} cap={}",
        plan.documents, plan.input_bytes, plan.runs, opts.workers, POSITION_CAP
    );
    let runs = construct(&root, &docs, &ids, &batches, &space, opts)?;
    drop(docs);
    drop(ids);
    plan.source.check()?;
    if opts.runs_only || runs.len() != batches.len() {
        return Ok(report(start, &plan, &runs, &[], false));
    }
    let (segments, finished) = merge::merge(&root, &runs, &space, opts.stop_segments)?;
    if !finished {
        return Ok(report(start, &plan, &runs, &segments, false));
    }
    let m = Manifest {
        plan,
        runs,
        segments,
    };
    m.validate(&root)?;
    publish(&manifest, &m)?;
    Ok(report(start, &m.plan, &m.runs, &m.segments, true))
}
