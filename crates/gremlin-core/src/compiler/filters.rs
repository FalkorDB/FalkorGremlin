//! Filter steps: `has()`, `hasLabel()`, `hasId()`, `where()`, and `not()`.

use super::*;

impl Compiler {
    pub(super) fn has_label(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        let variable = self.require_vertex("hasLabel")?.to_owned();
        if instruction.args.is_empty() {
            return Err(QueryError("hasLabel() requires at least one label".into()));
        }
        let mut labels = Vec::with_capacity(instruction.args.len());
        for label in &instruction.args {
            let Value::String(label) = label else {
                return Err(QueryError("hasLabel() arguments must be strings".into()));
            };
            labels.push(self.parameter(Scalar::String(label.clone())));
        }
        let terms = labels
            .iter()
            .map(|label| format!("{label} IN labels({variable})"))
            .collect::<Vec<_>>();
        self.predicates.push(format!("({})", terms.join(" OR ")));
        Ok(())
    }

    pub(super) fn has(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        let variable = self.require_element("has()")?;
        let (key, value) = match instruction.args.as_slice() {
            [Value::String(key)] => {
                let key = cypher_identifier(key)?;
                self.predicates.push(format!("{variable}.{key} IS NOT NULL"));
                return Ok(());
            }
            [Value::String(key), value] => (key, value),
            [Value::String(label), Value::String(key), value] => {
                if self.kind != Element::Vertex {
                    return Err(QueryError(
                        "has() with a label requires a vertex traverser".into(),
                    ));
                }
                let label = self.parameter(Scalar::String(label.clone()));
                self.predicates
                    .push(format!("{label} IN labels({variable})"));
                (key, value)
            }
            [_] | [_, _] => {
                return Err(QueryError("has() property keys must be strings".into()));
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
        let variable = self.require_element("hasId()")?;
        let expression = format!("id({variable})");
        let predicate = match instruction.args.as_slice() {
            [] => return Err(QueryError("hasId() requires at least one id".into())),
            [Value::Predicate { text, name, args }] => {
                self.predicate(&expression, *text, name, args, integer_id, "hasId()")?
            }
            args => self.membership(&expression, args, false, integer_id, "hasId()")?,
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
                if step == "hasId()" {
                    return Err(QueryError(
                        "hasId() does not support TextP predicates".into(),
                    ));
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
