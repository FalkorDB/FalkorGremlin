//! Steps that turn elements into values: labels, `select()`, `path()`, and properties.

use super::*;
use crate::result_tag::{EDGE, ELEMENT_MAP, LIST, VALUE, VALUE_MAP, VERTEX};

impl Compiler {
    pub(super) fn label_step(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        self.require_element("as()")?;
        if instruction.args.is_empty() || instruction.args.len() > MAX_ARGUMENTS {
            return Err(QueryError("as() requires at least one label".into()));
        }
        for label in &instruction.args {
            let Value::String(label) = label else {
                return Err(QueryError("as() labels must be strings".into()));
            };
            let binding = if self.ended_early {
                // The labels in the path would depend on where the loop ended.
                self.path_lost = true;
                Binding {
                    variable: self.current.clone(),
                    kind: self.kind,
                    edge: self.edge.clone(),
                    present: None,
                }
            } else {
                let (binding, labels) = self.history.last_mut().expect("traversal has started");
                if !labels.contains(label) {
                    labels.push(label.clone());
                }
                binding.clone()
            };
            // Reusing a label selects the latest element, as Pop.last does.
            self.labels.retain(|(existing, _)| existing != label);
            self.labels.push((label.clone(), binding));
        }
        Ok(())
    }

    pub(super) fn labeled(&self, label: &str, step: &str) -> Result<Binding, QueryError> {
        self.labels
            .iter()
            .find(|(existing, _)| existing == label)
            .map(|(_, binding)| binding.clone())
            .ok_or_else(|| {
                QueryError(format!(
                    "{step} label '{label}' is not defined by an earlier as()"
                ))
            })
    }

    /// Compiles the object that a `by()` modulator produces for an element, tagged with its type.
    pub(super) fn modulated(
        &mut self,
        binding: &Binding,
        args: &[Value],
    ) -> Result<String, QueryError> {
        let variable = &binding.variable;
        match args {
            [] => Ok(match &binding.edge {
                Some(edge) => format!(
                    "[{EDGE}, id({variable}), type({variable}), id({in_vertex}), coalesce(head(labels({in_vertex})), ''), id({out_vertex}), coalesce(head(labels({out_vertex})), '')]",
                    in_vertex = edge.in_vertex,
                    out_vertex = edge.out_vertex
                ),
                None => format!("[{VERTEX}, id({variable}), {}]", label_expression(binding)),
            }),
            [Value::Token(Token::Id)] => Ok(format!("[{VALUE}, id({variable})]")),
            [Value::Token(Token::Label)] => Ok(format!("[{VALUE}, {}]", label_expression(binding))),
            [Value::String(key)] => {
                let expression = format!("{variable}.{}", cypher_identifier(key)?);
                // Gremlin drops traversers for which a by() modulator produces nothing.
                self.predicates.push(match &binding.present {
                    Some(present) => format!("(NOT ({present}) OR {expression} IS NOT NULL)"),
                    None => format!("{expression} IS NOT NULL"),
                });
                Ok(format!("[{VALUE}, {expression}]"))
            }
            _ => Err(QueryError(
                "This by() supports a property key, T.id, or T.label".into(),
            )),
        }
    }

    pub(super) fn go_to_element(&mut self, binding: Binding) {
        self.result_kind = match binding.kind {
            Element::Edge => ResultKind::Edge,
            _ => ResultKind::Vertex,
        };
        self.current = binding.variable;
        self.kind = binding.kind;
        // otherV() depends on how the path reached the edge, which this changes.
        self.edge = binding.edge.map(|edge| EdgeContext {
            other: None,
            ..edge
        });
        self.visit();
    }

    pub(super) fn select(
        &mut self,
        instruction: &Instruction,
        modulators: &[&Instruction],
    ) -> Result<(), QueryError> {
        self.require_element("select()")?;
        let mut selected: Vec<(&String, Binding)> = Vec::new();
        for label in &instruction.args {
            let Value::String(label) = label else {
                return Err(QueryError("select() supports only as() labels".into()));
            };
            if selected.iter().any(|(existing, _)| *existing == label) {
                return Err(QueryError("select() labels must be distinct".into()));
            }
            selected.push((label, self.labeled(label, "select()")?));
        }
        if selected.is_empty() || modulators.len() > selected.len() {
            return Err(QueryError(
                "select() requires at least one label and at most one by() per label".into(),
            ));
        }
        if let [(_, binding)] = selected.as_slice() {
            let binding = binding.clone();
            self.go_to_element(binding);
            // A single modulated label is the plain value, exactly like values(), id(), or label().
            let (operator, args) =
                match modulators.first().map(|by| by.args.as_slice()) {
                    None | Some([]) => return Ok(()),
                    Some([Value::Token(Token::Id)]) => ("id", vec![]),
                    Some([Value::Token(Token::Label)]) => ("label", vec![]),
                    Some([key @ Value::String(_)]) => ("values", vec![key.clone()]),
                    Some(_) => return Err(QueryError(
                        "by() after select() or path() supports a property key, T.id, or T.label"
                            .into(),
                    )),
                };
            let projection = Instruction {
                operator: operator.into(),
                args,
            };
            return self.apply(&projection, &[]);
        }
        let mut pairs = Vec::with_capacity(selected.len());
        let mut shapes = Vec::with_capacity(selected.len());
        for (index, (label, binding)) in selected.iter().enumerate() {
            let args = match modulators {
                [] => &[],
                modulators => modulators[index % modulators.len()].args.as_slice(),
            };
            shapes.push(Shape::of_modulator(args));
            let object = self.modulated(binding, args)?;
            let label = self.parameter(Scalar::String((*label).clone()));
            pairs.push(format!("[{label}, {object}]"));
        }
        self.composite(pairs, ResultKind::Select);
        self.entry = (Shape::Value, Shape::common(&shapes));
        Ok(())
    }

    pub(super) fn project_step(
        &mut self,
        instruction: &Instruction,
        modulators: &[&Instruction],
    ) -> Result<(), QueryError> {
        let variable = self.require_element("project()")?;
        let keys = &instruction.args;
        if keys.is_empty() || keys.len() > MAX_ARGUMENTS || modulators.len() > keys.len() {
            return Err(QueryError(
                "project() requires at least one key and at most one by() per key".into(),
            ));
        }
        let binding = Binding {
            present: None,
            variable,
            kind: self.kind,
            edge: self.edge.clone(),
        };
        let mut pairs = Vec::with_capacity(keys.len());
        let mut shapes = Vec::with_capacity(keys.len());
        let mut nested = false;
        for (index, key) in keys.iter().enumerate() {
            let Some(name @ Scalar::String(_)) = label_name(key) else {
                return Err(QueryError("project() keys must be strings".into()));
            };
            if keys[..index].contains(key) {
                return Err(QueryError("project() keys must be distinct".into()));
            }
            let args = match modulators {
                [] => &[],
                modulators => modulators[index % modulators.len()].args.as_slice(),
            };
            let object = match args {
                [Value::Bytecode { steps, sources }] if sources.is_empty() => {
                    nested = true;
                    let (object, shape) = self.by_traversal(steps)?;
                    shapes.push(shape);
                    object
                }
                [Value::String(key)] => {
                    let expression = format!("{}.{}", binding.variable, cypher_identifier(key)?);
                    shapes.push(Shape::Value);
                    format!("CASE WHEN {expression} IS NOT NULL THEN [{VALUE}, {expression}] END")
                }
                [] | [Value::Token(Token::Id | Token::Label)] => {
                    shapes.push(Shape::of_modulator(args));
                    self.modulated(&binding, args)?
                }
                _ => return Err(QueryError(
                    "by() after project() supports a property key, T.id, T.label, or a traversal"
                        .into(),
                )),
            };
            let name = self.parameter(name);
            pairs.push(format!("[{name}, {object}]"));
        }
        // Subqueries are not known to keep the order of their input.
        if nested && !self.order_keys.is_empty() {
            let sort = format!(" ORDER BY {}", self.order_keys.join(", "));
            self.sequence(&sort);
        }
        self.composite(pairs, ResultKind::Select);
        self.entry = (Shape::Value, Shape::common(&shapes));
        Ok(())
    }

    /// Runs a `by()` traversal for each traverser. Returns the tagged object of its first result, or
    /// null if there is none.
    pub(super) fn by_traversal(
        &mut self,
        steps: &[Instruction],
    ) -> Result<(String, Shape), QueryError> {
        let (steps, reducer) = match steps.split_last() {
            Some((last, rest)) if matches!(last.operator.as_str(), "count" | "fold") => {
                if !last.args.is_empty() && !collections::is_global_count(last) {
                    return Err(QueryError(format!(
                        "{}() does not accept arguments",
                        last.operator
                    )));
                }
                (rest, Some(last.operator.as_str()))
            }
            _ => (steps, None),
        };
        let (steps, map) = match steps.split_last() {
            Some((last, rest)) if matches!(last.operator.as_str(), "valueMap" | "elementMap") => {
                (rest, Some(last))
            }
            _ => (steps, None),
        };
        self.close_clause();
        let traversal = Value::Bytecode {
            steps: steps.to_vec(),
            sources: Vec::new(),
        };
        let value = self.fresh('u');
        let mut branch = self.branch(&traversal, "by()", None)?;
        if let Some(map) = map {
            branch.property_map(map, map.operator == "elementMap")?;
            self.nested_maps |= reducer != Some("count");
        }
        let rows = branch.branch_rows(&value);
        let map = match branch.result_kind {
            ResultKind::ValueMap { edge } => Some((VALUE_MAP, i64::from(edge))),
            ResultKind::ElementMap { edge } => Some((ELEMENT_MAP, i64::from(edge))),
            _ => None,
        };
        let shape = match (reducer, branch.kind) {
            (Some("fold"), _) if map.is_some() => Shape::ObjectList,
            (None, _) if map.is_some() => Shape::Object,
            (Some("count"), _) | (None, Element::Value) => Shape::Value,
            (Some(_), Element::Value) => Shape::ValueList,
            (Some(_), _) => Shape::ObjectList,
            _ => Shape::Object,
        };
        let object = if let Some((tag, edge)) = map {
            format!("[{tag}, {edge}, {value}]")
        } else if branch.kind == Element::Value {
            format!("[{VALUE}, {value}]")
        } else {
            let binding = Binding {
                present: None,
                variable: branch.current.clone(),
                kind: branch.kind,
                edge: branch.edge.clone(),
            };
            branch.modulated(&binding, &[])?
        };
        self.join(branch);
        let output = self.fresh('w');
        let (body, object) = match reducer {
            Some("count") => (
                format!("WITH {object} AS object RETURN count(object) AS {output}"),
                format!("[{VALUE}, {output}]"),
            ),
            Some(_) => {
                self.nested_lists = true;
                (
                    format!("WITH {object} AS object RETURN collect(object) AS {output}"),
                    format!("[{LIST}, {output}]"),
                )
            }
            None => (
                format!("WITH {object} AS object {WINDOW_BARRIER} WITH object LIMIT 1 RETURN collect(object) AS {output}"),
                format!("{output}[0]"),
            ),
        };
        self.clauses.push_str(&format!(
            "CALL {{ {rows}{body} }} WITH {}, {output} ",
            self.bound.join(", ")
        ));
        self.bound.push(output);
        Ok((object, shape))
    }

    pub(super) fn path(
        &mut self,
        instruction: &Instruction,
        modulators: &[&Instruction],
    ) -> Result<(), QueryError> {
        self.require_element("path()")?;
        if !instruction.args.is_empty() {
            return Err(QueryError("path() does not accept arguments".into()));
        }
        if self.path_lost {
            return Err(QueryError(
                "path() cannot follow union(), choose(), coalesce(), optional(), fold(), or as() directly after repeat() with emit() or until()".into(),
            ));
        }
        let count = modulators.len().max(1);
        if self
            .shifts
            .iter()
            .any(|(end, added)| *end < self.history.len() && added % count != 0)
        {
            return Err(QueryError(
                "path() with several by() modulators cannot tell which one applies after repeat() with emit() or until()".into(),
            ));
        }
        let mut pairs = Vec::with_capacity(self.history.len());
        for (index, (binding, labels)) in self.history.clone().into_iter().enumerate() {
            let args = match modulators {
                [] => &[],
                modulators => modulators[index % modulators.len()].args.as_slice(),
            };
            let object = self.modulated(&binding, args)?;
            let labels = labels
                .into_iter()
                .map(|label| self.parameter(Scalar::String(label)))
                .collect::<Vec<_>>();
            let pair = format!("[[{}], {object}]", labels.join(", "));
            pairs.push(match &binding.present {
                Some(present) => format!("CASE WHEN {present} THEN {pair} END"),
                None => pair,
            });
        }
        let filtered = self
            .history
            .iter()
            .any(|(binding, _)| binding.present.is_some());
        self.composite(pairs, ResultKind::Path);
        if let (true, Some(Projection::Expression(path))) = (filtered, &mut self.projection) {
            *path = format!("[visited IN {path} WHERE visited IS NOT NULL]");
        }
        Ok(())
    }

    pub(super) fn composite(&mut self, pairs: Vec<String>, result_kind: ResultKind) {
        self.projection = Some(Projection::Expression(format!("[{}]", pairs.join(", "))));
        self.kind = Element::Value;
        self.edge = None;
        self.result_kind = result_kind;
    }

    pub(super) fn project(
        &mut self,
        instruction: &Instruction,
        kind: &str,
        result_kind: ResultKind,
    ) -> Result<(), QueryError> {
        let variable = self.value()?.to_owned();
        if !instruction.args.is_empty() {
            return Err(QueryError(format!(
                "{}() does not accept arguments",
                instruction.operator
            )));
        }
        let expression = match (kind, self.kind) {
            ("id", Element::Vertex | Element::Edge) => format!("id({variable})"),
            ("label", Element::Vertex) => {
                format!("coalesce(head(labels({variable})), '')")
            }
            ("label", Element::Edge) => format!("type({variable})"),
            _ => {
                return Err(QueryError(format!(
                    "{}() requires an element traverser",
                    instruction.operator
                )))
            }
        };
        self.projection = Some(Projection::Expression(expression));
        self.kind = Element::Value;
        self.result_kind = result_kind;
        Ok(())
    }

    /// Validates property-key arguments and removes repeated keys, as Gremlin does.
    pub(super) fn property_keys(
        &mut self,
        instruction: &Instruction,
    ) -> Result<Vec<String>, QueryError> {
        self.property_key_list(&instruction.operator, &instruction.args)
    }

    pub(super) fn property_key_list(
        &mut self,
        step: &str,
        args: &[Value],
    ) -> Result<Vec<String>, QueryError> {
        if args.len() > MAX_ARGUMENTS {
            return Err(QueryError(format!(
                "{step}() accepts at most {MAX_ARGUMENTS} property keys"
            )));
        }
        let mut keys: Vec<&String> = Vec::with_capacity(args.len());
        for key in args {
            let Value::String(key) = key else {
                return Err(QueryError(format!(
                    "{step}() property keys must be strings"
                )));
            };
            property_key(key)?;
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        Ok(keys
            .into_iter()
            .map(|key| self.parameter(Scalar::String(key.clone())))
            .collect())
    }

    pub(super) fn values(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        let variable = self.require_element("values()")?;
        let projection = if instruction.args.is_empty() {
            Projection::Unwind(format!(
                "[property_key IN keys({variable}) | {variable}[property_key]]"
            ))
        } else if let [Value::String(key)] = instruction.args.as_slice() {
            let key = cypher_identifier(key)?;
            Projection::Expression(format!("{variable}.{key}"))
        } else {
            let keys = self.property_keys(instruction)?;
            Projection::Unwind(format!(
                "[property_key IN [{}] | {variable}[property_key]]",
                keys.join(", ")
            ))
        };
        self.projection = Some(projection);
        self.kind = Element::Value;
        self.result_kind = ResultKind::Property;
        self.drop_null = true;
        Ok(())
    }

    pub(super) fn properties(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        let variable = self.require_element("properties()")?;
        let keys = self.property_keys(instruction)?;
        let source = if keys.is_empty() {
            format!("key IN keys({variable})")
        } else {
            format!(
                "key IN [{}] WHERE {variable}[key] IS NOT NULL",
                keys.join(", ")
            )
        };
        self.projection = Some(Projection::Unwind(format!(
            "[{source} | [id({variable}), key, {variable}[key]]]"
        )));
        self.property_keys = instruction
            .args
            .iter()
            .filter_map(|key| match key {
                Value::String(key) => Some(key.clone()),
                _ => None,
            })
            .collect();
        self.result_kind = ResultKind::Properties {
            edge: self.kind == Element::Edge,
        };
        self.kind = Element::Value;
        Ok(())
    }

    /// `key()` or `value()` of a property.
    pub(super) fn property_part(
        &mut self,
        instruction: &Instruction,
        index: usize,
    ) -> Result<(), QueryError> {
        let step = &instruction.operator;
        if !instruction.args.is_empty() {
            return Err(QueryError(format!("{step}() does not accept arguments")));
        }
        if !matches!(self.result_kind, ResultKind::Properties { .. }) {
            return Err(QueryError(format!(
                "{step}() requires properties, such as those from properties()"
            )));
        }
        self.tail
            .push_str(&format!(" WITH result[{index}] AS result"));
        self.result_kind = ResultKind::Property;
        Ok(())
    }

    pub(super) fn property_map(
        &mut self,
        instruction: &Instruction,
        element: bool,
    ) -> Result<(), QueryError> {
        let step = &instruction.operator;
        let variable = self.require_element(&format!("{step}()"))?;
        // valueMap(false, keys...) is the property-only overload; only `true` adds tokens.
        let args =
            match instruction.args.first() {
                Some(Value::Boolean(true)) if !element => return Err(QueryError(
                    "valueMap(true) is unsupported; use elementMap() to include the id and label"
                        .into(),
                )),
                Some(Value::Boolean(false)) if !element => &instruction.args[1..],
                _ => &instruction.args[..],
            };
        let keys = self.property_key_list(step, args)?;
        let pairs = if keys.is_empty() {
            format!("[property_key IN keys({variable}) | [property_key, {variable}[property_key]]]")
        } else {
            format!(
                "[property_key IN [{}] WHERE {variable}[property_key] IS NOT NULL | [property_key, {variable}[property_key]]]",
                keys.join(", ")
            )
        };
        let edge = self.kind == Element::Edge;
        let expression = match (element, edge) {
            (false, _) => pairs,
            (true, false) => {
                format!("[id({variable}), coalesce(head(labels({variable})), ''), {pairs}]")
            }
            (true, true) => {
                let context = self.edge.clone().expect("edge endpoints exist");
                let (in_vertex, out_vertex) = (context.in_vertex, context.out_vertex);
                format!(
                    "[id({variable}), type({variable}), {pairs}, id({in_vertex}), coalesce(head(labels({in_vertex})), ''), id({out_vertex}), coalesce(head(labels({out_vertex})), '')]"
                )
            }
        };
        self.projection = Some(Projection::Expression(expression));
        self.kind = Element::Value;
        self.edge = None;
        self.result_kind = if element {
            ResultKind::ElementMap { edge }
        } else {
            ResultKind::ValueMap { edge }
        };
        Ok(())
    }
}

pub(super) fn label_expression(binding: &Binding) -> String {
    let variable = &binding.variable;
    match binding.kind {
        Element::Edge => format!("type({variable})"),
        _ => format!("coalesce(head(labels({variable})), '')"),
    }
}
