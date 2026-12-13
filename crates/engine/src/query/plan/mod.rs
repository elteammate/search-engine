//! Bind a logical DAG to posting sources using directory metadata only.

use super::limits::MAX_EXECUTION_CURSORS;
use super::{
    DocumentField, Node, NodeId, PostingProperties, QueryDag,
    trace::{NodeSnapshot, OperationSnapshot, PlanSnapshot, PlannerEvent, TRACE_VERSION},
};
use crate::tracing::{NoopTracer, Tracer};
use crate::{
    core::DocId,
    index::{
        dyn_source::DynPostingSource,
        ii::{InvertedIndex, PostingKind, PostingList, PostingSource},
        operators::AndStrategy,
    },
};
use std::{collections::HashMap, fmt};

/// Field namespaces backed by separate inverted indexes (and optionally files).
/// Borrowing prevents replacing those indexes while a bound plan is in use.
#[derive(Default)]
pub struct Catalog<'index> {
    pub(super) snapshot: super::complement::SnapshotId,
    pub(super) complements: Option<std::sync::Arc<super::complement::ComplementCache>>,
    pub(super) fields: HashMap<DocumentField, &'index InvertedIndex<'index, crate::Term>>,
}
impl<'index> Catalog<'index> {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn insert(
        &mut self,
        field: impl Into<DocumentField>,
        index: &'index InvertedIndex<'index, crate::Term>,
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
    ) -> Result<Option<&'index PostingList<'index, crate::Term>>, PlanError> {
        let index = self
            .fields
            .get(field)
            .ok_or_else(|| PlanError::UnknownField(field.clone()))?;
        Ok(index.get(term))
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
        source: &'index dyn DynPostingSource<D = DocId>,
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
        let query = &normalized;
        let mut nodes = Vec::new();
        let mut memo = vec![None; query.nodes.len()];
        let mut root = compile(query.root, query, catalog, &mut nodes, &mut memo, &trace)?;
        if let Some(cache) = &catalog.complements {
            if nodes[root].estimated_docs != 0 {
                let live = nodes.len();
                nodes.push(PlanNode {
                    operation: PlanOperation::Load {
                        field: DocumentField::from("$live"),
                        term: crate::Term::new("documents"),
                        source: &cache.live,
                    },
                    estimated_docs: cache.live.0.len() as u64,
                    expanded_nodes: 1,
                });
                let (input, count) = match nodes[root].operation {
                    PlanOperation::Limit { input, count } => (input, Some(count)),
                    _ => (root, None),
                };
                let filtered = nodes.len();
                let left = nodes[input].estimated_docs;
                let right = cache.live.0.len() as u64;
                let estimate = left.min(right);
                let expanded = nodes[input].expanded_nodes.saturating_add(2);
                nodes.push(PlanNode {
                    operation: PlanOperation::And {
                        lhs: input,
                        rhs: live,
                        strategy: if left <= right {
                            AndStrategy::LeftFirst
                        } else {
                            AndStrategy::RightFirst
                        },
                    },
                    estimated_docs: estimate,
                    expanded_nodes: expanded,
                });
                if let Some(count) = count {
                    root = nodes.len();
                    nodes.push(PlanNode {
                        operation: PlanOperation::Limit {
                            input: filtered,
                            count,
                        },
                        estimated_docs: estimate.min(count as u64),
                        expanded_nodes: expanded.saturating_add(1),
                    });
                } else {
                    root = filtered;
                }
            }
        }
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

fn compile<'index, T: Tracer>(
    id: NodeId,
    query: &QueryDag,
    catalog: &'index Catalog<'index>,
    nodes: &mut Vec<PlanNode<'index>>,
    memo: &mut [Option<usize>],
    trace: &T,
) -> Result<usize, PlanError> {
    if let Some(result) = memo[id.index()] {
        trace.record(|| PlannerEvent::Reused {
            logical: id.index(),
            physical: result,
        });
        return Ok(result);
    }
    let (operation, estimate, expanded) = match &query.nodes[id.index()] {
        Node::Empty => (PlanOperation::Empty, 0, 1),
        Node::Load {
            field,
            term,
            properties,
        } => {
            if *properties != PostingProperties::NONE {
                return Err(PlanError::UnsupportedProperties(*properties));
            }
            let found = catalog.lookup(field, term)?;
            trace.record(|| PlannerEvent::Resolved {
                logical: id.index(),
                field: field.as_str().into(),
                term: term.clone(),
                found: found.is_some(),
                docs: found.map_or(0, |list| list.metadata().num_docs),
                blocks: found.map_or(0, |list| list.metadata().num_blocks),
            });
            match found {
                None => (PlanOperation::Empty, 0, 1),
                Some(list) => {
                    let PostingSource::DocId(source) = list.source(PostingKind::DocId).unwrap();
                    let docs = list.metadata().num_docs;
                    if docs == 0 {
                        (PlanOperation::Empty, 0, 1)
                    } else {
                        (
                            PlanOperation::Load {
                                field: field.clone(),
                                term: term.clone(),
                                source: source.as_ref(),
                            },
                            docs,
                            1,
                        )
                    }
                }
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
                    operands.push(compile(child, query, catalog, nodes, memo, trace)?);
                }
            }
            operands.sort_unstable_by_key(|&child| (nodes[child].estimated_docs, child));
            operands.dedup();
            if operands.len() == 1 {
                let alias = operands[0];
                memo[id.index()] = Some(alias);
                return Ok(alias);
            }
            if nodes[operands[0]].estimated_docs == 0 {
                (PlanOperation::Empty, 0, 1)
            } else {
                fn join<'a>(operands: &[usize], nodes: &mut Vec<PlanNode<'a>>) -> usize {
                    if operands.len() == 1 {
                        return operands[0];
                    }
                    let mid = operands.len() / 2;
                    let lhs = join(&operands[..mid], nodes);
                    let rhs = join(&operands[mid..], nodes);
                    let estimated_docs = nodes[lhs].estimated_docs.min(nodes[rhs].estimated_docs);
                    let expanded_nodes = nodes[lhs]
                        .expanded_nodes
                        .saturating_add(nodes[rhs].expanded_nodes)
                        .saturating_add(1);
                    let id = nodes.len();
                    nodes.push(PlanNode {
                        operation: PlanOperation::And {
                            lhs,
                            rhs,
                            strategy: AndStrategy::LeftFirst,
                        },
                        estimated_docs,
                        expanded_nodes,
                    });
                    id
                }
                join(&operands, nodes);
                let root = nodes.pop().unwrap();
                (root.operation, root.estimated_docs, root.expanded_nodes)
            }
        }
        Node::And { lhs, rhs } | Node::Or { lhs, rhs } => {
            let lhs = compile(*lhs, query, catalog, nodes, memo, trace)?;
            let rhs = compile(*rhs, query, catalog, nodes, memo, trace)?;
            let left = nodes[lhs].estimated_docs;
            let right = nodes[rhs].estimated_docs;
            let and = matches!(query.nodes[id.index()], Node::And { .. });
            let alias = if lhs == rhs {
                Some(lhs)
            } else if !and && left == 0 {
                Some(rhs)
            } else if !and && right == 0 {
                Some(lhs)
            } else {
                None
            };
            if let Some(alias) = alias {
                memo[id.index()] = Some(alias);
                trace.record(|| PlannerEvent::Simplified {
                    logical: id.index(),
                    physical: alias,
                    reason: if lhs == rhs {
                        "identical operands"
                    } else {
                        "empty union operand"
                    }
                    .into(),
                });
                return Ok(alias);
            }
            if and && (left == 0 || right == 0) {
                (PlanOperation::Empty, 0, 1)
            } else {
                let expanded = nodes[lhs]
                    .expanded_nodes
                    .saturating_add(nodes[rhs].expanded_nodes)
                    .saturating_add(1);
                if and {
                    let strategy = if left <= right {
                        AndStrategy::LeftFirst
                    } else {
                        AndStrategy::RightFirst
                    };
                    (
                        PlanOperation::And { lhs, rhs, strategy },
                        left.min(right),
                        expanded,
                    )
                } else {
                    (
                        PlanOperation::Or { lhs, rhs },
                        left.saturating_add(right),
                        expanded,
                    )
                }
            }
        }
        Node::AndNot { lhs, rhs } => {
            let negative = &query.nodes[rhs.index()];
            let lhs = compile(*lhs, query, catalog, nodes, memo, trace)?;
            let rhs = compile(*rhs, query, catalog, nodes, memo, trace)?;
            let left = nodes[lhs].estimated_docs;
            if let Node::Load { field, term, .. } = negative {
                if let Some(inverse) = catalog
                    .complements
                    .as_ref()
                    .and_then(|cache| cache.entries.get(&(field.clone(), term.clone())))
                {
                    let inverse_id = nodes.len();
                    nodes.push(PlanNode {
                        operation: PlanOperation::Load {
                            field: DocumentField::from(
                                format!("{} [complement]", field.as_str()).as_str(),
                            ),
                            term: term.clone(),
                            source: inverse,
                        },
                        estimated_docs: inverse.0.len() as u64,
                        expanded_nodes: 1,
                    });
                    let estimate = left.min(inverse.0.len() as u64);
                    let expanded = nodes[lhs].expanded_nodes.saturating_add(2);
                    let physical = nodes.len();
                    nodes.push(PlanNode {
                        operation: PlanOperation::And {
                            lhs,
                            rhs: inverse_id,
                            strategy: if left <= inverse.0.len() as u64 {
                                AndStrategy::LeftFirst
                            } else {
                                AndStrategy::RightFirst
                            },
                        },
                        estimated_docs: estimate,
                        expanded_nodes: expanded,
                    });
                    memo[id.index()] = Some(physical);
                    trace.record(|| PlannerEvent::Simplified {
                        logical: id.index(),
                        physical,
                        reason: "prepared snapshot complement".into(),
                    });
                    return Ok(physical);
                }
            }
            if left == 0 {
                (PlanOperation::Empty, 0, 1)
            } else if nodes[rhs].estimated_docs == 0 {
                memo[id.index()] = Some(lhs);
                trace.record(|| PlannerEvent::Simplified {
                    logical: id.index(),
                    physical: lhs,
                    reason: "empty exclusion operand".into(),
                });
                return Ok(lhs);
            } else {
                let expanded = nodes[lhs]
                    .expanded_nodes
                    .saturating_add(nodes[rhs].expanded_nodes)
                    .saturating_add(1);
                (PlanOperation::AndNot { lhs, rhs }, left, expanded)
            }
        }
        Node::Limit { input, count } => {
            if id != query.root {
                return Err(PlanError::NestedLimit);
            }
            let input = compile(*input, query, catalog, nodes, memo, trace)?;
            if *count == 0 || nodes[input].estimated_docs == 0 {
                (PlanOperation::Empty, 0, 1)
            } else {
                (
                    PlanOperation::Limit {
                        input,
                        count: *count,
                    },
                    nodes[input].estimated_docs.min(*count as u64),
                    nodes[input].expanded_nodes.saturating_add(1),
                )
            }
        }
    };
    let result = nodes.len();
    nodes.push(PlanNode {
        operation,
        estimated_docs: estimate,
        expanded_nodes: expanded,
    });
    trace.record(|| PlannerEvent::Planned {
        logical: id.index(),
        physical: result,
        node: NodeSnapshot {
            operation: OperationSnapshot::from_operation(&nodes[result].operation),
            estimated_docs: estimate,
        },
    });
    if matches!(nodes[result].operation, PlanOperation::Empty) {
        trace.record(|| PlannerEvent::Simplified {
            logical: id.index(),
            physical: result,
            reason: match query.nodes[id.index()] {
                Node::Empty => "explicit empty",
                Node::Load { .. } => "missing or empty posting list",
                Node::And { .. } => "empty intersection operand",
                Node::Limit { count: 0, .. } => "zero limit",
                Node::Limit { .. } => "empty limited input",
                _ => "empty result",
            }
            .into(),
        });
    }
    memo[id.index()] = Some(result);
    Ok(result)
}
