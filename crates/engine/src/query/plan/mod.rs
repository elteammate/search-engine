//! Bind a logical DAG to posting sources using directory metadata only.

use super::limits::MAX_EXECUTION_CURSORS;
use super::{
    DocumentField, Node, NodeId, PostingProperties, QueryDag,
    trace::{NodeSnapshot, OperationSnapshot, PlanSnapshot, PlannerEvent, TRACE_VERSION},
};
use crate::index::{
    ii::{InvertedIndex, PostingList},
    operators::AndStrategy,
};
use crate::tracing::{NoopTracer, Tracer};
use std::{collections::HashMap, fmt};

/// Field namespaces backed by separate inverted indexes (and optionally files).
/// Borrowing prevents replacing those indexes while a bound plan is in use.
#[derive(Default)]
pub struct Catalog<'index> {
    pub(super) snapshot: super::complement::SnapshotId,
    pub(super) complements: Option<std::sync::Arc<super::complement::ComplementCache>>,
    pub(super) fields: HashMap<DocumentField, &'index InvertedIndex<'index>>,
}

impl<'index> Catalog<'index> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(
        &mut self,
        field: impl Into<DocumentField>,
        index: &'index InvertedIndex<'index>,
    ) {
        if self.complements.take().is_some() {
            self.snapshot = super::complement::SnapshotId::new();
        }
        self.fields.insert(field.into(), index);
    }

    fn lookup(
        &self,
        field: &DocumentField,
        term: &str,
    ) -> Result<Option<&'index PostingList<'index>>, PlanError> {
        let index = self
            .fields
            .get(field)
            .ok_or_else(|| PlanError::UnknownField(field.clone()))?;
        Ok(index.get(term).map(Box::as_ref))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanError {
    UnknownField(DocumentField),
    UnsupportedProperties(PostingProperties),
    NestedLimit,
    TooManyCursors,
}

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownField(field) => write!(f, "unknown document field {:?}", field.as_str()),
            Self::UnsupportedProperties(mask) => write!(
                f,
                "unsupported posting properties {:#x}; only NONE is supported",
                mask.bits()
            ),
            Self::NestedLimit => f.write_str("limit is only supported at the query root"),
            Self::TooManyCursors => {
                write!(
                    f,
                    "query expands to more than {MAX_EXECUTION_CURSORS} execution cursors"
                )
            }
        }
    }
}

impl std::error::Error for PlanError {}

/// Child indexes refer to earlier entries in `Plan::nodes()`.
pub enum PlanOperation<'index> {
    Empty,
    Load {
        field: DocumentField,
        term: crate::Term,
        source: &'index PostingList<'index>,
    },
    And {
        lhs: usize,
        rhs: usize,
        strategy: AndStrategy,
    },
    AndNot {
        lhs: usize,
        rhs: usize,
    },
    Or {
        lhs: usize,
        rhs: usize,
    },
    Limit {
        input: usize,
        count: usize,
    },
}

pub struct PlanNode<'index> {
    pub operation: PlanOperation<'index>,
    pub estimated_docs: u64,
    expanded_nodes: usize,
}

/// Bound, validated physical DAG. Shared nodes get independent execution
/// cursors; no mutable traversal is shared between consumers or executions.
pub struct Plan<'index> {
    pub(super) nodes: Vec<PlanNode<'index>>,
    pub(super) root: usize,
}

impl<'index> Plan<'index> {
    pub fn nodes(&self) -> &[PlanNode<'index>] {
        &self.nodes
    }

    pub fn root(&self) -> usize {
        self.root
    }

    pub fn estimated_docs(&self) -> u64 {
        self.nodes[self.root].estimated_docs
    }

    /// Show only nodes reachable after simplification, without opening cursors.
    pub fn explain(&self) -> String {
        use std::fmt::Write;
        let mut seen = vec![false; self.nodes.len()];
        let mut pending = vec![self.root];

        while let Some(id) = pending.pop() {
            if std::mem::replace(&mut seen[id], true) {
                continue;
            }

            match self.nodes[id].operation {
                PlanOperation::And { lhs, rhs, .. }
                | PlanOperation::Or { lhs, rhs }
                | PlanOperation::AndNot { lhs, rhs } => pending.extend([lhs, rhs]),
                PlanOperation::Limit { input, .. } => pending.push(input),
                _ => {}
            }
        }

        let mut text = format!("root #{}\n", self.root);
        for (id, node) in self.nodes.iter().enumerate().filter(|(id, _)| seen[*id]) {
            write!(text, "#{id} ").unwrap();
            match &node.operation {
                PlanOperation::Empty => write!(text, "Empty"),
                PlanOperation::Load { field, term, .. } => {
                    write!(text, "Load({:?}, {:?}, NONE)", field.as_str(), term)
                }
                PlanOperation::And { lhs, rhs, strategy } => {
                    write!(text, "And(#{lhs}, #{rhs}, {strategy:?})")
                }
                PlanOperation::AndNot { lhs, rhs } => write!(text, "AndNot(#{lhs}, #{rhs})"),
                PlanOperation::Or { lhs, rhs } => write!(text, "Or(#{lhs}, #{rhs})"),
                PlanOperation::Limit { input, count } => write!(text, "Limit(#{input}, {count})"),
            }
            .unwrap();
            writeln!(text, " ~{} docs", node.estimated_docs).unwrap();
        }
        text
    }
}

/// Validate every reachable logical node, even in branches later simplified
/// away. Missing terms become Empty; unknown fields and property masks fail.
/// Estimates are upper bounds: min for AND, saturating sum for OR. AND starts
/// with the smaller estimated child. No posting reads or cursors are created.
pub fn plan<'index>(
    query: &QueryDag,
    catalog: &'index Catalog<'index>,
) -> Result<Plan<'index>, PlanError> {
    plan_traced(query, catalog, &NoopTracer)
}

/// Record the logical input, source resolutions, simplifications, physical
/// choices and final plan. This does not open cursors or read posting data.
pub fn plan_traced<'index, T: Tracer>(
    query: &QueryDag,
    catalog: &'index Catalog<'index>,
    tracer: &T,
) -> Result<Plan<'index>, PlanError> {
    let trace = tracer.span("plan");
    trace.record(|| PlannerEvent::PlanningStarted {
        version: TRACE_VERSION,
        query: query.clone(),
        max_cursors: MAX_EXECUTION_CURSORS,
    });
    let result = (|| {
        // Validate the original reachable graph before any rewrite can discard
        // unknown fields, unsupported properties, or invalid limit placement.
        validate(query, catalog)?;
        let normalized = super::normalize::normalize(query);
        trace.record(|| PlannerEvent::QueryNormalized {
            query: normalized.clone(),
        });
        let mut planner = Planner {
            query: &normalized,
            catalog,
            trace: &trace,
            nodes: Vec::new(),
            memo: vec![None; normalized.nodes.len()],
        };

        let mut root = planner.compile(normalized.root)?;

        if let Some(cache) = &catalog.complements
            && planner.nodes[root].estimated_docs != 0
        {
            // A display limit must count live hits only.
            let live = planner.push(PlanOperation::Load {
                field: "$live".into(),
                term: "documents".into(),
                source: &cache.live,
            });
            root = match planner.nodes[root].operation {
                PlanOperation::Limit { input, count } => {
                    let input = planner.and(input, live);
                    planner.push(PlanOperation::Limit { input, count })
                }
                _ => planner.and(root, live),
            };
        }

        let nodes = planner.nodes;
        if nodes[root].expanded_nodes > MAX_EXECUTION_CURSORS {
            return Err(PlanError::TooManyCursors);
        }

        Ok(Plan { nodes, root })
    })();
    match &result {
        Ok(plan) => trace.record(|| PlannerEvent::PlanningFinished {
            plan: PlanSnapshot::from_plan(plan),
        }),
        Err(error) => trace.record(|| PlannerEvent::PlanningFailed {
            message: error.to_string(),
        }),
    }
    result
}

fn validate(query: &QueryDag, catalog: &Catalog<'_>) -> Result<(), PlanError> {
    let mut pending = vec![query.root];
    let mut seen = vec![false; query.nodes.len()];

    while let Some(id) = pending.pop() {
        if std::mem::replace(&mut seen[id.index()], true) {
            continue;
        }

        match &query.nodes[id.index()] {
            Node::Load {
                field,
                term,
                properties,
            } => {
                if *properties != PostingProperties::NONE {
                    return Err(PlanError::UnsupportedProperties(*properties));
                }
                catalog.lookup(field, term)?;
            }
            Node::And { lhs, rhs } | Node::Or { lhs, rhs } | Node::AndNot { lhs, rhs } => {
                pending.extend([*lhs, *rhs])
            }
            Node::Limit { input, .. } => {
                if id != query.root {
                    return Err(PlanError::NestedLimit);
                }
                pending.push(*input);
            }
            Node::Empty => {}
        }
    }

    Ok(())
}

struct Planner<'a, 'index, T> {
    query: &'a QueryDag,
    catalog: &'index Catalog<'index>,
    trace: &'a T,
    nodes: Vec<PlanNode<'index>>,
    memo: Vec<Option<usize>>,
}

impl<'index, T: Tracer> Planner<'_, 'index, T> {
    /// Estimates and cursor costs apply to every physical node, including
    /// synthetic ones. A reused input needs a cursor for each incoming edge.
    fn push(&mut self, operation: PlanOperation<'index>) -> usize {
        use PlanOperation::*;
        let nodes = &self.nodes;
        let children = |a: usize, b: usize| {
            nodes[a]
                .expanded_nodes
                .saturating_add(nodes[b].expanded_nodes)
        };

        let (estimated_docs, descendants) = match operation {
            Empty => (0, 0),
            Load { source, .. } => (source.num_docs(), 0),
            And { lhs, rhs, .. } => (
                nodes[lhs].estimated_docs.min(nodes[rhs].estimated_docs),
                children(lhs, rhs),
            ),
            Or { lhs, rhs } => (
                nodes[lhs]
                    .estimated_docs
                    .saturating_add(nodes[rhs].estimated_docs),
                children(lhs, rhs),
            ),
            AndNot { lhs, rhs } => (nodes[lhs].estimated_docs, children(lhs, rhs)),
            Limit { input, count } => (
                nodes[input].estimated_docs.min(count as u64),
                nodes[input].expanded_nodes,
            ),
        };

        let id = nodes.len();
        self.nodes.push(PlanNode {
            operation,
            estimated_docs,
            expanded_nodes: descendants.saturating_add(1),
        });
        id
    }

    fn and(&mut self, lhs: usize, rhs: usize) -> usize {
        let strategy = if self.nodes[lhs].estimated_docs <= self.nodes[rhs].estimated_docs {
            AndStrategy::LeftFirst
        } else {
            AndStrategy::RightFirst
        };
        self.push(PlanOperation::And { lhs, rhs, strategy })
    }

    fn join(&mut self, sorted: &[usize]) -> usize {
        if sorted.len() == 1 {
            return sorted[0];
        }

        let (left, right) = sorted.split_at(sorted.len() / 2);
        let lhs = self.join(left);
        let rhs = self.join(right);
        self.and(lhs, rhs)
    }

    fn simplify(&mut self, id: NodeId, physical: usize, reason: &str) -> usize {
        self.memo[id.index()] = Some(physical);
        self.trace.record(|| PlannerEvent::Simplified {
            logical: id.index(),
            physical,
            reason: reason.into(),
        });
        physical
    }

    fn compile(&mut self, id: NodeId) -> Result<usize, PlanError> {
        let logical = id.index();
        if let Some(physical) = self.memo[logical] {
            self.trace
                .record(|| PlannerEvent::Reused { logical, physical });
            return Ok(physical);
        }

        let query = self.query;
        let node = &query.nodes[logical];
        let result = match node {
            Node::Empty => self.push(PlanOperation::Empty),
            Node::Load { field, term, .. } => {
                let found = self.catalog.lookup(field, term)?;
                self.trace.record(|| PlannerEvent::Resolved {
                    logical,
                    field: field.clone(),
                    term: term.clone(),
                    found: found.is_some(),
                    docs: found.map_or(0, |list| list.num_docs()),
                    blocks: found.map_or(0, |list| list.num_blocks()),
                });
                match found {
                    Some(source) if source.num_docs() > 0 => self.push(PlanOperation::Load {
                        field: field.clone(),
                        term: term.clone(),
                        source,
                    }),
                    _ => self.push(PlanOperation::Empty),
                }
            }
            Node::And { lhs, rhs }
                if matches!(query.nodes[lhs.index()], Node::And { .. })
                    || matches!(query.nodes[rhs.index()], Node::And { .. }) =>
            {
                let mut pending = vec![*lhs, *rhs];
                let mut operands = Vec::new();

                while let Some(child) = pending.pop() {
                    if let Node::And { lhs, rhs } = query.nodes[child.index()] {
                        pending.extend([lhs, rhs]);
                    } else {
                        operands.push(self.compile(child)?);
                    }
                }
                operands.sort_unstable_by_key(|&child| (self.nodes[child].estimated_docs, child));
                operands.dedup();

                if operands.len() == 1 {
                    self.memo[logical] = Some(operands[0]);
                    return Ok(operands[0]);
                }

                if self.nodes[operands[0]].estimated_docs == 0 {
                    self.push(PlanOperation::Empty)
                } else {
                    self.join(&operands)
                }
            }
            Node::And { lhs, rhs } | Node::Or { lhs, rhs } => {
                let lhs = self.compile(*lhs)?;
                let rhs = self.compile(*rhs)?;

                if lhs == rhs {
                    return Ok(self.simplify(id, lhs, "identical operands"));
                }

                let left_empty = self.nodes[lhs].estimated_docs == 0;
                let right_empty = self.nodes[rhs].estimated_docs == 0;

                if matches!(node, Node::Or { .. }) {
                    if left_empty || right_empty {
                        let other = if left_empty { rhs } else { lhs };
                        return Ok(self.simplify(id, other, "empty union operand"));
                    }
                    self.push(PlanOperation::Or { lhs, rhs })
                } else if left_empty || right_empty {
                    self.push(PlanOperation::Empty)
                } else {
                    self.and(lhs, rhs)
                }
            }
            Node::AndNot { lhs, rhs } => {
                let negative = &query.nodes[rhs.index()];
                let lhs = self.compile(*lhs)?;
                let rhs = self.compile(*rhs)?;

                if let Node::Load { field, term, .. } = negative
                    && let Some(cache) = &self.catalog.complements
                    && let Some(inverse) = cache.entries.get(&(field.clone(), term.clone()))
                {
                    let inverse = self.push(PlanOperation::Load {
                        field: format!("{field} [complement]"),
                        term: term.clone(),
                        source: inverse,
                    });
                    let physical = self.and(lhs, inverse);

                    return Ok(self.simplify(id, physical, "prepared snapshot complement"));
                }

                if self.nodes[lhs].estimated_docs == 0 {
                    self.push(PlanOperation::Empty)
                } else if self.nodes[rhs].estimated_docs == 0 {
                    return Ok(self.simplify(id, lhs, "empty exclusion operand"));
                } else {
                    self.push(PlanOperation::AndNot { lhs, rhs })
                }
            }
            Node::Limit { input, count } => {
                let input = self.compile(*input)?;
                if *count == 0 || self.nodes[input].estimated_docs == 0 {
                    self.push(PlanOperation::Empty)
                } else {
                    self.push(PlanOperation::Limit {
                        input,
                        count: *count,
                    })
                }
            }
        };

        let planned = &self.nodes[result];
        self.trace.record(|| PlannerEvent::Planned {
            logical,
            physical: result,
            node: NodeSnapshot {
                operation: OperationSnapshot::from_operation(&planned.operation),
                estimated_docs: planned.estimated_docs,
            },
        });
        if matches!(planned.operation, PlanOperation::Empty) {
            let reason = match node {
                Node::Empty => "explicit empty",
                Node::Load { .. } => "missing or empty posting list",
                Node::And { .. } => "empty intersection operand",
                Node::Limit { count: 0, .. } => "zero limit",
                Node::Limit { .. } => "empty limited input",
                _ => "empty result",
            };

            return Ok(self.simplify(id, result, reason));
        }
        self.memo[logical] = Some(result);
        Ok(result)
    }
}
