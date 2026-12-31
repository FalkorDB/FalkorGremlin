//! Steps between vertices and edges.

use super::*;

impl Compiler {
    pub(super) fn traverse(
        &mut self,
        instruction: &Instruction,
        edge_result: bool,
    ) -> Result<(), QueryError> {
        let from = self.require_vertex(&instruction.operator)?.to_owned();
        if self.sequenced {
            return Err(QueryError(format!(
                "{}() cannot follow order(), range(), skip(), or limit()",
                instruction.operator
            )));
        }
        if instruction.args.len() > MAX_ARGUMENTS {
            return Err(QueryError(format!(
                "{} accepts at most {MAX_ARGUMENTS} labels",
                instruction.operator
            )));
        }
        let next = self.fresh_vertex();
        let edge = self.fresh('e');
        let operator = instruction.operator.as_str();
        let (start, end) = (Variable::bound(&from), Variable::new(&next));
        let (first, last) = if operator.starts_with("in") {
            (end, start)
        } else {
            (start, end)
        };
        self.clauses.push_match(Pattern::Edge {
            from: first,
            edge: Variable::new(&edge),
            to: last,
            directed: !operator.starts_with("both"),
        });
        self.project_edges = true;
        self.bound.push(edge.clone());
        self.bound.push(next.clone());

        if !instruction.args.is_empty() {
            let mut labels = Vec::with_capacity(instruction.args.len());
            for label in &instruction.args {
                let Value::String(label) = label else {
                    return Err(QueryError(format!(
                        "{} labels must be strings",
                        instruction.operator
                    )));
                };
                labels.push(label.as_str());
            }
            if !self.clauses.match_labels(&edge, &labels) {
                let labels = labels
                    .into_iter()
                    .map(|label| self.parameter(Scalar::String(label.to_owned())))
                    .collect::<Vec<_>>();
                self.predicates.push(if let [label] = labels.as_slice() {
                    format!("type({edge}) = {label}")
                } else {
                    format!("type({edge}) IN [{}]", labels.join(", "))
                });
            }
        }

        let context = if operator.starts_with("out") {
            EdgeContext {
                out_vertex: from,
                in_vertex: next.clone(),
                other: Some(next.clone()),
            }
        } else if operator.starts_with("in") {
            EdgeContext {
                out_vertex: next.clone(),
                in_vertex: from,
                other: Some(next.clone()),
            }
        } else {
            // An undirected pattern yields a self-loop once, but Gremlin's both()/bothE()
            // traverse it once in each direction.
            self.flush_predicates();
            self.project_edges = false;
            let duplicate = self.fresh('d');
            self.clauses.push_str(&format!(
                "UNWIND CASE WHEN id(startNode({edge})) = id(endNode({edge})) THEN [0, 1] ELSE [0] END AS {duplicate} WITH {} ",
                self.bound.join(", ")
            ));
            EdgeContext {
                out_vertex: format!("startNode({edge})"),
                in_vertex: format!("endNode({edge})"),
                other: Some(next.clone()),
            }
        };

        if edge_result {
            self.current = edge;
            self.kind = Element::Edge;
            self.edge = Some(context);
            self.result_kind = ResultKind::Edge;
        } else {
            self.current = next;
            self.kind = Element::Vertex;
            self.edge = None;
            self.result_kind = ResultKind::Vertex;
        }
        self.visit();
        Ok(())
    }

    pub(super) fn edge_endpoint(
        &mut self,
        instruction: &Instruction,
        out: bool,
    ) -> Result<(), QueryError> {
        self.value()?;
        if !instruction.args.is_empty() {
            return Err(QueryError(format!(
                "{} does not accept arguments",
                instruction.operator
            )));
        }
        if self.kind != Element::Edge {
            return Err(QueryError(format!(
                "{} requires an edge traverser",
                instruction.operator
            )));
        }
        let context = self.edge.take().expect("edge endpoints exist");
        let endpoint = if out {
            context.out_vertex
        } else {
            context.in_vertex
        };
        self.current = if self.bound.contains(&endpoint) {
            endpoint
        } else {
            self.bind(&endpoint)
        };
        self.kind = Element::Vertex;
        self.result_kind = ResultKind::Vertex;
        self.visit();
        Ok(())
    }

    pub(super) fn both_vertices(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        self.value()?;
        if !instruction.args.is_empty() {
            return Err(QueryError("bothV does not accept arguments".into()));
        }
        if self.kind != Element::Edge {
            return Err(QueryError("bothV requires an edge traverser".into()));
        }
        let context = self.edge.take().expect("edge endpoints exist");
        self.flush_predicates();
        self.project_edges = false;
        let side = self.fresh('d');
        self.bound.push(side.clone());
        let vertex = self.fresh_vertex();
        self.clauses.push_str(&format!(
            "UNWIND [0, 1] AS {side} WITH {}, CASE {side} WHEN 0 THEN {} ELSE {} END AS {vertex} ",
            self.bound.join(", "),
            context.out_vertex,
            context.in_vertex
        ));
        self.bound.push(vertex.clone());
        if !self.order_keys.is_empty() {
            // Keeps the out-vertex first when a later order() has ties.
            self.order_keys.push(side);
        }
        self.current = vertex;
        self.kind = Element::Vertex;
        self.result_kind = ResultKind::Vertex;
        self.visit();
        Ok(())
    }

    pub(super) fn other_vertex(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        self.value()?;
        if !instruction.args.is_empty() {
            return Err(QueryError("otherV does not accept arguments".into()));
        }
        if self.kind != Element::Edge {
            return Err(QueryError("otherV requires an edge traverser".into()));
        }
        let Some(other) = self.edge.as_ref().and_then(|edge| edge.other.clone()) else {
            return Err(QueryError(
                "otherV requires an edge reached from a vertex with outE(), inE(), or bothE()"
                    .into(),
            ));
        };
        self.edge = None;
        self.current = other;
        self.kind = Element::Vertex;
        self.result_kind = ResultKind::Vertex;
        self.visit();
        Ok(())
    }
}
