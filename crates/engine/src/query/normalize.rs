//! Bounded document-set rewrites. No distributive expansion or positional algebra.
use super::{Node, NodeId, QueryDag};
use std::{
    cell::RefCell,
    cmp::Ordering,
    collections::{HashMap, HashSet},
};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Expr {
    Empty,
    Load(Node),
    And(Vec<usize>),
    Or(Vec<usize>),
    AndNot(usize, usize),
    Limit(usize, usize),
}

#[derive(Default)]
struct Arena {
    nodes: Vec<Expr>,
    interned: HashMap<Expr, usize>,
    order: RefCell<HashMap<(usize, usize), Ordering>>,
}

impl Arena {
    // Exact structural ordering, independent of source encounter order. Memoize
    // comparisons so repeated DAG branches cannot cause exponential comparison.
    fn compare(&self, lhs: usize, rhs: usize) -> Ordering {
        if lhs == rhs {
            return Ordering::Equal;
        }

        if let Some(&order) = self.order.borrow().get(&(lhs, rhs)) {
            return order;
        }

        fn rank(expr: &Expr) -> u8 {
            match expr {
                Expr::Empty => 0,
                Expr::Load(_) => 1,
                Expr::And(_) => 2,
                Expr::Or(_) => 3,
                Expr::AndNot(..) => 4,
                Expr::Limit(..) => 5,
            }
        }

        let a = &self.nodes[lhs];
        let b = &self.nodes[rhs];
        let result = rank(a).cmp(&rank(b)).then_with(|| match (a, b) {
            (
                Expr::Load(Node::Load {
                    field: a,
                    term: at,
                    properties: ap,
                }),
                Expr::Load(Node::Load {
                    field: b,
                    term: bt,
                    properties: bp,
                }),
            ) => (a.as_str(), at.as_str(), ap.bits()).cmp(&(b.as_str(), bt.as_str(), bp.bits())),
            (Expr::And(a), Expr::And(b)) | (Expr::Or(a), Expr::Or(b)) => a
                .iter()
                .zip(b)
                .map(|(&x, &y)| self.compare(x, y))
                .find(|o| *o != Ordering::Equal)
                .unwrap_or_else(|| a.len().cmp(&b.len())),
            (Expr::AndNot(a, b), Expr::AndNot(c, d)) => {
                self.compare(*a, *c).then_with(|| self.compare(*b, *d))
            }
            (Expr::Limit(a, n), Expr::Limit(b, m)) => self.compare(*a, *b).then_with(|| n.cmp(m)),
            _ => Ordering::Equal,
        });
        self.order.borrow_mut().insert((lhs, rhs), result);
        self.order.borrow_mut().insert((rhs, lhs), result.reverse());
        result
    }

    fn intern(&mut self, expr: Expr) -> usize {
        if let Some(&id) = self.interned.get(&expr) {
            return id;
        }

        let id = self.nodes.len();
        self.interned.insert(expr.clone(), id);
        self.nodes.push(expr);
        id
    }

    fn factors(&self, id: usize, and: bool) -> Vec<usize> {
        match &self.nodes[id] {
            Expr::And(xs) if and => xs.clone(),
            Expr::Or(xs) if !and => xs.clone(),
            _ => vec![id],
        }
    }

    fn combine(&mut self, and: bool, inputs: Vec<usize>) -> usize {
        let mut operands = Vec::new();
        let mut excluded = Vec::new();

        for id in inputs {
            for item in self.factors(id, and) {
                match &self.nodes[item] {
                    Expr::Empty if and => return self.intern(Expr::Empty),
                    Expr::Empty => {}
                    Expr::AndNot(a, b) if and => {
                        operands.extend(self.factors(*a, true));
                        excluded.push(*b);
                    }
                    _ => operands.push(item),
                }
            }
        }
        operands.sort_unstable_by(|a, b| self.compare(*a, *b));
        operands.dedup();

        // X & (X | Y) = X; X | (X & Y) = X. General subset absorption:
        // (X & Y) | (X & Y & Z) = (X & Y), and its dual.
        let factors: Vec<_> = operands.iter().map(|&id| self.factors(id, !and)).collect();
        let mut absorbed = HashSet::new();

        for i in 0..operands.len() {
            for j in 0..operands.len() {
                if i != j
                    && factors[i].len() <= factors[j].len()
                    && factors[i].iter().all(|x| {
                        factors[j]
                            .binary_search_by(|candidate| self.compare(*candidate, *x))
                            .is_ok()
                    })
                {
                    absorbed.insert(operands[j]);
                }
            }
        }
        operands.retain(|id| !absorbed.contains(id));
        let positive = match operands.len() {
            0 => self.intern(Expr::Empty),
            1 => operands[0],
            _ => self.intern(if and {
                Expr::And(operands)
            } else {
                Expr::Or(operands)
            }),
        };

        if excluded.is_empty() {
            positive
        } else {
            let negative = self.combine(false, excluded);
            self.difference(positive, negative)
        }
    }

    fn difference(&mut self, lhs: usize, rhs: usize) -> usize {
        if matches!(self.nodes[lhs], Expr::Empty) || lhs == rhs {
            return self.intern(Expr::Empty);
        }

        if matches!(self.nodes[rhs], Expr::Empty) {
            return lhs;
        }

        // (A \\ B) \\ C = A \\ (B | C).
        if let Expr::AndNot(a, b) = self.nodes[lhs] {
            let negative = self.combine(false, vec![b, rhs]);
            return self.difference(a, negative);
        }

        let required = self.factors(lhs, true);
        let alternatives = self.factors(rhs, false);

        // Every document in lhs matches a negative conjunctive clause.
        if alternatives.iter().any(|&clause| {
            self.factors(clause, true).iter().all(|x| {
                required
                    .binary_search_by(|candidate| self.compare(*candidate, *x))
                    .is_ok()
            })
        }) {
            return self.intern(Expr::Empty);
        }
        self.intern(Expr::AndNot(lhs, rhs))
    }

    fn visit(&mut self, id: NodeId, query: &QueryDag, memo: &mut [Option<usize>]) -> usize {
        if let Some(found) = memo[id.index()] {
            return found;
        }

        let result = match &query.nodes[id.index()] {
            Node::Empty => self.intern(Expr::Empty),
            load @ Node::Load { .. } => self.intern(Expr::Load(load.clone())),
            Node::And { lhs, rhs } | Node::Or { lhs, rhs } => {
                let a = self.visit(*lhs, query, memo);
                let b = self.visit(*rhs, query, memo);
                self.combine(
                    matches!(query.nodes[id.index()], Node::And { .. }),
                    vec![a, b],
                )
            }
            Node::AndNot { lhs, rhs } => {
                let a = self.visit(*lhs, query, memo);
                let b = self.visit(*rhs, query, memo);
                self.difference(a, b)
            }
            Node::Limit { input, count } => {
                let a = self.visit(*input, query, memo);
                if *count == 0 || matches!(self.nodes[a], Expr::Empty) {
                    self.intern(Expr::Empty)
                } else {
                    self.intern(Expr::Limit(a, *count))
                }
            }
        };
        memo[id.index()] = Some(result);
        result
    }

    fn lower(
        &self,
        id: usize,
        out: &mut Vec<Node>,
        interned: &mut HashMap<Node, NodeId>,
        memo: &mut [Option<NodeId>],
    ) -> NodeId {
        if let Some(found) = memo[id] {
            return found;
        }

        fn push(node: Node, out: &mut Vec<Node>, interned: &mut HashMap<Node, NodeId>) -> NodeId {
            if let Some(&id) = interned.get(&node) {
                return id;
            }

            let id = NodeId(out.len());
            interned.insert(node.clone(), id);
            out.push(node);
            id
        }

        fn balanced(
            ids: &[NodeId],
            and: bool,
            out: &mut Vec<Node>,
            interned: &mut HashMap<Node, NodeId>,
        ) -> NodeId {
            if ids.len() == 1 {
                return ids[0];
            }

            let mid = ids.len() / 2;
            let lhs = balanced(&ids[..mid], and, out, interned);
            let rhs = balanced(&ids[mid..], and, out, interned);
            push(
                if and {
                    Node::And { lhs, rhs }
                } else {
                    Node::Or { lhs, rhs }
                },
                out,
                interned,
            )
        }

        let node = match &self.nodes[id] {
            Expr::Empty => Node::Empty,
            Expr::Load(node) => node.clone(),
            Expr::And(xs) | Expr::Or(xs) => {
                let ids: Vec<_> = xs
                    .iter()
                    .map(|&x| self.lower(x, out, interned, memo))
                    .collect();
                let result = balanced(&ids, matches!(self.nodes[id], Expr::And(_)), out, interned);
                memo[id] = Some(result);

                return result;
            }
            Expr::AndNot(a, b) => Node::AndNot {
                lhs: self.lower(*a, out, interned, memo),
                rhs: self.lower(*b, out, interned, memo),
            },
            Expr::Limit(a, count) => Node::Limit {
                input: self.lower(*a, out, interned, memo),
                count: *count,
            },
        };

        let result = push(node, out, interned);
        memo[id] = Some(result);
        result
    }
}

pub(super) fn normalize(query: &QueryDag) -> QueryDag {
    let mut arena = Arena::default();
    let root = arena.visit(query.root, query, &mut vec![None; query.nodes.len()]);
    let mut nodes = Vec::new();
    let root = arena.lower(
        root,
        &mut nodes,
        &mut HashMap::new(),
        &mut vec![None; arena.nodes.len()],
    );
    QueryDag { nodes, root }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn canonical_order_does_not_depend_on_encounter_order_or_association() {
        let definitions = r#"fn q(t){load(CONTENT,t,NONE)}"#;
        for (a, b) in [
            (
                r#"q("a") & (q("b") & q("c"))"#,
                r#"(q("c") & q("a")) & q("b")"#,
            ),
            (r#"q("a") | (q("b") | q("a"))"#, r#"q("b") | q("a")"#),
            (
                r#"(q("a") & q("b")) | (q("c") & q("d"))"#,
                r#"(q("d") & q("c")) | (q("b") & q("a"))"#,
            ),
        ] {
            let a =
                normalize(&crate::query::language::evaluate(&format!("{definitions}{a}")).unwrap());
            let b =
                normalize(&crate::query::language::evaluate(&format!("{definitions}{b}")).unwrap());
            assert_eq!(
                serde_json::to_value(a).unwrap(),
                serde_json::to_value(b).unwrap()
            );
        }
    }

    #[test]
    fn bounded_rewrites_preserve_document_set_semantics() {
        use crate::query::{PostingProperties, QueryDraft};
        fn value(query: &QueryDag) -> u64 {
            let mut values: Vec<u64> = Vec::new();
            for node in &query.nodes {
                let v = match node {
                    Node::Empty => 0,
                    Node::Load { term, .. } => match term.as_str() {
                        "a" => 0xaaaa_aaaa_aaaa_aaaa,
                        "b" => 0xcccc_cccc_cccc_cccc,
                        _ => 0xf0f0_f0f0_f0f0_f0f0,
                    },
                    Node::And { lhs, rhs } => values[lhs.index()] & values[rhs.index()],
                    Node::Or { lhs, rhs } => values[lhs.index()] | values[rhs.index()],
                    Node::AndNot { lhs, rhs } => values[lhs.index()] & !values[rhs.index()],
                    Node::Limit { .. } => unreachable!(),
                };
                values.push(v);
            }
            values[query.root.index()]
        }

        for seed in 1..129u64 {
            let draft = QueryDraft::new();
            let mut queries = vec![draft.empty().unwrap()];

            for name in ["a", "b", "c"] {
                queries.push(
                    draft
                        .load("content", name, PostingProperties::NONE)
                        .unwrap(),
                );
            }

            let mut random = seed;
            for _ in 0..32 {
                random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
                let a = &queries[(random >> 8) as usize % queries.len()];
                let b = &queries[(random >> 24) as usize % queries.len()];
                let q = match random % 3 {
                    0 => a.and(b),
                    1 => a.or(b),
                    _ => a.and_not(b),
                }
                .unwrap();
                let original = q.finish();
                assert_eq!(value(&original), value(&normalize(&original)));
                queries.push(q);
            }
        }
    }
}
