//! Lazy query descriptions, metadata-only planning, and cursor execution.
//!
//! `language::evaluate` builds a DAG without an index. `plan::plan` binds it to
//! a borrowed field catalog. `execute::execute` creates independent cursors;
//! only polling the executor reads postings. All results currently contain
//! DocIds in ascending order, without ranking. Loads use the shared Unicode text analyzer.

pub mod budget;
pub mod complement;
pub mod execute;
pub mod language;
pub mod limits;
mod normalize;
use limits::{MAX_QUERY_DEPTH, MAX_QUERY_NODES};
pub mod plan;
pub mod trace;

use serde::Serialize;
use std::{cell::RefCell, collections::HashMap, fmt, ops::BitOr, rc::Rc};

/// A posting namespace. Fields are registered explicitly in the query catalog.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
pub struct DocumentField(String);
impl DocumentField {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl From<&str> for DocumentField {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}
impl From<String> for DocumentField {
    fn from(value: String) -> Self {
        Self(value)
    }
}

/// Additional posting properties; DocId is always present.
/// Only NONE is executable today. Other bits are preserved for plan validation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize)]
pub struct PostingProperties(u64);
impl PostingProperties {
    pub const NONE: Self = Self(0);
    pub const FREQUENCY: Self = Self(1);
    pub const POSITIONS: Self = Self(2);
    pub const fn from_bits(bits: u64) -> Self {
        Self(bits)
    }
    pub const fn bits(self) -> u64 {
        self.0
    }
}
impl BitOr for PostingProperties {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
pub struct NodeId(usize);
impl NodeId {
    pub fn index(self) -> usize {
        self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
pub enum Node {
    Empty,
    Load {
        field: DocumentField,
        term: crate::Term,
        properties: PostingProperties,
    },
    And {
        lhs: NodeId,
        rhs: NodeId,
    },
    AndNot {
        lhs: NodeId,
        rhs: NodeId,
    },
    Or {
        lhs: NodeId,
        rhs: NodeId,
    },
    Limit {
        input: NodeId,
        count: usize,
    },
}

/// Immutable, topologically ordered DAG. IDs are local to this DAG.
#[derive(Clone, Debug, Serialize)]
pub struct QueryDag {
    nodes: Vec<Node>,
    root: NodeId,
}
impl QueryDag {
    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }
    pub fn root(&self) -> NodeId {
        self.root
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuildError {
    MixedDrafts,
    TooManyNodes,
    TooDeep,
    InvalidTerm,
}
impl fmt::Display for BuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTerm => f.write_str("load requires exactly one Unicode word"),
            Self::MixedDrafts => f.write_str("cannot combine queries from different drafts"),
            Self::TooManyNodes => write!(f, "query exceeds the {MAX_QUERY_NODES}-node limit"),
            Self::TooDeep => write!(f, "query exceeds the {MAX_QUERY_DEPTH}-level depth limit"),
        }
    }
}
impl std::error::Error for BuildError {}

#[derive(Default)]
struct Draft {
    nodes: Vec<Node>,
    depths: Vec<usize>,
    interned: HashMap<Node, NodeId>,
}

/// An append-only builder shared by cheap query handles. Identical nodes are
/// interned, and children always precede parents, so cycles cannot be built.
#[derive(Clone, Default)]
pub struct QueryDraft(Rc<RefCell<Draft>>);
impl QueryDraft {
    pub fn new() -> Self {
        Self::default()
    }
    fn push(&self, node: Node) -> Result<Query, BuildError> {
        let mut draft = self.0.borrow_mut();
        if let Some(&id) = draft.interned.get(&node) {
            return Ok(Query {
                draft: self.clone(),
                id,
            });
        }
        if draft.nodes.len() >= MAX_QUERY_NODES {
            return Err(BuildError::TooManyNodes);
        }
        let depth = match &node {
            Node::Empty | Node::Load { .. } => 1,
            Node::And { lhs, rhs } | Node::Or { lhs, rhs } | Node::AndNot { lhs, rhs } => {
                1 + draft.depths[lhs.0].max(draft.depths[rhs.0])
            }
            Node::Limit { input, .. } => 1 + draft.depths[input.0],
        };
        if depth > MAX_QUERY_DEPTH {
            return Err(BuildError::TooDeep);
        }
        let id = NodeId(draft.nodes.len());
        draft.interned.insert(node.clone(), id);
        draft.nodes.push(node);
        draft.depths.push(depth);
        Ok(Query {
            draft: self.clone(),
            id,
        })
    }
    pub fn empty(&self) -> Result<Query, BuildError> {
        self.push(Node::Empty)
    }
    pub fn load(
        &self,
        field: impl Into<DocumentField>,
        term: impl Into<crate::Term>,
        properties: PostingProperties,
    ) -> Result<Query, BuildError> {
        let term =
            crate::tokenizer::query_term(&term.into()).map_err(|_| BuildError::InvalidTerm)?;
        self.push(Node::Load {
            field: field.into(),
            term,
            properties,
        })
    }
}

/// A lazy query value, not a cursor. Cloning shares its immutable node.
#[derive(Clone)]
pub struct Query {
    draft: QueryDraft,
    id: NodeId,
}
impl Query {
    pub fn and(&self, rhs: &Self) -> Result<Self, BuildError> {
        self.check_draft(rhs)?;
        self.draft.push(Node::And {
            lhs: self.id,
            rhs: rhs.id,
        })
    }
    /// Exclude documents matching rhs; lhs always supplies candidates.
    pub fn and_not(&self, rhs: &Self) -> Result<Self, BuildError> {
        self.check_draft(rhs)?;
        self.draft.push(Node::AndNot {
            lhs: self.id,
            rhs: rhs.id,
        })
    }
    pub fn or(&self, rhs: &Self) -> Result<Self, BuildError> {
        self.check_draft(rhs)?;
        self.draft.push(Node::Or {
            lhs: self.id,
            rhs: rhs.id,
        })
    }
    pub fn limit(&self, count: usize) -> Result<Self, BuildError> {
        self.draft.push(Node::Limit {
            input: self.id,
            count,
        })
    }
    pub fn finish(&self) -> QueryDag {
        QueryDag {
            nodes: self.draft.0.borrow().nodes.clone(),
            root: self.id,
        }
    }
    fn check_draft(&self, rhs: &Self) -> Result<(), BuildError> {
        if Rc::ptr_eq(&self.draft.0, &rhs.draft.0) {
            Ok(())
        } else {
            Err(BuildError::MixedDrafts)
        }
    }
}
