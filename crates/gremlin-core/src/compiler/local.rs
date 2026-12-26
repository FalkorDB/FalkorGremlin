//! `local()`: a nested traversal whose `order()`, range steps, `dedup()`, and `count()` see only the
//! results of one traverser.

use super::*;

impl Compiler {
    /// There is only one traversal, so unlike after `union()`, the path and labels stay known.
    pub(super) fn local(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        self.require_element("local()")?;
        self.require_unsequenced("local()")?;
        let steps = match instruction.args.as_slice() {
            [Value::Bytecode { steps, sources }] if sources.is_empty() => steps.as_slice(),
            _ => {
                return Err(QueryError(
                    "local() requires one anonymous traversal".into(),
                ))
            }
        };
        self.count_steps(steps)?;
        let steps = steps
            .iter()
            .map(|step| {
                let args = match step.operator.as_str() {
                    "count" | "order" | "limit" | "range" | "skip" | "tail" => {
                        collections::without_global(&step.args)
                    }
                    _ => &step.args,
                };
                Instruction {
                    operator: step.operator.clone(),
                    args: args.to_vec(),
                }
            })
            .collect::<Vec<_>>();
        self.close_clause();
        let base = self.bound.join(", ");
        let mut inner = self.on_same_path();
        inner.clauses = format!("WITH {base} WITH {base} ");
        let (steps, count) = match steps.split_last() {
            Some((last, steps)) if last.operator == "count" => {
                if !last.args.is_empty() {
                    return Err(QueryError("count() does not accept arguments".into()));
                }
                (steps, true)
            }
            _ => (steps.as_slice(), false),
        };
        inner.local_steps(steps)?;
        if count {
            // The number of results does not depend on their order.
            inner.sort = None;
        }
        inner.flush_window();
        inner.flush_predicates();
        if inner.project_edges {
            inner.close_clause();
        }

        if count || inner.kind == Element::Value {
            let value = inner.fresh('u');
            let rows = inner.branch_rows(&value);
            let result = if !count {
                value.clone()
            } else if inner.kind == Element::Value {
                format!("count({value}) AS {value}_count")
            } else {
                format!("count({}) AS {value}_count", inner.current)
            };
            self.join(inner);
            let name = if count {
                format!("{value}_count")
            } else {
                value
            };
            self.adopt(&name, Element::Value, false);
            self.clauses.push_str(&format!(
                "CALL {{ {rows}RETURN {result} }} WITH {base}, {name} "
            ));
            self.bound.push(name);
            return Ok(());
        }

        // Conditions of filters are not needed any more, and loops may have removed imported ones.
        let added = inner
            .bound
            .iter()
            .filter(|name| !name.starts_with('w') && !self.bound.contains(name))
            .cloned()
            .collect::<Vec<_>>();
        if added.is_empty() {
            let row = inner.fresh('n');
            self.clauses.push_str(&format!(
                "CALL {{ {}RETURN 1 AS {row} }} WITH {base} ",
                inner.clauses
            ));
        } else {
            let columns = added.join(", ");
            self.clauses.push_str(&format!(
                "CALL {{ {}RETURN {columns} }} WITH {base}, {columns} ",
                inner.clauses
            ));
        }
        self.bound.extend(added);
        // A later order() is stable, so ties keep the order in here. The traversers have no defined
        // order, because local() cannot follow order(), so the ID only keeps their results together.
        if !inner.order_keys.is_empty() {
            let input = format!("id({})", self.current);
            for key in std::iter::once(input).chain(std::mem::take(&mut inner.order_keys)) {
                if !self.order_keys.contains(&key) {
                    self.order_keys.push(key);
                }
            }
        }
        self.dedup_dropped_keys |= inner.dedup_dropped_keys;
        self.current = std::mem::take(&mut inner.current);
        self.kind = inner.kind;
        self.edge = inner.edge.take();
        self.result_kind = inner.result_kind;
        self.history = std::mem::take(&mut inner.history);
        self.labels = std::mem::take(&mut inner.labels);
        self.shifts = std::mem::take(&mut inner.shifts);
        self.simple = inner.simple;
        self.path_lost = inner.path_lost;
        self.ended_early = inner.ended_early;
        self.join(inner);
        Ok(())
    }

    fn local_steps(&mut self, steps: &[Instruction]) -> Result<(), QueryError> {
        let mut remaining = steps.iter().peekable();
        while let Some(instruction) = remaining.next() {
            match instruction.operator.as_str() {
                operator if LOOP_STEPS.contains(&operator) => {
                    self.flush_window();
                    self.repeat(instruction, &mut remaining)?;
                }
                "order" => {
                    self.flush_window();
                    let mut modulators = Vec::new();
                    while let Some(modulator) = remaining.next_if(|next| next.operator == "by") {
                        modulators.push(modulator);
                    }
                    self.order(instruction, &modulators)?;
                }
                "limit" | "range" | "skip" => {
                    let (skip, limit) = self.window_bounds(instruction)?;
                    self.window(skip, limit)?;
                }
                "tail" => {
                    let limit = self.tail_limit(instruction)?;
                    self.require_order()?;
                    self.keep_last(limit)?;
                }
                "dedup" => {
                    self.flush_window();
                    self.local_dedup(instruction)?;
                }
                _ => {
                    self.flush_window();
                    self.nested_steps(std::slice::from_ref(instruction), "local()")?;
                }
            }
        }
        Ok(())
    }

    /// Keeps one result of each kind, so how it was reached is not known any more.
    fn local_dedup(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        if self.kind == Element::Value {
            self.dedup(instruction)?;
            // More steps can follow, because the clauses apply to the projected value anyway.
            self.dedup = false;
            return Ok(());
        }
        if !instruction.args.is_empty() {
            return Err(QueryError("dedup() does not accept arguments".into()));
        }
        self.dedup_dropped_keys |= !self.order_keys.is_empty();
        self.flush_predicates();
        self.project_edges = false;
        let imported = &self.imported;
        let (kept, dropped): (Vec<_>, Vec<_>) = std::mem::take(&mut self.bound)
            .into_iter()
            .partition(|name| imported.contains(name) || *name == self.current);
        self.bound = kept;
        // Sort keys cannot use variables that are out of scope now. Without one, those after it do not
        // apply either.
        let usable = self
            .order_keys
            .iter()
            .take_while(|key| {
                !key.split(|character: char| !character.is_ascii_alphanumeric() && character != '_')
                    .any(|word| dropped.iter().any(|name| name == word))
            })
            .count();
        self.order_keys.truncate(usable);
        let bound = self.bound.join(", ");
        // The second WITH keeps later filters from binding to this clause.
        self.clauses
            .push_str(&format!("WITH DISTINCT {bound} WITH {bound} "));
        if self.edge.is_some() {
            let edge = EdgeContext {
                out_vertex: format!("startNode({})", self.current),
                in_vertex: format!("endNode({})", self.current),
                other: None,
            };
            // Labels of this edge must not use the vertices that are out of scope now.
            let bindings = self.history.iter_mut().map(|(binding, _)| binding);
            for binding in bindings.chain(self.labels.iter_mut().map(|(_, binding)| binding)) {
                if binding.variable == self.current {
                    binding.edge = Some(edge.clone());
                }
            }
            self.edge = Some(edge);
        }
        let bound = &self.bound;
        self.labels
            .retain(|(_, binding)| bound.contains(&binding.variable));
        self.path_lost = true;
        Ok(())
    }
}
