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
    fields: HashMap<DocumentField, &'index InvertedIndex<'index, String>>,
}
impl<'index> Catalog<'index> {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn insert(
        &mut self,
        field: impl Into<DocumentField>,
        index: &'index InvertedIndex<'index, String>,
    ) {
        self.fields.insert(field.into(), index);
    }
    fn lookup(
        &self,
        field: &DocumentField,
        term: &str,
    ) -> Result<Option<&'index PostingList<'index, String>>, PlanError> {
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
        term: String,
        source: &'index dyn DynPostingSource<D = DocId>,
    },
    And {
        lhs: usize,
        rhs: usize,
        strategy: AndStrategy,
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
                PlanOperation::And { lhs, rhs, .. } | PlanOperation::Or { lhs, rhs } => {
                    pending.extend([lhs, rhs])
                }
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
    catalog: &Catalog<'index>,
) -> Result<Plan<'index>, PlanError> {
    plan_traced(query, catalog, &NoopTracer)
}

/// Record the logical input, source resolutions, simplifications, physical
/// choices and final plan. This does not open cursors or read posting data.
pub fn plan_traced<'index, T: Tracer>(
    query: &QueryDag,
    catalog: &Catalog<'index>,
    tracer: &T,
) -> Result<Plan<'index>, PlanError> {
    let trace = tracer.span("plan");
    trace.record(|| PlannerEvent::PlanningStarted {
        version: TRACE_VERSION,
        query: query.clone(),
        max_cursors: MAX_EXECUTION_CURSORS,
    });
    let result = (|| {
        let mut nodes = Vec::new();
        let mut memo = vec![None; query.nodes.len()];
        let root = compile(query.root, query, catalog, &mut nodes, &mut memo, &trace)?;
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

fn compile<'index, T: Tracer>(
    id: NodeId,
    query: &QueryDag,
    catalog: &Catalog<'index>,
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
