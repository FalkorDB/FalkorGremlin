//! Steps that work on the whole result: `dedup()`, `order()`, paging, and `count()`.

use super::*;
use crate::result_tag::{LIST, VALUE};

impl Compiler {
    pub(super) fn dedup(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        self.value()?;
        if !instruction.args.is_empty() {
            return Err(QueryError("dedup() does not accept arguments".into()));
        }
        if matches!(self.result_kind, ResultKind::Entry | ResultKind::Object) {
            return Err(QueryError(
                "dedup() supports only single values after unfold() or select(keys)".into(),
            ));
        }
        if self.nested_maps && self.result_kind == ResultKind::Select {
            return Err(QueryError(
                "dedup() is unsupported on maps with valueMap() or elementMap() in by()".into(),
            ));
        }
        self.dedup = true;
        self.dedup_dropped_keys |= !self.order_keys.is_empty();
        let columns = self.result_columns();
        if self.kind == Element::Value {
            if self.result_kind == (ResultKind::Properties { edge: true }) {
                // Edge properties are equal if their keys and values are, whatever their edges.
                self.tail
                    .push_str(" WITH [0, result[1], result[2]] AS result");
            }
            // DISTINCT treats 1 and 1.0 as equal, but Gremlin does not.
            let types = match self.result_kind {
                ResultKind::Property => value_types("result"),
                ResultKind::ValueMap { .. } => {
                    format!("[entry IN result | {}]", value_types("entry[1]"))
                }
                ResultKind::Properties { .. } => value_types("result[2]"),
                ResultKind::Select | ResultKind::Path => {
                    format!("[entry IN result | {}]", object_types("entry[1]"))
                }
                _ => "typeOf(result)".to_owned(),
            };
            self.tail.push_str(&format!(
                " WITH DISTINCT result, {types} AS result_type WITH result"
            ));
        } else {
            self.tail.push_str(&format!(" WITH DISTINCT {columns}"));
        }
        Ok(())
    }

    pub(super) fn result_columns(&self) -> &'static str {
        if self.result_kind == ResultKind::Edge {
            "result, in_vertex, out_vertex"
        } else {
            "result"
        }
    }

    /// Whether the next clause applies to the projected `result` instead of the bound variables.
    pub(super) fn in_tail(&self) -> bool {
        self.projection.is_some() || self.dedup
    }

    /// Applies ordering or pagination to the current traversers.
    ///
    /// Later filters, projections, and DISTINCT rely on FalkorDB streaming rows in order. Cypher
    /// does not guarantee that, so the integration suite checks it against the pinned image.
    pub(super) fn sequence(&mut self, suffix: &str) {
        self.sequenced = true;
        if self.in_tail() {
            let columns = self.result_columns();
            self.tail.push_str(&format!(" WITH {columns}{suffix}"));
        } else {
            self.flush_predicates();
            self.project_edges = false;
            let bound = self.bound.join(", ");
            // The second WITH keeps later filters from binding to this clause.
            self.clauses
                .push_str(&format!("WITH {bound}{suffix} WITH {bound} "));
        }
    }

    pub(super) fn window_clause(&mut self, window: Window) -> String {
        let mut clause = String::new();
        if window.skip > 0 {
            clause.push_str(&format!(
                " SKIP {}",
                self.parameter(Scalar::Long(window.skip))
            ));
        }
        if let Some(limit) = window.limit {
            clause.push_str(&format!(" LIMIT {}", self.parameter(Scalar::Long(limit))));
        }
        clause
    }

    /// Emits the pending order() and range steps.
    pub(super) fn flush_window(&mut self) {
        let sort = self.sort.take();
        let window = self.window.take();
        let top_rows = window.is_some_and(|window| {
            window
                .limit
                .is_some_and(|limit| window.skip.saturating_add(limit) <= MAX_TOP_ROWS)
        });
        let window = window.map(|window| self.window_clause(window));
        match (sort, window) {
            (Some(sort), Some(window)) if top_rows => {
                self.window_barrier();
                self.sequence(&format!("{sort}{window}"));
            }
            (sort, window) => {
                if let Some(sort) = sort {
                    self.sequence(&sort);
                }
                if let Some(window) = window {
                    self.window_barrier();
                    self.sequence(&window);
                }
            }
        }
    }

    fn window_barrier(&mut self) {
        if self.in_tail() {
            self.tail.push_str(&format!(" {WINDOW_BARRIER}"));
        } else {
            self.flush_predicates();
            let bound = self.bound.join(", ");
            self.clauses
                .push_str(&format!("WITH {bound} {WINDOW_BARRIER} "));
        }
    }

    pub(super) fn order(
        &mut self,
        instruction: &Instruction,
        modulators: &[&Instruction],
    ) -> Result<(), QueryError> {
        self.value()?;
        if !instruction.args.is_empty() {
            return Err(QueryError("order() does not accept arguments".into()));
        }
        if matches!(
            self.result_kind,
            ResultKind::ValueMap { .. }
                | ResultKind::ElementMap { .. }
                | ResultKind::Properties { .. }
                | ResultKind::Select
                | ResultKind::Object
                | ResultKind::Path
        ) {
            return Err(QueryError(
                "order() requires elements, single values, or map entries".into(),
            ));
        }
        if self.dedup_dropped_keys && self.kind != Element::Value {
            return Err(QueryError(
                "order() cannot follow an earlier order() and dedup()".into(),
            ));
        }
        let variable = if self.in_tail() {
            "result".to_owned()
        } else {
            self.current.clone()
        };
        let mut keys = Vec::new();
        let mut required = Vec::new();
        if modulators.is_empty() {
            self.order_key(&variable, &[], &mut keys, &mut required)?;
        }
        for modulator in modulators {
            self.order_key(&variable, &modulator.args, &mut keys, &mut required)?;
        }
        if self.kind == Element::Value && self.result_kind != ResultKind::Entry {
            // Element sort keys are out of scope after a projection, and equal values are ties.
            self.order_keys.clear();
        }
        // order() is stable, so earlier keys, including their id tie-breakers, break ties.
        keys.append(&mut self.order_keys);
        if self.kind != Element::Value {
            // FalkorDB's sort is not stable; the id makes pagination deterministic.
            let id = format!("id({variable})");
            if !keys.contains(&id) {
                keys.push(id);
            }
        }
        self.order_keys.clone_from(&keys);
        // Gremlin drops traversers for which a by() modulator produces nothing.
        if !required.is_empty() {
            if self.in_tail() {
                let columns = self.result_columns();
                self.tail
                    .push_str(&format!(" WITH {columns} WHERE {}", required.join(" AND ")));
            } else {
                self.predicates.append(&mut required);
            }
        }
        self.ordered = true;
        self.sequenced = true;
        self.sort = Some(format!(" ORDER BY {}", keys.join(", ")));
        Ok(())
    }

    /// Adds the sort keys for one `by()` modulator, or for the traverser itself without arguments.
    pub(super) fn order_key(
        &self,
        variable: &str,
        args: &[Value],
        keys: &mut Vec<String>,
        required: &mut Vec<String>,
    ) -> Result<(), QueryError> {
        let (projection, direction) = match args {
            [Value::Order(order)] => (None, *order),
            [] => (None, Order::Asc),
            [projection] => (Some(projection), Order::Asc),
            [projection, Value::Order(order)] => (Some(projection), *order),
            _ => {
                return Err(QueryError(
                    "order().by() supports a property key, T.id, or T.label with Order.asc or Order.desc".into(),
                ))
            }
        };
        let direction = match direction {
            Order::Asc => "",
            Order::Desc => " DESC",
        };
        let is_value = self.kind == Element::Value;
        let expression = match projection {
            Some(Value::Column(column)) if self.result_kind == ResultKind::Entry => {
                self.entry_value(*column)?
            }
            None if self.result_kind == ResultKind::Entry => {
                return Err(QueryError(
                    "order() of map entries requires by(keys) or by(values)".into(),
                ))
            }
            None if is_value => variable.to_owned(),
            Some(_) if is_value => {
                return Err(QueryError(
                    "order().by() projections require an element traverser".into(),
                ))
            }
            None | Some(Value::Token(Token::Id)) => {
                keys.push(format!("id({variable}){direction}"));
                return Ok(());
            }
            Some(Value::Token(Token::Label)) => {
                let label = if self.kind == Element::Edge {
                    format!("type({variable})")
                } else {
                    format!("coalesce(head(labels({variable})), '')")
                };
                keys.push(format!("{label}{direction}"));
                return Ok(());
            }
            Some(Value::String(key)) => {
                let expression = format!("{variable}.{}", cypher_identifier(key)?);
                required.push(format!("{expression} IS NOT NULL"));
                expression
            }
            Some(_) => {
                return Err(QueryError(
                    "order().by() supports a property key, T.id, or T.label with Order.asc or Order.desc".into(),
                ))
            }
        };
        // FalkorDB sorts strings before booleans before numbers; Gremlin sorts booleans, then
        // numbers, then strings, so mixed-type values need an explicit rank.
        keys.push(format!(
            "CASE typeOf({expression}) WHEN 'Boolean' THEN 0 WHEN 'Integer' THEN 1 WHEN 'Float' THEN 1 WHEN 'String' THEN 2 ELSE 3 END{direction}"
        ));
        keys.push(format!("{expression}{direction}"));
        Ok(())
    }

    /// The number of skipped traversers and the limit of `limit()`, `range()`, or `skip()`.
    pub(super) fn window_bounds(
        &self,
        instruction: &Instruction,
    ) -> Result<(i64, Option<i64>), QueryError> {
        let step = instruction.operator.as_str();
        let invalid = || {
            QueryError(if step == "range" {
                "range() requires integers low and high with 0 <= low <= high, or high -1 for no upper bound".into()
            } else {
                format!("{step}() requires one non-negative integer")
            })
        };
        let bound = |value| window_bound(value).ok_or_else(invalid);
        let (skip, limit) = match (step, instruction.args.as_slice()) {
            ("limit", [limit]) => (0, Some(bound(limit)?)),
            ("skip", [skip]) => (bound(skip)?, None),
            ("range", [low, Value::Int(-1) | Value::Long(-1)]) => (bound(low)?, None),
            ("range", [low, high]) => {
                let (low, high) = (bound(low)?, bound(high)?);
                (low, Some(high - low))
            }
            _ => return Err(invalid()),
        };
        if let Some(limit) = limit {
            if limit < 0 {
                return Err(invalid());
            }
            if !self.is_write && limit > self.max_results as i64 {
                let arguments = if step == "range" {
                    format!("{skip}, {}", skip + limit)
                } else {
                    limit.to_string()
                };
                return Err(QueryError(format!(
                    "{step}({arguments}) exceeds the configured maximum of {} results",
                    self.max_results
                )));
            }
        }
        Ok((skip, limit))
    }

    pub(super) fn require_order(&self) -> Result<(), QueryError> {
        if self.ordered {
            return Ok(());
        }
        Err(QueryError(
            "tail() requires an earlier order(), because the last results are otherwise unspecified"
                .into(),
        ))
    }

    pub(super) fn tail_limit(&self, instruction: &Instruction) -> Result<i64, QueryError> {
        let limit = match instruction.args.as_slice() {
            [] => Some(1),
            [limit] => window_bound(limit),
            _ => None,
        }
        .ok_or_else(|| QueryError("tail() accepts one non-negative integer".into()))?;
        if !self.is_write && limit > self.max_results as i64 {
            return Err(QueryError(format!(
                "tail({limit}) exceeds the configured maximum of {} results",
                self.max_results
            )));
        }
        Ok(limit)
    }

    /// `tail()`. Relies on rows that stream in order, like the steps after `sequence()`.
    pub(super) fn keep_last(&mut self, limit: i64) -> Result<(), QueryError> {
        self.value()?;
        if limit == 0 {
            return self.window(0, Some(0));
        }
        if self.window.is_none() && limit <= MAX_TOP_ROWS {
            if let Some(sort) = self.sort.take() {
                // The first rows in reverse order, so that FalkorDB does not hold all of them.
                let reversed = self
                    .order_keys
                    .iter()
                    .map(|key| match key.strip_suffix(" DESC") {
                        Some(key) => key.to_owned(),
                        None => format!("{key} DESC"),
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                let limit = self.parameter(Scalar::Long(limit));
                self.window_barrier();
                self.sequence(&format!(" ORDER BY {reversed} LIMIT {limit}"));
                self.sequence(&sort);
                return Ok(());
            }
        }
        self.flush_window();
        let limit = self.parameter(Scalar::Long(-limit));
        let in_tail = self.in_tail();
        let columns = if in_tail {
            self.result_columns().to_owned()
        } else {
            self.flush_predicates();
            self.project_edges = false;
            self.bound.join(", ")
        };
        let assignments = columns
            .split(", ")
            .enumerate()
            .map(|(index, column)| format!("row[{index}] AS {column}"))
            .collect::<Vec<_>>()
            .join(", ");
        // The second WITH keeps later filters from binding to this clause.
        let clause = format!(
            "WITH collect([{columns}]) AS rows UNWIND rows[{limit}..] AS row WITH {assignments} WITH {columns}"
        );
        if in_tail {
            self.tail.push_str(&format!(" {clause}"));
        } else {
            self.clauses.push_str(&format!("{clause} "));
        }
        Ok(())
    }

    /// Narrows the pending window; consecutive range steps apply to each other's output.
    pub(super) fn window(&mut self, skip: i64, limit: Option<i64>) -> Result<(), QueryError> {
        self.value()?;
        let current = self.window.unwrap_or(Window {
            skip: 0,
            limit: None,
        });
        let available = current.limit.map(|limit| (limit - skip).max(0));
        self.window = Some(Window {
            skip: current.skip.saturating_add(skip),
            limit: match (available, limit) {
                (Some(available), Some(limit)) => Some(available.min(limit)),
                (available, limit) => available.or(limit),
            },
        });
        Ok(())
    }

    pub(super) fn count(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        self.value()?;
        if !instruction.args.is_empty() {
            return Err(QueryError("count() does not accept arguments".into()));
        }
        self.count = true;
        self.terminal = true;
        Ok(())
    }

    pub(super) fn fold(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        self.value()?;
        if !instruction.args.is_empty() {
            return Err(QueryError("fold() does not accept arguments".into()));
        }
        self.output = Output::List;
        self.terminal = true;
        Ok(())
    }

    pub(super) fn reduce(
        &mut self,
        instruction: &Instruction,
        reduce: Reduce,
    ) -> Result<(), QueryError> {
        let step = &instruction.operator;
        self.value()?;
        if !instruction.args.is_empty() {
            return Err(QueryError(format!("{step}() does not accept arguments")));
        }
        if self.kind != Element::Value
            || !matches!(self.result_kind, ResultKind::Scalar | ResultKind::Property)
        {
            return Err(QueryError(format!(
                "{step}() requires values, such as those from values() or id()"
            )));
        }
        self.result_kind = ResultKind::Reduce(reduce);
        self.terminal = true;
        Ok(())
    }

    /// Counts all vertices or edges, or those with a label. FalkorDB answers this from its
    /// statistics, but only if nothing comes between MATCH and RETURN.
    pub(super) fn count_elements(&self, steps: &[Instruction]) -> Option<CompiledQuery> {
        let (start, filter, count) = match steps {
            [start, count] => (start, None, count),
            [start, filter, count] => (start, Some(filter), count),
            _ => return None,
        };
        if !start.args.is_empty() || !collections::is_global_count(count) {
            return None;
        }
        let mut compiler = Self::new();
        compiler.start(start).ok()?;
        if let Some(filter) = filter {
            match (filter.operator.as_str(), filter.args.as_slice()) {
                ("hasLabel", _) | ("has", [Value::Token(Token::Label), _]) => {
                    compiler.apply(filter, &[]).ok()?;
                }
                _ => return None,
            }
        }
        // A label that does not fit in the pattern is a predicate.
        if !compiler.predicates.is_empty() {
            return None;
        }
        compiler.max_results = self.max_results;
        let query = format!("{}RETURN count({})", compiler.clauses, compiler.current);
        Some(compiler.finish(query, ResultKind::Scalar, false))
    }

    /// `group()` and `groupCount()`. Each traverser becomes a `[key, value]` pair of tagged objects,
    /// which `group_clause` combines.
    /// Counts of plain values use `count_values()` instead.
    pub(super) fn group(
        &mut self,
        instruction: &Instruction,
        modulators: &[&Instruction],
    ) -> Result<(), QueryError> {
        let step = instruction.operator.as_str();
        self.value()?;
        if !instruction.args.is_empty() {
            return Err(QueryError(format!(
                "{step}() with a side-effect key is unsupported"
            )));
        }
        let counts = step == "groupCount";
        if modulators.len() > if counts { 1 } else { 2 } {
            return Err(QueryError(format!("{step}() has too many by() modulators")));
        }
        let mut modulators = modulators.iter().map(|by| by.args.as_slice());
        let key = modulators.next().unwrap_or(&[]);
        let value = modulators.next().unwrap_or(&[]);
        let count = matches!(value, [Value::Bytecode { steps, sources }]
            if sources.is_empty() && matches!(steps.as_slice(), [step] if collections::is_global_count(step)));
        self.terminal = true;
        if self.kind == Element::Value {
            if !matches!(self.result_kind, ResultKind::Scalar | ResultKind::Property)
                || !key.is_empty()
                || !(value.is_empty() || count)
            {
                return Err(QueryError(format!(
                    "{step}() of values supports no by() except by(count()) for the values of a group"
                )));
            }
            if counts || count {
                self.count_values();
            } else {
                self.tail.push_str(&format!(
                    " WITH [[{VALUE}, result], [{VALUE}, result]] AS result"
                ));
                self.entry = (Shape::Value, Shape::ValueList);
                self.combine_entries(Grouping::Collect);
            }
            return Ok(());
        }

        let binding = Binding {
            present: None,
            variable: self.current.clone(),
            kind: self.kind,
            edge: self.edge.clone(),
        };
        if let ([Value::String(_) | Value::Token(_)], true) = (key, counts || count) {
            let tagged = self.modulated(&binding, key)?;
            let plain = tagged
                .strip_prefix(&format!("[{VALUE}, "))
                .and_then(|key| key.strip_suffix(']'))
                .expect("a property, an ID, or a label is a tagged value");
            self.projection = Some(Projection::Expression(plain.to_owned()));
            self.kind = Element::Value;
            self.edge = None;
            self.count_values();
            return Ok(());
        }
        let mut nested = false;
        let (key, key_shape) = match key {
            [Value::Bytecode { steps, sources }] if sources.is_empty() => {
                nested = true;
                let (key, shape) = self.by_traversal(steps)?;
                if self.nested_maps {
                    return Err(QueryError(format!(
                        "valueMap() and elementMap() cannot make the keys of {step}()"
                    )));
                }
                self.predicates.push(format!("{key} IS NOT NULL"));
                (key, shape)
            }
            // Leaves out elements without the property.
            key => (self.modulated(&binding, key)?, Shape::of_modulator(key)),
        };
        let (value, grouping, value_shape) = match value {
            _ if counts || count => ("null".to_owned(), Grouping::Count, Shape::Value),
            [Value::Bytecode { steps, sources }] if sources.is_empty() => {
                match steps.split_last() {
                    Some((last, [])) if last.operator == "fold" && last.args.is_empty() => {
                        let object = self.modulated(&binding, &[])?;
                        (object, Grouping::Collect, Shape::ObjectList)
                    }
                    Some((last, _)) if last.operator == "count" => {
                        nested = true;
                        (self.by_traversal(steps)?.0, Grouping::Sum, Shape::Value)
                    }
                    Some((last, _)) if last.operator == "fold" => {
                        nested = true;
                        let (lists, shape) = self.by_traversal(steps)?;
                        (lists, Grouping::Concatenate, shape)
                    }
                    last => {
                        let Some((reduce, values)) =
                            last.and_then(|(last, values)| Some((Reduce::of(last)?, values)))
                        else {
                            return Err(QueryError(
                                "A traversal for the values of group() must end in count(), fold(), sum(), min(), max(), or mean()"
                                    .into(),
                            ));
                        };
                        let (value, lists) = self.reduced_values(&binding, values)?;
                        nested |= lists;
                        (value, Grouping::Reduce { reduce, lists }, Shape::Value)
                    }
                }
            }
            [Value::String(key)] => {
                let object = property_object(&binding, key)?;
                (object, Grouping::Collect, Shape::ValueList)
            }
            value => {
                let shape = match Shape::of_modulator(value) {
                    Shape::Value => Shape::ValueList,
                    _ => Shape::ObjectList,
                };
                (self.modulated(&binding, value)?, Grouping::Collect, shape)
            }
        };
        if nested && !self.order_keys.is_empty() {
            let sort = format!(" ORDER BY {}", self.order_keys.join(", "));
            self.sequence(&sort);
        }
        self.composite(vec![key, value], ResultKind::Entry);
        self.entry = (key_shape, value_shape);
        self.combine_entries(grouping);
        Ok(())
    }

    /// The values that `sum()`, `min()`, `max()`, or `mean()` combines in each group: a tagged value or
    /// null for each traverser, or a list of tagged values, in which case the result has `true`.
    fn reduced_values(
        &mut self,
        binding: &Binding,
        steps: &[Instruction],
    ) -> Result<(String, bool), QueryError> {
        if let [step] = steps {
            if let ("values", [Value::String(key)]) = (step.operator.as_str(), step.args.as_slice())
            {
                return Ok((property_object(binding, key)?, false));
            }
        }
        let mut steps = steps.to_vec();
        steps.push(Instruction {
            operator: "fold".into(),
            args: Vec::new(),
        });
        // These lists are not returned.
        let nested_lists = self.nested_lists;
        let (lists, shape) = self.by_traversal(&steps)?;
        self.nested_lists = nested_lists;
        if shape != Shape::ValueList {
            return Err(QueryError(
                "sum(), min(), max(), and mean() require values, such as those from values() or id()"
                    .into(),
            ));
        }
        Ok((lists, true))
    }

    /// Counts how often each value occurs. Grouping by the plain value is much faster than by the
    /// tagged keys of `combine_entries()`.
    fn count_values(&mut self) {
        self.tail.push_str(&format!(
            " WITH result AS key, {} AS key_type WITH key, key_type, count(*) AS total \
             WITH [[{VALUE}, key], [{VALUE}, total]] AS result",
            value_types("result")
        ));
        self.entry = (Shape::Value, Shape::Value);
        self.finish_groups();
    }

    /// Combines `[key, value]` rows. The type separates keys such as 1 and 1.0, which FalkorDB treats
    /// as equal.
    fn combine_entries(&mut self, grouping: Grouping) {
        let key_type = object_types("result[0]");
        let value = match grouping {
            Grouping::Concatenate | Grouping::Reduce { lists: true, .. } => {
                " UNWIND CASE size(result[1][1]) WHEN 0 THEN [null] ELSE result[1][1] END AS value \
                 WITH result, value"
            }
            _ => " WITH result, result[1] AS value",
        };
        let rows = format!("{value} WITH result[0] AS key, {key_type} AS key_type, value");
        let object = match grouping {
            Grouping::Reduce { reduce, .. } => {
                self.tail.push_str(&rows);
                self.tail.push_str(&reduce_groups(reduce));
                self.finish_groups();
                return;
            }
            Grouping::Count => format!("[{VALUE}, count(*)]"),
            Grouping::Sum => format!("[{VALUE}, toInteger(sum(value[1]))]"),
            Grouping::Collect | Grouping::Concatenate => format!("[{LIST}, collect(value)]"),
        };
        self.tail.push_str(&format!(
            "{rows} WITH key, key_type, {object} AS object WITH [key, object] AS result"
        ));
        self.finish_groups();
    }

    fn finish_groups(&mut self) {
        self.order_keys.clear();
        self.ordered = false;
        self.output = Output::Map;
        self.result_kind = ResultKind::Entry;
    }
}

#[derive(Clone, Copy, Debug)]
enum Grouping {
    /// The number of traversers.
    Count,
    /// The sum of the counts from a `by()` traversal.
    Sum,
    /// A list of the values that are not null.
    Collect,
    /// One list from the lists of a `by()` traversal.
    Concatenate,
    /// One value from all values, which are in lists if they come from a `by()` traversal.
    Reduce { reduce: Reduce, lists: bool },
}

/// The tagged value of a property, or null without it.
fn property_object(binding: &Binding, key: &str) -> Result<String, QueryError> {
    let expression = format!("{}.{}", binding.variable, cypher_identifier(key)?);
    Ok(format!(
        "CASE WHEN {expression} IS NOT NULL THEN [{VALUE}, {expression}] END"
    ))
}

/// An expression that fails the query with a message, in which the backend looks for `FAILURE`.
/// It uses `total` so that FalkorDB does not evaluate it in advance.
fn failure(message: &str) -> String {
    format!("date(CASE WHEN total > 0 THEN '{FAILURE}{message}' END)")
}

/// Combines rows of `key`, `key_type`, and a tagged `value` or null into `[key, object]`. Groups without
/// values are left out. Unlike `reduce_clause()`, this computes the value in the query, so that
/// later steps can use it.
fn reduce_groups(reduce: Reduce) -> String {
    let types = "WITH key, key_type, collect(DISTINCT CASE WHEN value IS NOT NULL THEN typeOf(value[1]) END) AS types, count(value) AS total";
    let numbers = "all(type IN types WHERE type IN ['Integer', 'Float'])";
    let object = match reduce {
        Reduce::Min | Reduce::Max => {
            let function = if reduce == Reduce::Min { "min" } else { "max" };
            let mixed = failure(
                "min() and max() require values that are all numbers, all strings, or all booleans",
            );
            format!(
                " {types}, {function}(value[1]) AS value WHERE total > 0 \
                 WITH key, key_type, CASE \
                 WHEN {numbers} THEN [{VALUE}, CASE WHEN 'Float' IN types THEN toFloat(value) ELSE value END] \
                 WHEN size(types) = 1 AND types[0] IN ['String', 'Boolean'] THEN [{VALUE}, value] \
                 ELSE {mixed} \
                 END AS object"
            )
        }
        Reduce::Sum | Reduce::Mean => {
            let whole = "CASE WHEN typeOf(value[1]) = 'Integer' THEN value[1] END";
            let (float, integer) = if reduce == Reduce::Mean {
                (") / total", "toFloat(high * 17592186044416 + low) / total")
            } else {
                (")", "high * 17592186044416 + low")
            };
            let numbers_only = failure("sum() and mean() require numbers");
            let too_many = failure("sum() and mean() have too many values");
            let too_large = failure("The sum of the values is too large");
            // FalkorDB adds integers as doubles. The sums of their parts are exact, and together they
            // make `high * 2^44 + low`, where `low` is from 0 to 2^44 - 1.
            format!(
                " {types}, sum(CASE WHEN typeOf(value[1]) = 'Float' THEN value[1] END) AS double, \
                 toInteger(sum({whole} / 17592186044416)) AS high, \
                 toInteger(sum({whole} / 4194304 % 4194304)) AS middle, \
                 toInteger(sum({whole} % 4194304)) AS low WHERE total > 0 \
                 WITH key, key_type, types, total, double, high, middle + low / 4194304 AS middle, low % 4194304 AS low \
                 WITH key, key_type, types, total, double, high + middle / 4194304 AS high, middle % 4194304 * 4194304 + low AS low \
                 WITH key, key_type, types, total, double, CASE WHEN low < 0 THEN high - 1 ELSE high END AS high, \
                 CASE WHEN low < 0 THEN low + 17592186044416 ELSE low END AS low \
                 WITH key, key_type, CASE \
                 WHEN NOT {numbers} THEN {numbers_only} \
                 WHEN total >= 2147483648 THEN {too_many} \
                 WHEN 'Float' IN types THEN [{VALUE}, (double + (toFloat(high) * 17592186044416 + low){float}] \
                 WHEN high < -524288 OR high > 524287 THEN {too_large} \
                 ELSE [{VALUE}, {integer}] END AS object"
            )
        }
    };
    format!("{object} WITH [key, object] AS result")
}

/// The type of a value, or the types of the elements of a list.
fn value_types(value: &str) -> String {
    format!(
        "CASE typeOf({value}) WHEN 'List' THEN [item IN {value} | typeOf(item)] ELSE typeOf({value}) END"
    )
}

/// The same for a tagged object, which can also be a list of tagged objects from `fold()`.
fn object_types(object: &str) -> String {
    format!(
        "CASE {object}[0] WHEN {LIST} THEN [part IN {object}[1] | {}] ELSE {} END",
        value_types("part[1]"),
        value_types(&format!("{object}[1]"))
    )
}

pub(super) fn reduce_clause(reduce: Reduce) -> String {
    let types = "collect(DISTINCT typeOf(result)), count(result)";
    match reduce {
        Reduce::Min => format!(" RETURN {types}, min(result), toJSON(min(result))"),
        Reduce::Max => format!(" RETURN {types}, max(result), toJSON(max(result))"),
        Reduce::Sum | Reduce::Mean => format!(
            " WITH result, CASE typeOf(result) WHEN 'Float' THEN result END AS double, \
             CASE typeOf(result) WHEN 'Integer' THEN result END AS whole \
             RETURN {types}, CASE toJSON(sum(double)) WHEN 'null' THEN toString(sum(double)) ELSE toJSON(sum(double)) END, toJSON(sum(whole / 17592186044416)), \
             toJSON(sum(whole / 4194304 % 4194304)), toJSON(sum(whole % 4194304))"
        ),
    }
}
