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
        let identity = identity();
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

    /// Replaces each traverser with the results of the first traversal that has any.
    ///
    /// Each traversal is compiled once, because compiling it for the test and again for the results
    /// would double nested ones at every level. Its results are collected, and a later traversal runs
    /// only if the earlier lists are empty, so at most one list has elements.
    pub(super) fn coalesce(&mut self, traversals: &[Value], step: &str) -> Result<(), QueryError> {
        self.require_element(step)?;
        self.require_unsequenced(step)?;
        if traversals.is_empty() {
            return Err(QueryError(format!(
                "{step} requires at least one traversal"
            )));
        }
        self.close_clause();
        let value = self.fresh('u');
        let mut kind = None;
        let mut has_other = true;
        let mut lists: Vec<String> = Vec::with_capacity(traversals.len());
        for traversal in traversals {
            let guard = (!lists.is_empty()).then(|| {
                let empty = lists.iter().map(|list| format!("size({list}) = 0"));
                empty.collect::<Vec<_>>().join(" AND ")
            });
            let branch = self.branch(traversal, step, guard)?;
            same_kind(&mut kind, branch.kind, step)?;
            let rows = branch.branch_rows(&value);
            let columns = match (branch.kind, &branch.edge) {
                (Element::Value, _) => value.clone(),
                (Element::Edge, Some(edge)) => {
                    has_other &= edge.other.is_some();
                    format!(
                        "{}, {}, {}, {}",
                        branch.current,
                        edge.out_vertex,
                        edge.in_vertex,
                        edge.other.as_deref().unwrap_or("null")
                    )
                }
                _ => branch.current.clone(),
            };
            self.join(branch);
            let list = self.fresh('w');
            self.clauses.push_str(&format!(
                "CALL {{ {rows}RETURN collect([{columns}]) AS {list} }} WITH {}, {list} ",
                self.bound.join(", ")
            ));
            self.bound.push(list.clone());
            lists.push(list);
        }
        let kind = kind.expect("at least one traversal");
        let columns = self.adopt(&value, kind, has_other);
        let assignments = columns
            .iter()
            .enumerate()
            .map(|(index, column)| format!("row[{index}] AS {column}"))
            .collect::<Vec<_>>();
        // The lists are not needed any more.
        self.bound.retain(|name| !lists.contains(name));
        self.clauses.push_str(&format!(
            "UNWIND {} AS row WITH {}, {} ",
            lists.join(" + "),
            self.bound.join(", "),
            assignments.join(", ")
        ));
        self.bound.extend(columns);
        Ok(())
    }

    /// Replaces each traverser with the same value.
    pub(super) fn constant(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        self.value()?;
        let [value] = instruction.args.as_slice() else {
            return Err(QueryError("constant() requires one value".into()));
        };
        let value = scalar(value).ok_or_else(|| {
            QueryError("constant() requires a string, boolean, or finite number".into())
        })?;
        let value = self.parameter(value);
        if self.in_tail() {
            self.tail.push_str(&format!(" WITH {value} AS result"));
        } else {
            self.projection = Some(Projection::Expression(value));
        }
        self.kind = Element::Value;
        self.result_kind = ResultKind::Property;
        self.order_keys.clear();
        Ok(())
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
            same_kind(&mut kind, branch.kind, step)?;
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
        let columns = self.adopt(&value, kind, has_other);
        self.clauses.push_str(&format!(
            "CALL {{ {} }} WITH {}, {} ",
            bodies.join(" UNION ALL "),
            self.bound.join(", "),
            columns.join(", ")
        ));
        self.bound.extend(columns);
        Ok(())
    }

    /// Continues with the results of branches, and returns the names of their columns.
    fn adopt(&mut self, value: &str, kind: Element, has_other: bool) -> Vec<String> {
        let mut columns = vec![value.to_owned()];
        self.edge = None;
        match kind {
            Element::Vertex => self.result_kind = ResultKind::Vertex,
            Element::Edge => {
                let name = |suffix| format!("{value}_{suffix}");
                let other = has_other.then(|| name("other"));
                columns.extend([name("out"), name("in")]);
                columns.extend(other.clone());
                self.result_kind = ResultKind::Edge;
                self.edge = Some(EdgeContext {
                    out_vertex: name("out"),
                    in_vertex: name("in"),
                    other,
                });
            }
            Element::Value => {
                self.result_kind = ResultKind::Property;
                self.projection = Some(Projection::Expression(value.to_owned()));
            }
        }
        self.current = value.to_owned();
        self.kind = kind;
        self.path_lost = true;
        self.visit();
        columns
    }
}

fn same_kind(kind: &mut Option<Element>, branch: Element, step: &str) -> Result<(), QueryError> {
    if *kind.get_or_insert(branch) != branch {
        return Err(QueryError(format!(
            "{step} branches must all return vertices, all return edges, or all return values"
        )));
    }
    Ok(())
}

/// A traversal without steps, which returns its traverser.
pub(super) fn identity() -> Value {
    Value::Bytecode {
        steps: Vec::new(),
        sources: Vec::new(),
    }
}
