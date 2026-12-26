//! Steps that turn elements into values: labels, `select()`, `path()`, and properties.

use super::*;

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
            let (binding, labels) = self.history.last_mut().expect("traversal has started");
            if !labels.contains(label) {
                labels.push(label.clone());
            }
            let binding = binding.clone();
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
                    "[1, id({variable}), type({variable}), id({in_vertex}), coalesce(head(labels({in_vertex})), ''), id({out_vertex}), coalesce(head(labels({out_vertex})), '')]",
                    in_vertex = edge.in_vertex,
                    out_vertex = edge.out_vertex
                ),
                None => format!("[0, id({variable}), {}]", label_expression(binding)),
            }),
            [Value::Token(Token::Id)] => Ok(format!("[2, id({variable})]")),
            [Value::Token(Token::Label)] => Ok(format!("[2, {}]", label_expression(binding))),
            [Value::String(key)] => {
                let expression = format!("{variable}.{}", cypher_identifier(key)?);
                // Gremlin drops traversers for which a by() modulator produces nothing.
                self.predicates.push(format!("{expression} IS NOT NULL"));
                Ok(format!("[2, {expression}]"))
            }
            _ => Err(QueryError(
                "by() after select() or path() supports a property key, T.id, or T.label".into(),
            )),
        }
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
            self.result_kind = match binding.kind {
                Element::Edge => ResultKind::Edge,
                _ => ResultKind::Vertex,
            };
            self.current = binding.variable;
            self.kind = binding.kind;
            // otherV() depends on how the path reached the edge, which select() changes.
            self.edge = binding.edge.map(|edge| EdgeContext {
                other: None,
                ..edge
            });
            self.visit();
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
        for (index, (label, binding)) in selected.iter().enumerate() {
            let args = match modulators {
                [] => &[],
                modulators => modulators[index % modulators.len()].args.as_slice(),
            };
            let object = self.modulated(binding, args)?;
            let label = self.parameter(Scalar::String((*label).clone()));
            pairs.push(format!("[{label}, {object}]"));
        }
        self.composite(pairs, ResultKind::Select);
        Ok(())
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
                "path() cannot follow union() or choose()".into(),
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
            pairs.push(format!("[[{}], {object}]", labels.join(", ")));
        }
        self.composite(pairs, ResultKind::Path);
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
