//! Filter steps: `has()`, `hasLabel()`, `hasId()`, `where()`, and `not()`.

use super::*;

impl Compiler {
    pub(super) fn has_label(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        self.label_filter(&instruction.args, "hasLabel()")
    }

    fn label_filter(&mut self, args: &[Value], step: &str) -> Result<(), QueryError> {
        let variable = self.require_element(step)?;
        if args.is_empty() {
            return Err(QueryError(format!("{step} requires at least one label")));
        }
        let filter = match args {
            [Value::Predicate { text, name, args }] if self.kind == Element::Edge => {
                let expression = format!("type({variable})");
                self.predicate(&expression, *text, name, args, label_name, step)?
            }
            [Value::Predicate { text, name, args }] => {
                self.vertex_label_predicate(&variable, *text, name, args, step)?
            }
            labels => {
                let mut terms = Vec::with_capacity(labels.len());
                for label in labels {
                    let label = label_name(label).ok_or_else(|| {
                        QueryError(format!("{step} labels must be strings or one predicate"))
                    })?;
                    let label = self.parameter(label);
                    terms.push(if self.kind == Element::Edge {
                        format!("type({variable}) = {label}")
                    } else {
                        format!("{label} IN labels({variable})")
                    });
                }
                format!("({})", terms.join(" OR "))
            }
        };
        self.predicates.push(filter);
        Ok(())
    }

    /// A FalkorDB vertex can have several labels. One of them must satisfy all positive parts of a
    /// predicate, and no label may satisfy a negated part. So `neq(x)` matches vertices without `x`.
    fn vertex_label_predicate(
        &mut self,
        variable: &str,
        text: bool,
        name: &str,
        args: &[Value],
        step: &str,
    ) -> Result<String, QueryError> {
        let labels = format!("labels({variable})");
        if let Some(condition) = label_condition(text, name, args) {
            return self.label_group("label", &labels, condition, step);
        }
        let matches = self.mixed_label_predicate(&labels, false, name, args, step)?;
        // With the extra null, a predicate can also hold for a vertex without labels.
        Ok(format!("any(label IN {labels} + [null] WHERE {matches})"))
    }

    /// Whether any label satisfies a condition, or none does if it is negated.
    fn label_group(
        &mut self,
        label: &str,
        labels: &str,
        (negated, positive): (bool, Value),
        step: &str,
    ) -> Result<String, QueryError> {
        let Value::Predicate { text, name, args } = &positive else {
            unreachable!("label_condition() returns predicates");
        };
        let matches = self.predicate(label, *text, name, args, label_name, step)?;
        let not = if negated { "NOT " } else { "" };
        Ok(format!("{not}any({label} IN {labels} WHERE {matches})"))
    }

    /// Compiles and(), or(), or not() of positive and negated predicates for one `label`. `negate`
    /// asks for the opposite, which is pushed down to the parts.
    fn mixed_label_predicate(
        &mut self,
        labels: &str,
        negate: bool,
        name: &str,
        args: &[Value],
        step: &str,
    ) -> Result<String, QueryError> {
        if args.is_empty() || args.len() > MAX_ARGUMENTS || (name == "not" && args.len() > 1) {
            return Err(QueryError(format!(
                "P.{name}() has an unsupported number of predicates"
            )));
        }
        let negate_parts = negate != (name == "not");
        let mut parts = Vec::with_capacity(args.len());
        for argument in args {
            let Value::Predicate { text, name, args } = argument else {
                return Err(QueryError(format!("P.{name}() requires predicates")));
            };
            parts.push(match label_condition(*text, name, args) {
                Some((negated, positive)) if negated == negate_parts => {
                    let Value::Predicate { text, name, args } = &positive else {
                        unreachable!("label_condition() returns predicates");
                    };
                    self.predicate("label", *text, name, args, label_name, step)?
                }
                Some((_, positive)) => self.label_group("other", labels, (true, positive), step)?,
                None => self.mixed_label_predicate(labels, negate_parts, name, args, step)?,
            });
        }
        let joint = if (name == "or") != negate {
            " OR "
        } else {
            " AND "
        };
        Ok(format!("({})", parts.join(joint)))
    }

    pub(super) fn has(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        let variable = self.require_element("has()")?;
        let (key, value) = match instruction.args.as_slice() {
            [Value::String(key)] => {
                let key = cypher_identifier(key)?;
                self.predicates.push(format!("{variable}.{key} IS NOT NULL"));
                return Ok(());
            }
            [Value::Token(Token::Id), value] => {
                // Unlike hasId(), this compares with a single id, so a list never matches.
                if !matches!(value, Value::Predicate { .. }) && integer_id(value).is_none() {
                    return Err(QueryError(
                        "has(T.id) requires an integer id or a predicate".into(),
                    ));
                }
                return self.id_filter(std::slice::from_ref(value), "has(T.id)");
            }
            [Value::Token(Token::Label), value] => {
                return self.label_filter(std::slice::from_ref(value), "has(T.label)");
            }
            [Value::String(key), value] => (key, value),
            [Value::String(label), Value::String(key), value] => {
                self.label_filter(&[Value::String(label.clone())], "has()")?;
                (key, value)
            }
            [_] | [_, _] => {
                return Err(QueryError("has() property keys must be strings, T.id, or T.label".into()));
            }
            _ => {
                return Err(QueryError(
                    "has() supports a property key, a key and a value, or a label, key, and value; the label and key must be strings".into(),
                ))
            }
        };
        let key = cypher_identifier(key)?;
        let expression = format!("{variable}.{key}");
        let predicate = match value {
            Value::Predicate { text, name, args } => {
                self.predicate(&expression, *text, name, args, scalar, "has()")?
            }
            value => {
                let value = scalar(value).ok_or_else(|| {
                    QueryError("has() supports scalar equality values or predicates only".into())
                })?;
                format!("{expression} = {}", self.parameter(value))
            }
        };
        self.predicates.push(predicate);
        Ok(())
    }

    pub(super) fn has_not(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        let variable = self.require_element("hasNot()")?;
        let [Value::String(key)] = instruction.args.as_slice() else {
            return Err(QueryError("hasNot() requires one property key".into()));
        };
        let key = cypher_identifier(key)?;
        self.predicates.push(format!("{variable}.{key} IS NULL"));
        Ok(())
    }

    /// Filters the projected value, which later clauses see as `result`.
    pub(super) fn is(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        if self.kind != Element::Value
            || !matches!(self.result_kind, ResultKind::Scalar | ResultKind::Property)
        {
            return Err(QueryError(
                "is() requires a single value, such as the result of values() or id()".into(),
            ));
        }
        let predicate = match instruction.args.as_slice() {
            [Value::Predicate { text, name, args }] => {
                self.predicate("result", *text, name, args, scalar, "is()")?
            }
            [value] => {
                let value = scalar(value).ok_or_else(|| {
                    QueryError("is() supports scalar equality values or predicates only".into())
                })?;
                format!("result = {}", self.parameter(value))
            }
            _ => {
                return Err(QueryError(
                    "is() requires one value or one predicate".into(),
                ))
            }
        };
        self.tail
            .push_str(&format!(" WITH result WHERE {predicate}"));
        Ok(())
    }

    pub(super) fn has_id(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        self.id_filter(&instruction.args, "hasId()")
    }

    fn id_filter(&mut self, args: &[Value], step: &str) -> Result<(), QueryError> {
        let variable = self.require_element(step)?;
        let expression = format!("id({variable})");
        let predicate = match args {
            [] => return Err(QueryError(format!("{step} requires at least one id"))),
            [Value::Predicate { text, name, args }] => {
                self.predicate(&expression, *text, name, args, integer_id, step)?
            }
            args => self.membership(&expression, args, false, integer_id, step)?,
        };
        self.predicates.push(predicate);
        Ok(())
    }

    /// Compiles a supported `P`/`TextP` predicate over `expression` with parameterized values.
    pub(super) fn predicate(
        &mut self,
        expression: &str,
        text: bool,
        name: &str,
        args: &[Value],
        convert: fn(&Value) -> Option<Scalar>,
        step: &str,
    ) -> Result<String, QueryError> {
        match (text, name) {
            (false, "eq" | "neq") => {
                let [value] = args else {
                    return Err(QueryError(format!("{name}() requires one value")));
                };
                let value = convert(value).ok_or_else(|| {
                    QueryError(format!("{step} {name}() requires a supported non-null value"))
                })?;
                let operator = if name == "eq" { "=" } else { "<>" };
                Ok(format!("{expression} {operator} {}", self.parameter(value)))
            }
            (false, "within" | "without") => {
                self.membership(expression, args, name == "without", convert, step)
            }
            // Comparing values of different types gives null, which filters them out.
            (false, "gt" | "gte" | "lt" | "lte") => {
                let [value] = args else {
                    return Err(QueryError(format!("{name}() requires one value")));
                };
                let operator = match name {
                    "gt" => ">",
                    "gte" => ">=",
                    "lt" => "<",
                    _ => "<=",
                };
                self.comparison(expression, operator, value, convert, step)
            }
            (false, "between" | "inside" | "outside") => {
                let [low, high] = args else {
                    return Err(QueryError(format!("{name}() requires two values")));
                };
                let (first, joint, second) = match name {
                    "between" => (">=", "AND", "<"),
                    "inside" => (">", "AND", "<"),
                    _ => ("<", "OR", ">"),
                };
                let low = self.comparison(expression, first, low, convert, step)?;
                let high = self.comparison(expression, second, high, convert, step)?;
                Ok(format!("({low} {joint} {high})"))
            }
            (_, "and" | "or") => {
                if args.is_empty() || args.len() > MAX_ARGUMENTS {
                    return Err(QueryError(format!(
                        "P.{name}() requires between 1 and {MAX_ARGUMENTS} predicates"
                    )));
                }
                let mut parts = Vec::new();
                for argument in args {
                    parts.push(self.nested_predicate(expression, argument, name, convert, step)?);
                }
                let joint = if name == "and" { " AND " } else { " OR " };
                Ok(format!("({})", parts.join(joint)))
            }
            (_, "not") => {
                let [argument] = args else {
                    return Err(QueryError("P.not() requires one predicate".into()));
                };
                let negated = self.nested_predicate(expression, argument, name, convert, step)?;
                // Gremlin has no unknown result: a comparison across types is false, so its negation
                // is true for every element that has the property.
                Ok(format!("({expression} IS NOT NULL AND NOT coalesce({negated}, false))"))
            }
            (true, "notStartingWith" | "notEndingWith" | "notContaining") => {
                let positive = match name {
                    "notStartingWith" => "startingWith",
                    "notEndingWith" => "endingWith",
                    _ => "containing",
                };
                let positive = self.predicate(expression, true, positive, args, convert, step)?;
                Ok(format!("NOT ({positive})"))
            }
            (true, "startingWith" | "endingWith" | "containing") => {
                if matches!(step, "hasId()" | "has(T.id)") {
                    return Err(QueryError(format!(
                        "{step} does not support TextP predicates"
                    )));
                }
                let [Value::String(value)] = args else {
                    return Err(QueryError(format!(
                        "TextP.{name}() requires one string value"
                    )));
                };
                let value = self.parameter(Scalar::String(value.clone()));
                let operator = match name {
                    "startingWith" => "STARTS WITH",
                    "endingWith" => "ENDS WITH",
                    _ => "CONTAINS",
                };
                Ok(format!("{expression} {operator} {value}"))
            }
            (true, name) => Err(QueryError(format!(
                "Unsupported text predicate '{name}'; only startingWith, endingWith, containing, and their negations are supported"
            ))),
            (false, name) => Err(QueryError(format!(
                "Unsupported predicate '{name}'"
            ))),
        }
    }

    fn comparison(
        &mut self,
        expression: &str,
        operator: &str,
        value: &Value,
        convert: fn(&Value) -> Option<Scalar>,
        step: &str,
    ) -> Result<String, QueryError> {
        let value = convert(value).ok_or_else(|| {
            QueryError(format!(
                "{step} comparisons require supported non-null values"
            ))
        })?;
        Ok(format!("{expression} {operator} {}", self.parameter(value)))
    }

    fn nested_predicate(
        &mut self,
        expression: &str,
        argument: &Value,
        name: &str,
        convert: fn(&Value) -> Option<Scalar>,
        step: &str,
    ) -> Result<String, QueryError> {
        let Value::Predicate { text, name, args } = argument else {
            return Err(QueryError(format!("P.{name}() requires predicates")));
        };
        self.predicate(expression, *text, name, args, convert, step)
    }

    pub(super) fn membership(
        &mut self,
        expression: &str,
        args: &[Value],
        negate: bool,
        convert: fn(&Value) -> Option<Scalar>,
        step: &str,
    ) -> Result<String, QueryError> {
        // Drivers encode within(a, b) either as separate values or as one collection.
        let values = match args {
            [Value::List(values)] => values.as_slice(),
            args => args,
        };
        if values.len() > MAX_ARGUMENTS {
            return Err(QueryError(format!(
                "{step} accepts at most {MAX_ARGUMENTS} values"
            )));
        }
        let mut parameters = Vec::with_capacity(values.len());
        for value in values {
            let value = convert(value)
                .ok_or_else(|| QueryError(format!("{step} requires supported non-null values")))?;
            parameters.push(self.parameter(value));
        }
        // A single-value equality lets FalkorDB seek IDs instead of scanning.
        Ok(match (parameters.as_slice(), negate) {
            ([value], false) => format!("{expression} = {value}"),
            ([value], true) => format!("{expression} <> {value}"),
            // `null IN []` is false, so an empty negation must still require the property.
            ([], true) => format!("{expression} IS NOT NULL"),
            (_, false) => format!("{expression} IN [{}]", parameters.join(", ")),
            (_, true) => format!("NOT {expression} IN [{}]", parameters.join(", ")),
        })
    }

    pub(super) fn where_step(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        let current = self.require_element("where()")?;
        let (left, predicate) = match instruction.args.as_slice() {
            [traversal @ Value::Bytecode { .. }] => {
                let matches = self.condition(traversal, "where()")?;
                self.predicates.push(format!("{matches} > 0"));
                return Ok(());
            }
            [predicate] => (
                Binding {
                    variable: current,
                    kind: self.kind,
                    edge: None,
                },
                predicate,
            ),
            [Value::String(label), predicate] => (self.labeled(label, "where()")?, predicate),
            _ => {
                return Err(QueryError(
                    "where() supports a traversal, or eq/neq with an as() label".into(),
                ))
            }
        };
        let (operator, right) = match predicate {
            Value::Predicate {
                text: false,
                name,
                args,
            } => match (name.as_str(), args.as_slice()) {
                ("eq", [Value::String(label)]) => ("=", self.labeled(label, "where()")?),
                ("neq", [Value::String(label)]) => ("<>", self.labeled(label, "where()")?),
                _ => {
                    return Err(QueryError(
                        "where() supports only P.eq(label) and P.neq(label)".into(),
                    ))
                }
            },
            _ => {
                return Err(QueryError(
                    "where() supports a traversal, or eq/neq with an as() label".into(),
                ))
            }
        };
        if left.kind != right.kind {
            return Err(QueryError(
                "where() cannot compare a vertex with an edge".into(),
            ));
        }
        self.predicates.push(format!(
            "id({}) {operator} id({})",
            left.variable, right.variable
        ));
        Ok(())
    }

    pub(super) fn not(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        self.require_element("not()")?;
        let [traversal] = instruction.args.as_slice() else {
            return Err(QueryError("not() requires one traversal".into()));
        };
        let matches = self.condition(traversal, "not()")?;
        self.predicates.push(format!("{matches} = 0"));
        Ok(())
    }

    /// Binds 1 for each traverser with a nested result and 0 for the others, stopping at the first.
    pub(super) fn filter(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        self.require_element("filter()")?;
        let [traversal] = instruction.args.as_slice() else {
            return Err(QueryError("filter() requires one traversal".into()));
        };
        let matches = self.condition(traversal, "filter()")?;
        self.predicates.push(format!("{matches} > 0"));
        Ok(())
    }

    pub(super) fn and(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        self.require_operands(instruction)?;
        for traversal in &instruction.args {
            // Each condition is applied before the next one runs.
            let matches = self.condition(traversal, "and()")?;
            self.predicates.push(format!("{matches} > 0"));
        }
        Ok(())
    }

    pub(super) fn or(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        self.require_operands(instruction)?;
        let mut terms = Vec::with_capacity(instruction.args.len());
        for traversal in &instruction.args {
            terms.push(format!("{} > 0", self.condition(traversal, "or()")?));
        }
        self.predicates.push(format!("({})", terms.join(" OR ")));
        Ok(())
    }

    fn require_operands(&self, instruction: &Instruction) -> Result<(), QueryError> {
        let step = &instruction.operator;
        self.require_element(&format!("{step}()"))?;
        if instruction.args.is_empty() {
            return Err(QueryError(format!(
                "{step}() requires at least one traversal; the infix form is not supported"
            )));
        }
        Ok(())
    }

    pub(super) fn condition(
        &mut self,
        traversal: &Value,
        step: &str,
    ) -> Result<String, QueryError> {
        self.require_unsequenced(step)?;
        self.close_clause();
        let mut branch = self.branch(traversal, step, None)?;
        let value = branch.fresh('u');
        let body = branch.branch_rows(&value);
        self.join(branch);
        let matches = self.fresh('w');
        self.clauses.push_str(&format!(
            "CALL {{ {body}WITH 1 AS {value} {WINDOW_BARRIER} WITH {value} LIMIT 1 RETURN count(*) AS {matches} }} WITH {}, {matches} ",
            self.bound.join(", ")
        ));
        self.bound.push(matches.clone());
        Ok(matches)
    }
}

/// Reduces a predicate to one without negations, and whether to negate its result. Returns `None`
/// for a combination of positive and negated predicates.
fn label_condition(text: bool, name: &str, args: &[Value]) -> Option<(bool, Value)> {
    let predicate = |name: &str, args: Vec<Value>| Value::Predicate {
        text,
        name: name.to_owned(),
        args,
    };
    let opposite = match name {
        "neq" => "eq",
        "without" => "within",
        "notStartingWith" => "startingWith",
        "notEndingWith" => "endingWith",
        "notContaining" => "containing",
        "and" | "or" | "not" => {
            let mut negated = Vec::with_capacity(args.len());
            let mut conditions = Vec::with_capacity(args.len());
            for argument in args {
                let Value::Predicate { text, name, args } = argument else {
                    return None;
                };
                let (is_negated, condition) = label_condition(*text, name, args)?;
                negated.push(is_negated);
                conditions.push(condition);
            }
            return match (name, conditions.len()) {
                ("not", 1) => Some((!negated[0], conditions.remove(0))),
                ("not", _) | (_, 0) => None,
                _ if negated.iter().all(|negated| !negated) => {
                    Some((false, predicate(name, conditions)))
                }
                // `not a and not b` is `not (a or b)`, and the other way around.
                _ if negated.iter().all(|negated| *negated) => {
                    let name = if name == "and" { "or" } else { "and" };
                    Some((true, predicate(name, conditions)))
                }
                _ => None,
            };
        }
        name => return Some((false, predicate(name, args.to_vec()))),
    };
    Some((true, predicate(opposite, args.to_vec())))
}
