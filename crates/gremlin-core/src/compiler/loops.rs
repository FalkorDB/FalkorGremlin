//! `repeat()`, and the path filters `simplePath()` and `cyclicPath()`.

use super::branches::same_kind;
use super::*;
use std::iter::Peekable;
use std::slice::Iter;

/// Every loop adds the whole traversal to the query.
const MAX_LOOPS: i64 = 10;

/// A collected row starts with whether to go on, how often it is a result, the number of loops, and
/// the element with its edge context. The new variables follow.
const ROW_START: usize = 7;

impl Compiler {
    /// Counts bounded outgoing walks without enumerating them, when the rest of the traversal
    /// observes only the count. Each vertex carries the number of ways to reach it.
    pub(super) fn count_walks(&mut self, steps: &[Instruction]) -> Option<CompiledQuery> {
        let [start, repeat, times, tail @ .., count] = steps else {
            return None;
        };
        if start.operator != "V"
            || !start.args.is_empty()
            || repeat.operator != "repeat"
            || times.operator != "times"
            || count.operator != "count"
            || !count.args.is_empty()
        {
            return None;
        }
        let [Value::Bytecode { steps, sources }] = repeat.args.as_slice() else {
            return None;
        };
        let [hop] = steps.as_slice() else { return None };
        if !sources.is_empty() || hop.operator != "out" || !hop.args.is_empty() {
            return None;
        }
        let [bound] = times.args.as_slice() else {
            return None;
        };
        let times = window_bound(bound).filter(|times| (1..=MAX_LOOPS).contains(times))?;
        let last_edge = match tail {
            [] => None,
            [first, out, last, select]
                if first.operator == "as"
                    && out.operator == "out"
                    && last.operator == "as"
                    && select.operator == "select" =>
            {
                let ([a @ Value::String(_)], [Value::String(label)], [b @ Value::String(_)]) = (
                    first.args.as_slice(),
                    out.args.as_slice(),
                    last.args.as_slice(),
                ) else {
                    return None;
                };
                if a == b
                    || !matches!(select.args.as_slice(), [first, last] if first == a && last == b)
                {
                    return None;
                }
                Some(self.parameter(Scalar::String(label.clone())))
            }
            _ => return None,
        };

        // Each edge belongs to one source. Keep its identity through DISTINCT so parallel
        // edges contribute separately, and use a fresh MATCH for each hop to allow edge reuse.
        // reduce() keeps the accumulator an integer, including above the precision of sum().
        const ADD_WEIGHTS: &str = "reduce(total = 0, weight IN weights | total + weight)";
        let mut query = "MATCH (v0) WITH v0, 1 AS ways".to_owned();
        let hops = times + i64::from(last_edge.is_some());
        for hop in 0..hops {
            let next = hop + 1;
            query.push_str(&format!(" MATCH (v{hop})-[e{next}]->(v{next})"));
            if let Some(label) = last_edge.as_ref().filter(|_| hop == times) {
                query.push_str(&format!(" WHERE type(e{next}) = {label}"));
            }
            query.push_str(&format!(
                " WITH DISTINCT v{next}, e{next}, ways WITH v{next}, collect(ways) AS weights \
                 WITH v{next}, {ADD_WEIGHTS} AS ways"
            ));
        }
        query.push_str(&format!(
            " WITH collect(ways) AS weights RETURN {ADD_WEIGHTS}"
        ));
        Some(self.finish(query, ResultKind::Scalar, false))
    }

    /// Compiles the steps of a nested traversal.
    pub(super) fn nested_steps(
        &mut self,
        steps: &[Instruction],
        step: &str,
    ) -> Result<(), QueryError> {
        let mut remaining = steps.iter().peekable();
        while let Some(instruction) = remaining.next() {
            let operator = instruction.operator.as_str();
            if LOOP_STEPS.contains(&operator) {
                self.repeat(instruction, &mut remaining)?;
                continue;
            }
            self.nested_step(instruction, &mut remaining, step)?;
        }
        Ok(())
    }

    pub(super) fn nested_step<'a>(
        &mut self,
        instruction: &'a Instruction,
        remaining: &mut Peekable<Iter<'a, Instruction>>,
        step: &str,
    ) -> Result<(), QueryError> {
        let operator = instruction.operator.as_str();
        if operator == "as" && self.can_end_early {
            return Err(QueryError(
                "as() inside repeat() is not supported with emit() or until()".into(),
            ));
        }
        // In repeat(), the path so far is known, unless repeat() itself is nested.
        let on_path = matches!(operator, "as" | "simplePath" | "cyclicPath") && !self.nested;
        if !on_path && !NESTED_STEPS.contains(&operator) {
            return Err(QueryError(format!(
                "Unsupported step '{operator}' inside {step}"
            )));
        }
        if operator == "where" {
            self.apply(instruction, &by_modulators(remaining))
        } else {
            self.apply(instruction, &[])
        }
    }

    /// `repeat()` with its modulators before and after it.
    ///
    /// The steps are compiled once per loop. FalkorDB's variable-length paths would leave out walks
    /// that use an edge twice.
    pub(super) fn repeat<'a>(
        &mut self,
        first: &'a Instruction,
        remaining: &mut Peekable<Iter<'a, Instruction>>,
    ) -> Result<(), QueryError> {
        self.value()?;
        let Loop {
            steps,
            times,
            emit,
            until,
        } = Loop::new(first, remaining)?;
        let outer = self.loops;
        self.loops *= times;
        if self.loops > MAX_LOOPS {
            return Err(QueryError(format!(
                "Nested repeat() steps are limited to {MAX_LOOPS} loops in total"
            )));
        }
        if emit.is_some() || !until.conditions.is_empty() {
            self.loop_with_exits(steps, times, emit.as_ref(), &until)?;
        } else {
            for _ in 0..times {
                self.count_steps(steps)?;
                self.nested_steps(steps, "repeat()")?;
            }
        }
        self.loops = outer;
        Ok(())
    }

    /// Returns an error if the condition is not supported, and changes nothing else.
    fn check_condition(&mut self, condition: &Value) -> Result<(), QueryError> {
        let clauses = self.clauses.clone();
        let predicates = self.predicates.clone();
        let bound = self.bound.clone();
        let (params, project_edges) = (self.params.len(), self.project_edges);
        // The same steps may already count, so this has a limit of its own.
        let nested_steps = std::mem::take(&mut self.nested_steps);
        self.condition(condition, "repeat()")?;
        self.clauses = clauses;
        self.predicates = predicates;
        self.bound = bound;
        self.params.truncate(params);
        self.project_edges = project_edges;
        self.nested_steps = nested_steps;
        Ok(())
    }

    pub(super) fn count_steps(&mut self, steps: &[Instruction]) -> Result<(), QueryError> {
        self.nested_steps += steps.len() + 1;
        if self.nested_steps > MAX_NESTED_STEPS {
            return Err(QueryError(format!(
                "Nested traversals are limited to {MAX_NESTED_STEPS} steps in total, where repeat() counts its steps once per loop"
            )));
        }
        Ok(())
    }

    /// A compiler for a subquery that continues the path of its traverser. The caller sets how the
    /// clauses start, and takes the parameters back with `join()`.
    pub(super) fn on_same_path(&mut self) -> Compiler {
        Compiler {
            params: std::mem::take(&mut self.params),
            bound: self.bound.clone(),
            current: self.current.clone(),
            kind: self.kind,
            edge: self.edge.clone(),
            result_kind: self.result_kind,
            variable_index: self.variable_index,
            history: self.history.clone(),
            labels: self.labels.clone(),
            simple: self.simple,
            path_lost: self.path_lost,
            shifts: self.shifts.clone(),
            ended_early: self.ended_early,
            imported: self.bound.clone(),
            can_end_early: self.can_end_early,
            nested_steps: self.nested_steps,
            nested: self.nested,
            loops: self.loops,
            max_results: self.max_results,
            is_write: self.is_write,
            ..Compiler::new()
        }
    }

    /// Collects the traversers after every loop, with whether they go on and how often they are
    /// results. The next loop starts from those that go on.
    fn loop_with_exits(
        &mut self,
        steps: &[Instruction],
        times: i64,
        emit: Option<&Emit>,
        until: &Until,
    ) -> Result<(), QueryError> {
        self.require_unsequenced("repeat() with emit() or until()")?;
        self.require_element("repeat() with emit() or until()")?;
        // Conditions of earlier filters are not needed any more.
        self.flush_predicates();
        self.bound.retain(|name| !name.starts_with('w'));
        self.close_clause();
        let base = self.bound.join(", ");
        let start = self.history.len();
        let mut inner = self.on_same_path();
        inner.can_end_early = true;
        let emit_first = emit.filter(|emit| emit.first);
        let emit_after = emit.filter(|emit| !emit.first);
        // Traversers can also end before the first loop.
        let ends_at_start = emit_first.is_some() || (until.first && !until.conditions.is_empty());
        let from = i64::from(!ends_at_start);
        let mut lists: Vec<String> = Vec::new();
        let mut kind = None;
        let mut has_other = true;
        let mut simple = self.simple;
        let mut ends = Vec::new();
        for depth in from..=times {
            inner.clauses = match lists.last() {
                Some(list) => {
                    let row = inner.fresh('r');
                    let columns = inner.bound[self.bound.len()..].iter().enumerate();
                    let columns = columns
                        .map(|(index, name)| format!(", {row}[{}] AS {name}", index + ROW_START))
                        .collect::<String>();
                    format!("WITH {base}, {list} UNWIND {list} AS {row} WITH {base}, {row} WHERE {row}[0] WITH {base}{columns} ")
                }
                None => format!("WITH {base} WITH {base} "),
            };
            if depth > 0 {
                inner.count_steps(steps)?;
                inner.nested_steps(steps, "repeat()")?;
                inner.require_element("repeat() with emit() or until()")?;
                inner.flush_predicates();
                inner.bound.retain(|name| !name.starts_with('w'));
                if depth == from {
                    simple = inner.simple;
                }
            }
            same_kind(&mut kind, inner.kind, "repeat() with emit() or until()")?;
            ends.push(inner.history.len());

            let columns = inner.bound[self.bound.len()..].join(", ");
            let last = depth == times;
            if last && times == 1 {
                // No other loop may compile these conditions, so check them here.
                for condition in until
                    .conditions
                    .iter()
                    .chain(emit.and_then(|emit| emit.condition.as_ref()))
                {
                    inner.check_condition(condition)?;
                }
            }
            let ended = match (last, until.conditions.as_slice()) {
                (true, _) => "true".to_owned(),
                (false, []) => "false".into(),
                (false, _) if depth == 0 && !until.first => "false".into(),
                (false, conditions) => {
                    let mut terms = Vec::with_capacity(conditions.len());
                    for condition in conditions {
                        terms.push(format!("{} > 0", inner.condition(condition, "until()")?));
                    }
                    format!("({})", terms.join(" OR "))
                }
            };
            let mut emitted = |emit: Option<&Emit>| match emit {
                None => Ok("false".to_owned()),
                Some(Emit {
                    condition: None, ..
                }) => Ok("true".into()),
                Some(Emit {
                    condition: Some(condition),
                    ..
                }) => Ok(format!("{} > 0", inner.condition(condition, "emit()")?)),
            };
            let number = |condition: &str| format!("CASE WHEN {condition} THEN 1 ELSE 0 END");
            // A traverser that ends is not emitted by the same check. With until() before repeat()
            // and emit() after it, these are two checks, and it can be a result twice.
            let results = if until.first {
                let before = if last {
                    "false".into()
                } else {
                    emitted(emit_first)?
                };
                let after = if depth > 0 {
                    emitted(emit_after)?
                } else {
                    "false".into()
                };
                format!(
                    "{} + {}",
                    number(&after),
                    number(&format!("{ended} OR {before}"))
                )
            } else {
                let checks = if last {
                    "true".into()
                } else {
                    let after = if depth > 0 {
                        emitted(emit_after)?
                    } else {
                        "false".into()
                    };
                    format!("{ended} OR {after} OR {}", emitted(emit_first)?)
                };
                number(&checks)
            };
            inner.flush_predicates();
            let context = match &inner.edge {
                Some(edge) if inner.kind == Element::Edge => {
                    has_other &= edge.other.is_some();
                    [
                        edge.out_vertex.clone(),
                        edge.in_vertex.clone(),
                        edge.other.clone().unwrap_or_else(|| "null".into()),
                    ]
                }
                _ => ["null", "null", "null"].map(String::from),
            };
            let list = inner.fresh('w');
            let separator = if columns.is_empty() { "" } else { ", " };
            let earlier = lists
                .iter()
                .map(|list| format!(", {list}"))
                .collect::<String>();
            self.clauses.push_str(&format!(
                "CALL {{ {}RETURN collect([NOT {ended}, {results}, {depth}, {}, {}{separator}{columns}]) AS {list} }} WITH {base}{earlier}, {list} ",
                inner.clauses,
                inner.current,
                context.join(", ")
            ));
            // The next loop starts from the columns alone.
            inner.bound.retain(|name| !name.starts_with('w'));
            lists.push(list);
        }

        let path_lost = inner.path_lost;
        let depth = inner.fresh('n');
        let value = inner.fresh('u');
        let added = inner.bound.split_off(self.bound.len());
        let mut history = std::mem::take(&mut inner.history);
        let mut shifts = std::mem::take(&mut inner.shifts);
        self.join(inner);
        let kind = kind.expect("at least one loop");
        let elements = self.adopt(&value, kind, has_other);
        let columns = elements
            .iter()
            .enumerate()
            .map(|(index, name)| format!("row[{}] AS {name}", index + 3))
            .chain(
                added
                    .iter()
                    .enumerate()
                    .map(|(index, name)| format!("row[{}] AS {name}", index + ROW_START)),
            )
            .collect::<Vec<_>>();
        self.clauses.push_str(&format!(
            "UNWIND {} AS row UNWIND range(1, row[1]) AS copy WITH {base}, row[2] AS {depth}, {} ",
            lists.join(" + "),
            columns.join(", ")
        ));
        for (index, (binding, _)) in history.iter_mut().enumerate().skip(start) {
            let loops = from + ends.partition_point(|end| *end <= index) as i64;
            if loops > from.max(1) || from == 0 {
                let present = format!("{depth} >= {loops}");
                binding.present = Some(match binding.present.take() {
                    // The inner condition is null without this loop.
                    Some(inner) => format!("{present} AND {inner}"),
                    None => present,
                });
            }
        }
        shifts.push((history.len(), (history.len() - start) / times as usize));
        self.bound.push(depth);
        self.bound.extend(elements);
        self.bound.extend(added);
        self.history = history;
        self.shifts = shifts;
        self.simple = simple;
        self.path_lost = path_lost;
        self.ended_early = true;
        Ok(())
    }

    /// Keeps traversers that have not visited any element twice.
    pub(super) fn simple_path(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        let repeated = self.repeated_elements(instruction)?;
        self.simple = self.history.len();
        for (present, equal) in repeated {
            self.predicates.push(match (present, equal) {
                (None, None) => "false".into(),
                (None, Some((first, second))) => format!("id({first}) <> id({second})"),
                (Some(present), None) => format!("NOT ({present})"),
                (Some(present), Some((first, second))) => {
                    format!("(NOT ({present}) OR id({first}) <> id({second}))")
                }
            });
        }
        Ok(())
    }

    /// Keeps traversers that have visited an element twice.
    pub(super) fn cyclic_path(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        let repeated = self.repeated_elements(instruction)?;
        if repeated.contains(&(None, None)) {
            return Ok(());
        }
        let equal = repeated
            .into_iter()
            .map(|(present, equal)| {
                let equal = equal.map(|(first, second)| format!("id({first}) = id({second})"));
                match (present, equal) {
                    (Some(present), Some(equal)) => format!("({present} AND {equal})"),
                    (present, equal) => present.or(equal).expect("one of them is known"),
                }
            })
            .collect::<Vec<_>>();
        self.predicates.push(if equal.is_empty() {
            "false".into()
        } else {
            format!("({})", equal.join(" OR "))
        });
        Ok(())
    }

    /// The pairs of elements on the path that could be the same, without those that an earlier
    /// `simplePath()` has compared. Each has a condition if not all paths have both elements, and
    /// two variables unless it is the same one.
    fn repeated_elements(&self, instruction: &Instruction) -> Result<Vec<Repeated>, QueryError> {
        let step = &instruction.operator;
        self.require_element(&format!("{step}()"))?;
        if !instruction.args.is_empty() {
            return Err(QueryError(format!("{step}() does not accept arguments")));
        }
        if self.path_lost || self.nested {
            return Err(QueryError(format!(
                "{step}() requires a known path, so it cannot follow union(), choose(), coalesce(), optional(), fold(), or as() directly after repeat() with emit() or until(), or be inside another nested traversal than repeat()"
            )));
        }
        let mut pairs = Vec::new();
        for (index, (second, _)) in self.history.iter().enumerate().skip(self.simple) {
            for (first, _) in &self.history[..index] {
                if first.kind == second.kind {
                    let present = [&first.present, &second.present]
                        .into_iter()
                        .flatten()
                        .cloned()
                        .collect::<Vec<_>>();
                    pairs.push((
                        (!present.is_empty()).then(|| present.join(" AND ")),
                        (first.variable != second.variable)
                            .then(|| (first.variable.clone(), second.variable.clone())),
                    ));
                }
            }
        }
        Ok(pairs)
    }
}

/// Whether both elements are on the path, and their variables.
type Repeated = (Option<String>, Option<(String, String)>);

/// A `repeat()` step with its modulators.
pub(super) struct Loop<'a> {
    steps: &'a [Instruction],
    times: i64,
    emit: Option<Emit>,
    until: Until,
}

struct Emit {
    /// Before `repeat()`, so that it also applies before the first loop.
    first: bool,
    condition: Option<Value>,
}

/// `times()`, or `until()` with a limit.
struct Until {
    /// Before `repeat()`, so that it also applies before the first loop.
    first: bool,
    conditions: Vec<Value>,
}

impl<'a> Loop<'a> {
    /// Whether the results include every traverser that enters the loop. `result` tells whether a
    /// condition always holds, and `body` whether steps keep every traverser.
    pub(super) fn keeps(
        &self,
        result: impl Fn(&Value) -> bool,
        body: impl Fn(&[Instruction]) -> bool,
    ) -> bool {
        let emitted = self
            .emit
            .as_ref()
            .is_some_and(|emit| emit.first && emit.condition.as_ref().is_none_or(&result));
        let ended = self.until.first && self.until.conditions.iter().any(&result);
        emitted || ended || body(self.steps)
    }

    /// Like TinkerPop, takes the modulators up to the first one that this `repeat()` already has.
    pub(super) fn new(
        first: &'a Instruction,
        remaining: &mut Peekable<Iter<'a, Instruction>>,
    ) -> Result<Self, QueryError> {
        let mut steps = None;
        let mut emit = None;
        let mut until = None;
        let mut next = Some(first);
        while let Some(instruction) = next {
            let first = steps.is_none();
            match instruction.operator.as_str() {
                "repeat" => steps = Some(anonymous(&instruction.args, "repeat()")?),
                "emit" => {
                    let condition = match instruction.args.as_slice() {
                        [] => None,
                        [condition @ Value::Bytecode { .. }] => Some(condition.clone()),
                        _ => {
                            return Err(QueryError(
                                "emit() supports no arguments, or one traversal".into(),
                            ))
                        }
                    };
                    emit = Some(Emit { first, condition });
                }
                "times" => {
                    let limit = match instruction.args.as_slice() {
                        [times] => window_bound(times),
                        _ => None,
                    };
                    let until_limit = Until {
                        first,
                        conditions: vec![],
                    };
                    until = Some((until_limit, limit));
                }
                _ => {
                    let (conditions, limit) = until_limit(&instruction.args)?;
                    until = Some((Until { first, conditions }, limit));
                }
            }
            next = remaining.next_if(|next| match next.operator.as_str() {
                "repeat" => steps.is_none(),
                "emit" => emit.is_none(),
                "times" | "until" => until.is_none(),
                _ => false,
            });
        }
        let (Some(steps), Some((until, limit))) = (steps, until) else {
            return Err(QueryError(
                "repeat() requires times(), or until() with a limit, directly before or after it"
                    .into(),
            ));
        };
        let times = limit
            .filter(|times| (1..=MAX_LOOPS).contains(times))
            .ok_or_else(|| {
                QueryError(format!(
                    "times() and loops().is() require an integer from 1 to {MAX_LOOPS}"
                ))
            })?;
        Ok(Self {
            steps,
            times,
            emit,
            until,
        })
    }
}

fn anonymous<'a>(args: &'a [Value], step: &str) -> Result<&'a [Instruction], QueryError> {
    match args {
        [Value::Bytecode { steps, sources }] if sources.is_empty() => Ok(steps),
        _ => Err(QueryError(format!(
            "{step} requires one anonymous traversal"
        ))),
    }
}

/// Splits `or(condition, loops().is(n))`, or the same with an infix `or()`, into the conditions and
/// the limit. FalkorDB cannot loop without a limit.
fn until_limit(args: &[Value]) -> Result<(Vec<Value>, Option<i64>), QueryError> {
    let steps = anonymous(args, "until()")?;
    let terms = match steps {
        [or] if or.operator == "or" => or.args.clone(),
        _ => steps
            .split(|step| step.operator == "or" && step.args.is_empty())
            .map(|steps| Value::Bytecode {
                steps: steps.to_vec(),
                sources: vec![],
            })
            .collect(),
    };
    let mut limits = Vec::new();
    let mut conditions = Vec::new();
    for term in terms {
        match &term {
            Value::Bytecode { steps, sources } if sources.is_empty() => match steps.as_slice() {
                [loops, is]
                    if loops.operator == "loops"
                        && loops.args.is_empty()
                        && is.operator == "is" =>
                {
                    limits.push(match is.args.as_slice() {
                        [limit] => window_bound(limit),
                        _ => None,
                    });
                }
                _ => conditions.push(term),
            },
            _ => return Err(QueryError("until() requires traversals".into())),
        }
    }
    match limits.as_slice() {
        [limit] => Ok((conditions, *limit)),
        _ => Err(QueryError(
            "until() requires one limit, as in until(or(condition, loops().is(n)))".into(),
        )),
    }
}
