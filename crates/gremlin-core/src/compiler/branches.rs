//! Nested traversals: `union()`, `choose()`, and the subqueries they share.

use super::*;

impl Compiler {
    pub(super) fn require_unsequenced(&self, step: &str) -> Result<(), QueryError> {
        if self.sequenced {
            return Err(QueryError(format!(
                "{step} with a nested traversal cannot follow order(), range(), skip(), or limit()"
            )));
        }
        Ok(())
    }

    /// Compiles an anonymous traversal into the clauses of a subquery over the current traverser.
    pub(super) fn branch(
        &mut self,
        traversal: &Value,
        step: &str,
        guard: Option<String>,
    ) -> Result<Compiler, QueryError> {
        let steps = match traversal {
            Value::Bytecode { steps, sources } if sources.is_empty() => steps,
            _ => return Err(QueryError(format!("{step} requires anonymous traversals"))),
        };
        // Each branch costs a step, so empty branches cannot multiply the query for free.
        self.nested_steps += steps.len() + 1;
        if self.nested_steps > MAX_NESTED_STEPS {
            return Err(QueryError(format!(
                "Nested traversals are limited to {MAX_NESTED_STEPS} steps in total"
            )));
        }
        let bound = self.bound.join(", ");
        let mut branch = Compiler {
            // An importing WITH cannot carry WHERE, so a second one accepts the first filter.
            clauses: format!("WITH {bound} WITH {bound} "),
            predicates: guard.into_iter().collect(),
            params: std::mem::take(&mut self.params),
            bound: self.bound.clone(),
            current: self.current.clone(),
            kind: self.kind,
            edge: self.edge.clone(),
            result_kind: self.result_kind,
            variable_index: self.variable_index,
            labels: self.labels.clone(),
            nested_steps: self.nested_steps,
            ..Compiler::new()
        };
        for instruction in steps {
            if !NESTED_STEPS.contains(&instruction.operator.as_str()) {
                return Err(QueryError(format!(
                    "Unsupported step '{}' inside {step}",
                    instruction.operator
                )));
            }
            branch.apply(instruction, &[])?;
        }
        branch.flush_predicates();
        if branch.project_edges {
            branch.close_clause();
        }
        Ok(branch)
    }

    /// Takes back the parameters and counters that a finished branch extended.
    pub(super) fn join(&mut self, branch: Compiler) {
        self.params = branch.params;
        self.variable_index = branch.variable_index;
        self.nested_steps = branch.nested_steps;
    }

    /// The branch's clauses, with a projected value bound to `value`.
    pub(super) fn branch_rows(&self, value: &str) -> String {
        if !self.tail.is_empty() {
            let projection = match &self.projection {
                Some(Projection::Unwind(expression)) => {
                    format!("UNWIND {expression} AS result WITH result")
                }
                Some(Projection::Expression(expression)) => format!("WITH {expression} AS result"),
                None => unreachable!("only is() adds a tail in a branch, and it needs a value"),
            };
            return format!(
                "{}{projection} WHERE result IS NOT NULL{} WITH result AS {value} ",
                self.clauses, self.tail
            );
        }
        match &self.projection {
            None => self.clauses.clone(),
            Some(Projection::Expression(expression)) => format!(
                "{}WITH {expression} AS {value} WHERE {value} IS NOT NULL ",
                self.clauses
            ),
            Some(Projection::Unwind(expression)) => format!(
                "{}UNWIND {expression} AS {value} WITH {value} WHERE {value} IS NOT NULL ",
                self.clauses
            ),
        }
    }

    pub(super) fn union(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        self.require_element("union()")?;
        self.require_unsequenced("union()")?;
        if instruction.args.is_empty() {
            return Err(QueryError("union() requires at least one traversal".into()));
        }
        self.close_clause();
        let branches = instruction
            .args
            .iter()
            .map(|traversal| (traversal, None))
            .collect::<Vec<_>>();
        self.combine(&branches, "union()")
    }

    pub(super) fn choose(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        self.require_element("choose()")?;
        let identity = Value::Bytecode {
            steps: Vec::new(),
            sources: Vec::new(),
        };
        let (condition, matched, otherwise) = match instruction.args.as_slice() {
            [condition @ Value::Bytecode { .. }, matched] => (condition, matched, &identity),
            [condition @ Value::Bytecode { .. }, matched, otherwise] => {
                (condition, matched, otherwise)
            }
            _ => {
                return Err(QueryError(
                    "choose() requires a condition traversal and one or two branch traversals"
                        .into(),
                ))
            }
        };
        let matches = self.condition(condition, "choose()")?;
        self.combine(
            &[
                (matched, Some(format!("{matches} > 0"))),
                (otherwise, Some(format!("{matches} = 0"))),
            ],
            "choose()",
        )
    }

    /// Replaces each traverser with the results of every branch.
    pub(super) fn combine(
        &mut self,
        branches: &[(&Value, Option<String>)],
        step: &str,
    ) -> Result<(), QueryError> {
        let value = self.fresh('u');
        let (out_vertex, in_vertex) = (format!("{value}_out"), format!("{value}_in"));
        let other_vertex = format!("{value}_other");
        let mut kind = None;
        let mut bodies = Vec::with_capacity(branches.len());
        for (traversal, guard) in branches {
            let branch = self.branch(traversal, step, guard.clone())?;
            if *kind.get_or_insert(branch.kind) != branch.kind {
                return Err(QueryError(format!(
                    "{step} branches must all return vertices, all return edges, or all return values"
                )));
            }
            let rows = branch.branch_rows(&value);
            let columns = match (branch.kind, &branch.edge) {
                (Element::Value, _) => value.clone(),
                (Element::Edge, Some(edge)) => format!(
                    "{} AS {value}, {} AS {out_vertex}, {} AS {in_vertex}",
                    branch.current, edge.out_vertex, edge.in_vertex
                ),
                _ => format!("{} AS {value}", branch.current),
            };
            // A projected value keeps its edge context, but the edge's vertices are out of scope.
            let other = match (branch.kind, &branch.edge) {
                (Element::Edge, Some(edge)) => edge.other.clone(),
                _ => None,
            };
            bodies.push((format!("{rows}RETURN {columns}"), other));
            self.join(branch);
        }
        let kind = kind.expect("at least one branch");
        // otherV() stays available when every branch knows which vertex it came from.
        let has_other = bodies.iter().all(|(_, other)| other.is_some());
        let bodies = bodies
            .into_iter()
            .map(|(body, other)| match other {
                Some(other) if has_other => format!("{body}, {other} AS {other_vertex}"),
                _ => body,
            })
            .collect::<Vec<_>>();
        let mut columns = vec![value.clone()];
        self.edge = None;
        match kind {
            Element::Vertex => self.result_kind = ResultKind::Vertex,
            Element::Edge => {
                columns.extend([out_vertex.clone(), in_vertex.clone()]);
                if has_other {
                    columns.push(other_vertex.clone());
                }
                self.result_kind = ResultKind::Edge;
                self.edge = Some(EdgeContext {
                    out_vertex,
                    in_vertex,
                    other: has_other.then_some(other_vertex),
                });
            }
            Element::Value => {
                self.result_kind = ResultKind::Property;
                self.projection = Some(Projection::Expression(value.clone()));
            }
        }
        self.clauses.push_str(&format!(
            "CALL {{ {} }} WITH {}, {} ",
            bodies.join(" UNION ALL "),
            self.bound.join(", "),
            columns.join(", ")
        ));
        self.bound.append(&mut columns);
        self.current = value;
        self.kind = kind;
        self.path_lost = true;
        self.visit();
        Ok(())
    }
}
