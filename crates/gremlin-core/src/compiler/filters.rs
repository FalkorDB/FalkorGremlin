//! Filter steps: `has()`, `hasLabel()`, `hasId()`, `where()`, and `not()`.

use super::*;

fn membership_test(expression: &str, parameters: &[String], negate: bool) -> String {
    // A single-value equality lets FalkorDB seek IDs instead of scanning.
    match (parameters, negate) {
        ([value], false) => format!("{expression} = {value}"),
        ([value], true) => format!("{expression} <> {value}"),
        // `null IN []` is false, so an empty negation must still require the property.
        ([], true) => format!("{expression} IS NOT NULL"),
        (_, false) => format!("{expression} IN [{}]", parameters.join(", ")),
        (_, true) => format!("NOT {expression} IN [{}]", parameters.join(", ")),
    }
}

impl Compiler {
    pub(super) fn has_label(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        self.label_filter(&instruction.args, "hasLabel()")
    }

    fn label_filter(&mut self, args: &[Value], step: &str) -> Result<(), QueryError> {
        let variable = self.require_element(step)?;
        if args.is_empty() {
            return Err(QueryError(format!("{step} requires at least one label")));
        }
        let names = args
            .iter()
            .map(|label| match label {
                Value::String(label) => Some(label.as_str()),
                _ => None,
            })
            .collect::<Option<Vec<_>>>();
        // A pattern can require any of several relationship types, but not any of several labels.
        if names.is_some_and(|names| {
            (names.len() == 1 || self.kind == Element::Edge)
                && self.clauses.match_labels(&variable, &names)
        }) {
            return Ok(());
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

    /// A FalkorDB vertex can have several labels. In an `and()`, the parts without negations must
    /// hold for the same label, and every other part is tested by itself. That makes a predicate and
    /// its negation exact opposites, also when a driver has already moved the negation to the parts.
    fn vertex_label_predicate(
        &mut self,
        variable: &str,
        text: bool,
        name: &str,
        args: &[Value],
        step: &str,
    ) -> Result<String, QueryError> {
        let labels = format!("labels({variable})");
        let test = LabelTest::new(text, name, args, false)?;
        self.vertex_label_test(&test, &labels, step)
    }

    fn vertex_label_test(
        &mut self,
        test: &LabelTest,
        labels: &str,
        step: &str,
    ) -> Result<String, QueryError> {
        let (all, tests) = match test {
            _ if test.negated().is_some() => return self.label_test(test, labels, step),
            LabelTest::All(tests) => (true, tests),
            LabelTest::Any(tests) => (false, tests),
            LabelTest::One { .. } => unreachable!("a single test is positive or negated"),
        };
        let mut parts = Vec::with_capacity(tests.len());
        for negated in [false, true] {
            let group = tests
                .iter()
                .filter(|test| test.negated() == Some(negated))
                .cloned()
                .collect::<Vec<_>>();
            if !group.is_empty() {
                parts.push(self.label_test(&LabelTest::group(all, group), labels, step)?);
            }
        }
        for test in tests.iter().filter(|test| test.negated().is_none()) {
            parts.push(self.vertex_label_test(test, labels, step)?);
        }
        let joint = if all { " AND " } else { " OR " };
        Ok(format!("({})", parts.join(joint)))
    }

    /// Compiles a test whose parts are all positive, or all negated, over all labels.
    fn label_test(
        &mut self,
        test: &LabelTest,
        labels: &str,
        step: &str,
    ) -> Result<String, QueryError> {
        let (not, matches) = if test.negated() == Some(true) {
            ("NOT ", self.one_label_test(&test.opposite(), step)?)
        } else {
            ("", self.one_label_test(test, step)?)
        };
        Ok(format!("{not}any(label IN {labels} WHERE {matches})"))
    }

    /// Compiles a test without negated parts for one label.
    fn one_label_test(&mut self, test: &LabelTest, step: &str) -> Result<String, QueryError> {
        let (tests, joint) = match test {
            LabelTest::One {
                text, name, args, ..
            } => return self.predicate("label", *text, name, args, label_name, step),
            LabelTest::All(tests) => (tests, " AND "),
            LabelTest::Any(tests) => (tests, " OR "),
        };
        let mut parts = Vec::with_capacity(tests.len());
        for test in tests {
            parts.push(self.one_label_test(test, step)?);
        }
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

    pub(super) fn filter_property(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        let (step, expression, convert) = if instruction.operator == "hasKey" {
            (
                "hasKey()",
                "result[1]",
                label_name as fn(&Value) -> Option<Scalar>,
            )
        } else {
            (
                "hasValue()",
                "result[2]",
                scalar as fn(&Value) -> Option<Scalar>,
            )
        };
        if !matches!(self.result_kind, ResultKind::Properties { .. }) {
            return Err(QueryError(format!(
                "{step} requires properties from properties()"
            )));
        }
        let predicate = match instruction.args.as_slice() {
            [Value::Predicate { text, name, args }] => {
                self.predicate(expression, *text, name, args, convert, step)?
            }
            args if !args.is_empty() && args.len() <= MAX_ARGUMENTS => {
                // An emitted property has a name and a value. Null literals never match it.
                let mut values = Vec::new();
                for value in args {
                    if matches!(value, Value::Null) {
                        continue;
                    }
                    let value = convert(value).ok_or_else(|| {
                        QueryError(format!(
                            "{step} requires supported literals or one predicate"
                        ))
                    })?;
                    values.push(self.parameter(value));
                }
                membership_test(expression, &values, false)
            }
            _ => {
                return Err(QueryError(format!(
                    "{step} requires between 1 and {MAX_ARGUMENTS} arguments"
                )))
            }
        };
        self.tail
            .push_str(&format!(" WITH result WHERE {predicate}"));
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
        Ok(membership_test(expression, &parameters, negate))
    }

    pub(super) fn where_step(
        &mut self,
        instruction: &Instruction,
        modulators: &[&Instruction],
    ) -> Result<(), QueryError> {
        let current = self.require_element("where()")?;
        let property = match modulators {
            [] => None,
            [by] => {
                let [Value::String(key)] = by.args.as_slice() else {
                    return Err(QueryError("where() by() requires a property key".into()));
                };
                Some(cypher_identifier(key)?)
            }
            _ => return Err(QueryError("where() accepts only one by()".into())),
        };
        let (left, predicate) = match instruction.args.as_slice() {
            [traversal @ Value::Bytecode { .. }] => {
                if property.is_some() {
                    return Err(QueryError("where() by() requires a label predicate".into()));
                }
                let matches = self.condition(traversal, "where()")?;
                self.predicates.push(format!("{matches} > 0"));
                return Ok(());
            }
            [predicate] => (
                Binding {
                    present: None,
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
        if let Some(key) = property {
            for binding in [&left, &right] {
                if let Some(present) = &binding.present {
                    self.predicates.push(format!("({present})"));
                }
            }
            // Neither comparison survives a missing property, since Cypher yields null.
            self.predicates.push(format!(
                "{}.{key} {operator} {}.{key}",
                left.variable, right.variable
            ));
            return Ok(());
        }
        if left.kind != right.kind {
            // A vertex and an edge are never equal, even with the same ID.
            self.predicates.push((operator == "<>").to_string());
            return Ok(());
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

/// A label predicate with every negation moved to its single tests.
#[derive(Clone)]
enum LabelTest<'a> {
    One {
        negated: bool,
        text: bool,
        name: &'a str,
        args: &'a [Value],
    },
    All(Vec<LabelTest<'a>>),
    Any(Vec<LabelTest<'a>>),
}

impl<'a> LabelTest<'a> {
    fn new(
        text: bool,
        name: &'a str,
        args: &'a [Value],
        negated: bool,
    ) -> Result<Self, QueryError> {
        let (name, negated) = match name {
            "neq" => ("eq", !negated),
            "without" => ("within", !negated),
            "notStartingWith" => ("startingWith", !negated),
            "notEndingWith" => ("endingWith", !negated),
            "notContaining" => ("containing", !negated),
            "and" | "or" | "not" => {
                if args.is_empty()
                    || args.len() > MAX_ARGUMENTS
                    || (name == "not" && args.len() > 1)
                {
                    return Err(QueryError(format!(
                        "P.{name}() has an unsupported number of predicates"
                    )));
                }
                let negated = negated != (name == "not");
                let mut tests = Vec::with_capacity(args.len());
                for argument in args {
                    let Value::Predicate { text, name, args } = argument else {
                        return Err(QueryError(format!("P.{name}() requires predicates")));
                    };
                    tests.push(Self::new(*text, name, args, negated)?);
                }
                return Ok(Self::group((name == "or") == negated, tests));
            }
            name => (name, negated),
        };
        Ok(Self::One {
            negated,
            text,
            name,
            args,
        })
    }

    /// Joins tests, and merges nested groups of the same kind.
    fn group(all: bool, tests: Vec<Self>) -> Self {
        let mut merged = Vec::with_capacity(tests.len());
        for test in tests {
            match test {
                Self::All(tests) if all => merged.extend(tests),
                Self::Any(tests) if !all => merged.extend(tests),
                test => merged.push(test),
            }
        }
        match merged.len() {
            1 => merged.remove(0),
            _ if all => Self::All(merged),
            _ => Self::Any(merged),
        }
    }

    /// Whether all single tests are negated, or `None` if only some are.
    fn negated(&self) -> Option<bool> {
        match self {
            Self::One { negated, .. } => Some(*negated),
            Self::All(tests) | Self::Any(tests) => {
                let first = tests.first()?.negated()?;
                tests[1..]
                    .iter()
                    .all(|test| test.negated() == Some(first))
                    .then_some(first)
            }
        }
    }

    fn opposite(&self) -> Self {
        let opposites = |tests: &[Self]| tests.iter().map(Self::opposite).collect();
        match self {
            Self::One {
                negated,
                text,
                name,
                args,
            } => Self::One {
                negated: !negated,
                text: *text,
                name,
                args,
            },
            Self::All(tests) => Self::Any(opposites(tests)),
            Self::Any(tests) => Self::All(opposites(tests)),
        }
    }
}
