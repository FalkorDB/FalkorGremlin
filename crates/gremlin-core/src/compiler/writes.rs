//! Steps that change the graph.

use super::loops::Loop;
use super::*;

impl Compiler {
    pub(super) fn compile_write(
        mut self,
        instructions: &[Instruction],
    ) -> Result<CompiledQuery, QueryError> {
        let (mut query, kind, properties) = match instructions {
            [add, properties @ ..] if add.operator == "addV" => {
                let label = write_name(&add.args, "addV() requires one label")?;
                (
                    format!("CREATE (result:{label})"),
                    ResultKind::Vertex,
                    properties,
                )
            }
            [source, add, to, properties @ ..]
                if source.operator == "V" && add.operator == "addE" && to.operator == "to" =>
            {
                let label = write_name(&add.args, "addE() requires one label")?;
                let [Value::Bytecode { steps, sources }] = to.args.as_slice() else {
                    return Err(QueryError(
                        "to() requires an anonymous V(id) traversal".into(),
                    ));
                };
                let [target] = steps.as_slice() else {
                    return Err(QueryError(
                        "to() requires an anonymous V(id) traversal".into(),
                    ));
                };
                if !sources.is_empty() || target.operator != "V" {
                    return Err(QueryError(
                        "to() requires an anonymous V(id) traversal".into(),
                    ));
                }
                let from = self.parameter(write_id(source)?);
                let to = self.parameter(write_id(target)?);
                (
                    format!(
                        "MATCH (out_vertex), (in_vertex) WHERE id(out_vertex) = {from} AND id(in_vertex) = {to} CREATE (out_vertex)-[result:{label}]->(in_vertex)"
                    ),
                    ResultKind::Edge,
                    properties,
                )
            }
            [element, properties @ ..]
                if matches!(element.operator.as_str(), "V" | "E") && !properties.is_empty() =>
            {
                let id = self.parameter(write_id(element)?);
                if element.operator == "V" {
                    (
                        format!("MATCH (result) WHERE id(result) = {id}"),
                        ResultKind::Vertex,
                        properties,
                    )
                } else {
                    for property in properties {
                        reject_edge_cardinality(property)?;
                    }
                    (
                        format!("MATCH (out_vertex)-[result]->(in_vertex) WHERE id(result) = {id}"),
                        ResultKind::Edge,
                        properties,
                    )
                }
            }
            _ => return Err(QueryError("Unsupported mutation traversal".into())),
        };

        for property in properties {
            if property.operator != "property" {
                return Err(QueryError(
                    "Only property() steps may follow a mutation".into(),
                ));
            }
            self.property(property)?;
        }
        query.push_str(&self.set_clause());
        let columns = if kind == ResultKind::Edge {
            EDGE_COLUMNS
        } else {
            VERTEX_COLUMNS
        };
        if !self.count {
            query.push_str(" RETURN ");
            query.push_str(columns);
        }
        Ok(self.finish(query, kind, true))
    }

    /// Adds one `property(key, value)` assignment on `result`.
    pub(super) fn property(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        let args = match instruction.args.as_slice() {
            [Value::SingleCardinality, args @ ..] => args,
            args => args,
        };
        let [Value::String(key), value] = args else {
            return Err(QueryError(
                "property() requires a key and a scalar value".into(),
            ));
        };
        let key = write_identifier(key)?;
        if self.updates.iter().any(|(existing, _)| *existing == key) {
            return Err(QueryError("property() steps require distinct keys".into()));
        }
        let value = scalar(value)
            .ok_or_else(|| QueryError("property() requires a non-null scalar value".into()))?;
        let value = self.parameter(value);
        self.updates.push((key, value));
        Ok(())
    }

    pub(super) fn set_clause(&self) -> String {
        if self.updates.is_empty() {
            return String::new();
        }
        let assignments = self
            .updates
            .iter()
            .map(|(key, value)| format!("result.{key} = {value}"))
            .collect::<Vec<_>>();
        format!(" SET {}", assignments.join(", "))
    }

    /// Compiles `mergeV(map)` or `mergeE(map)` with optional onCreate/onMatch maps into one
    /// atomic Cypher MERGE.
    pub(super) fn compile_merge(
        mut self,
        instructions: &[Instruction],
    ) -> Result<CompiledQuery, QueryError> {
        let [merge, options @ ..] = instructions else {
            return Err(QueryError("Unsupported mutation traversal".into()));
        };
        let edge = match merge.operator.as_str() {
            "mergeE" => true,
            "mergeV" => false,
            _ => {
                return Err(QueryError(
                    "mergeV() and mergeE() must start the traversal".into(),
                ))
            }
        };
        let step = &merge.operator;
        let [argument] = merge.args.as_slice() else {
            return Err(QueryError(format!("{step}() requires one map")));
        };

        let mut label = None;
        let (mut out_id, mut in_id) = (None, None);
        let mut matched = Vec::new();
        for (key, value) in merge_entries(argument, step)? {
            match key {
                Value::Token(Token::Label) => {
                    let Value::String(value) = value else {
                        return Err(QueryError(format!("{step}() T.label must be a string")));
                    };
                    label = Some(write_identifier(value)?);
                }
                Value::Direction(direction) if edge => {
                    let id = non_negative_id(value).ok_or_else(|| {
                        QueryError(
                            "mergeE() Direction.OUT and Direction.IN must be non-negative integer vertex ids"
                                .into(),
                        )
                    })?;
                    match direction {
                        Direction::Out => out_id = Some(id),
                        Direction::In => in_id = Some(id),
                    }
                }
                Value::String(key) => matched.push((key, merge_scalar(value, step)?)),
                _ => {
                    return Err(QueryError(format!(
                        "{step}() does not support T.id or this map key"
                    )))
                }
            }
        }
        if edge && label.is_none() {
            return Err(QueryError("mergeE() requires T.label in its map".into()));
        }

        let mut query = String::new();
        if edge {
            let (Some(out_id), Some(in_id)) = (out_id, in_id) else {
                return Err(QueryError(
                    "mergeE() requires Direction.OUT and Direction.IN in its map".into(),
                ));
            };
            let (out_id, in_id) = (self.parameter(out_id), self.parameter(in_id));
            query.push_str(&format!(
                "MATCH (out_vertex), (in_vertex) WHERE id(out_vertex) = {out_id} AND id(in_vertex) = {in_id} "
            ));
        }
        let mut pattern = "result".to_owned();
        if let Some(label) = &label {
            pattern.push_str(&format!(":{label}"));
        }
        if !matched.is_empty() {
            let mut properties = Vec::with_capacity(matched.len());
            for (key, value) in &matched {
                let key = write_identifier(key)?;
                properties.push(format!("{key}: {}", self.parameter(value.clone())));
            }
            pattern.push_str(&format!(" {{{}}}", properties.join(", ")));
        }
        query.push_str(&if edge {
            format!("MERGE (out_vertex)-[{pattern}]->(in_vertex)")
        } else {
            format!("MERGE ({pattern})")
        });

        // Without a label the merge matches any vertex, and Gremlin creates one with this label.
        let mut created_label = label.is_none().then(|| "`vertex`".to_owned());
        let mut seen = Vec::new();
        let (mut on_create, mut on_match) = (Vec::new(), Vec::new());
        for option in options {
            let [Value::Merge(event), argument] = option.args.as_slice() else {
                return Err(QueryError(format!(
                    "Only option(Merge.onCreate, map) and option(Merge.onMatch, map) may follow {step}()"
                )));
            };
            if option.operator != "option" || seen.contains(event) {
                return Err(QueryError(format!(
                    "Only one option() per merge event may follow {step}()"
                )));
            }
            seen.push(*event);
            for (key, value) in merge_entries(argument, step)? {
                let key = match (key, value) {
                    (Value::String(key), _) => key,
                    (Value::Token(Token::Label), Value::String(value))
                        if *event == Merge::OnCreate =>
                    {
                        let value = write_identifier(value)?;
                        if label.as_ref().is_some_and(|label| *label != value) {
                            return Err(QueryError(format!(
                                "{step}() onCreate cannot override T.label from the merge map"
                            )));
                        }
                        if label.is_none() {
                            created_label = Some(value);
                        }
                        continue;
                    }
                    _ => {
                        return Err(QueryError(format!(
                            "{step}() option maps support property keys, and T.label for onCreate"
                        )))
                    }
                };
                let value = merge_scalar(value, step)?;
                let overrides =
                    |(other, existing): &(String, Scalar)| *other == key && *existing != value;
                if *event == Merge::OnCreate && matched.iter().any(overrides) {
                    return Err(QueryError(format!(
                        "{step}() onCreate cannot override '{key}' from the merge map"
                    )));
                }
                let assignment = format!(
                    "result.{} = {}",
                    write_identifier(&key)?,
                    self.parameter(value)
                );
                match event {
                    Merge::OnCreate => on_create.push(assignment),
                    Merge::OnMatch => on_match.push(assignment),
                }
            }
        }
        if let Some(label) = created_label {
            on_create.insert(0, format!("result:{label}"));
        }
        for (event, assignments) in [("CREATE", on_create), ("MATCH", on_match)] {
            if !assignments.is_empty() {
                query.push_str(&format!(" ON {event} SET {}", assignments.join(", ")));
            }
        }

        let kind = if edge {
            ResultKind::Edge
        } else {
            ResultKind::Vertex
        };
        Ok(self.finish_many_written(query, kind))
    }

    /// Returns every written `result`. FalkorDB cuts long results without an error after it has made
    /// all changes, so each row also has the number of results.
    pub(super) fn finish_many_written(&self, mut query: String, kind: ResultKind) -> CompiledQuery {
        if !self.count {
            query.push_str(
                " WITH collect(result) AS results WITH results, size(results) AS total UNWIND results AS result",
            );
            let columns = if kind == ResultKind::Edge {
                query.push_str(
                    " WITH total, result, startNode(result) AS out_vertex, endNode(result) AS in_vertex",
                );
                EDGE_COLUMNS
            } else {
                VERTEX_COLUMNS
            };
            query.push_str(&format!(" RETURN {columns}, total"));
        }
        let mut compiled = self.finish(query, kind, true);
        compiled.has_total = !self.count;
        compiled
    }

    pub(super) fn drop(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        if matches!(self.result_kind, ResultKind::Properties { .. }) {
            if !self.tail.is_empty() {
                return Err(QueryError(
                    "drop() must directly follow properties()".into(),
                ));
            }
            // Unlike reading, removing needs the keys in the text of the query.
            for key in &mut self.property_keys {
                *key = cypher_identifier(key)?;
            }
        } else {
            self.require_element("drop()")?;
        }
        if !instruction.args.is_empty() {
            return Err(QueryError("drop() does not accept arguments".into()));
        }
        self.drop = true;
        self.terminal = true;
        Ok(())
    }
}

/// The entries of a merge map; null means an empty map, as in Gremlin's option().
pub(super) fn merge_entries<'a>(
    argument: &'a Value,
    step: &str,
) -> Result<Vec<(Value, &'a Value)>, QueryError> {
    let entries = match argument {
        Value::Null => Vec::new(),
        Value::Map(entries) => entries
            .iter()
            .map(|(key, value)| (Value::String(key.clone()), value))
            .collect(),
        Value::Entries(entries) => entries
            .iter()
            .map(|(key, value)| (key.clone(), value))
            .collect(),
        _ => {
            return Err(QueryError(format!(
                "{step}() supports only literal maps, not traversals"
            )))
        }
    };
    if entries.len() > MAX_ARGUMENTS {
        return Err(QueryError(format!(
            "{step}() maps accept at most {MAX_ARGUMENTS} entries"
        )));
    }
    Ok(entries)
}

pub(super) fn merge_scalar(value: &Value, step: &str) -> Result<Scalar, QueryError> {
    scalar(value)
        .ok_or_else(|| QueryError(format!("{step}() property values must be non-null scalars")))
}

/// `V()` or `E()` without IDs that reaches `drop()` through steps that keep every element, or all of
/// its properties.
pub(super) fn drops_all(steps: &[Instruction]) -> bool {
    let [source, middle @ .., last] = steps else {
        return false;
    };
    last.operator == "drop"
        && matches!(source.operator.as_str(), "V" | "E")
        && source.args.is_empty()
        && keeps_all(middle, Keeps::Everything)
}

#[derive(Clone, Copy, PartialEq)]
enum Keeps {
    /// Every element, or all of its properties.
    Everything,
    /// Every element, in a nested traversal.
    Element,
    /// Any result for every element, in a condition.
    Result,
}

/// Whether this holds for every element, whatever the graph contains.
fn keeps_all(steps: &[Instruction], keeps: Keeps) -> bool {
    let nested = |traversal: &Value, keeps| match traversal {
        Value::Bytecode { steps, .. } => keeps_all(steps, keeps),
        _ => false,
    };
    let inner = match keeps {
        Keeps::Everything => Keeps::Element,
        keeps => keeps,
    };
    let element = |traversal: &Value| nested(traversal, inner);
    let result = |traversal: &Value| nested(traversal, Keeps::Result);
    let any = keeps == Keeps::Result;
    // count() has a result even without input, so the steps before it do not matter.
    let counted = steps
        .iter()
        .rposition(collections::is_global_count)
        .filter(|_| any);
    let steps = counted.map_or(steps, |index| &steps[index + 1..]);
    // Whether there can be several results for an element, so that skip() can leave the element itself.
    let mut several = false;
    let mut remaining = steps.iter().peekable();
    while let Some(step) = remaining.next() {
        let args = collections::without_global(&step.args);
        let kept = match (step.operator.as_str(), args) {
            (operator, _) if LOOP_STEPS.contains(&operator) => Loop::new(step, &mut remaining)
                .is_ok_and(|repeat| repeat.keeps(result, |steps| keeps_all(steps, inner))),
            ("identity" | "as" | "dedup" | "order" | "fold" | "unfold" | "simplePath", _) => true,
            ("id" | "label" | "constant", _) if any => true,
            // The element itself is the result where the traversal has none, which can be everywhere.
            ("optional", _) => true,
            ("union", args) => args.iter().any(element),
            ("coalesce", args) => args.iter().any(element),
            ("local", [traversal]) => element(traversal),
            // In local(), these keep some of the results of every element. After union(), that can be
            // the element itself, depending on the graph, so this counts as keeping it.
            ("limit" | "tail", args) if keeps != Keeps::Everything => {
                !matches!(args, [limit] if window_bound(limit) == Some(0))
            }
            ("range", [low, high]) if keeps != Keeps::Everything => {
                // Without a bound, `high` is -1.
                let empty = window_bound(high).is_some_and(|high| Some(high) <= window_bound(low));
                !empty && (several || window_bound(low) == Some(0))
            }
            ("skip", [_]) if several && keeps != Keeps::Everything => true,
            ("where" | "filter", [condition]) => result(condition),
            ("or", args) => args.iter().any(result),
            ("and", args) => args.iter().all(result),
            // Without keys, this removes every property of every element.
            ("properties", []) => keeps == Keeps::Everything,
            // Ordering by a property key drops the elements that lack it.
            ("by", args) => !matches!(args.first(), Some(Value::String(_))),
            ("skip", [low] | [Value::Scope(_), low])
            | (
                "range",
                [low, Value::Int(-1) | Value::Long(-1)]
                | [Value::Scope(_), low, Value::Int(-1) | Value::Long(-1)],
            ) => window_bound(low) == Some(0),
            _ => false,
        };
        if !kept {
            return false;
        }
        several |= LOOP_STEPS.contains(&step.operator.as_str())
            || matches!(
                step.operator.as_str(),
                "union" | "coalesce" | "optional" | "local"
            );
    }
    true
}

/// `V(id)` or `E(id)` followed directly by `property()`. Bare `V()` and `E()` also take this path,
/// which rejects them for lack of an id, so that an update cannot cover the whole graph by accident.
pub(super) fn single_element_update(steps: &[Instruction]) -> bool {
    matches!(steps, [element, update, ..]
        if matches!(element.operator.as_str(), "V" | "E")
            && element.args.len() <= 1
            && update.operator == "property")
}

/// Gremlin allows a cardinality on a new edge, but not when updating an existing one.
pub(super) fn reject_edge_cardinality(property: &Instruction) -> Result<(), QueryError> {
    if matches!(property.args.first(), Some(Value::SingleCardinality)) {
        return Err(QueryError(
            "property() on an existing edge does not accept a cardinality".into(),
        ));
    }
    Ok(())
}

pub(super) fn non_negative_id(value: &Value) -> Option<Scalar> {
    window_bound(value).and_then(|_| integer_id(value))
}

pub(super) fn write_id(instruction: &Instruction) -> Result<Scalar, QueryError> {
    match instruction.args.as_slice() {
        [Value::Int(id)] if *id >= 0 => Ok(Scalar::Int(*id)),
        [Value::Long(id)] if *id >= 0 => Ok(Scalar::Long(*id)),
        _ => Err(QueryError(format!(
            "{}() in a write traversal requires exactly one non-negative integer graph ID",
            instruction.operator
        ))),
    }
}

pub(super) fn write_name(args: &[Value], error: &str) -> Result<String, QueryError> {
    match args {
        [Value::String(name)] => write_identifier(name),
        _ => Err(QueryError(error.into())),
    }
}

pub(super) fn write_identifier(name: &str) -> Result<String, QueryError> {
    let mut bytes = name.bytes();
    if !bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        || !bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return Err(QueryError(
            "Mutation labels and property keys must start with an ASCII letter or underscore and contain only ASCII letters, digits, or underscores".into(),
        ));
    }
    cypher_identifier(name)
}
