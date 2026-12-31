//! `match()`: a join of patterns, which FalkorDB can compile as one `MATCH` after the other.

use super::*;

/// `as(start)`, steps, and maybe `as(end)`.
struct Pattern<'a> {
    start: &'a str,
    steps: &'a [Instruction],
    end: Option<&'a str>,
    /// Labels that `where()` steps inside compare with.
    compared: Vec<&'a str>,
}

enum Condition<'a> {
    /// `where(pattern)` or `not(pattern)`.
    Nested(&'a str, Pattern<'a>),
    /// `where(variable, predicate)`, with the variables of both sides.
    Compare(&'a Instruction, [&'a str; 2]),
}

impl Compiler {
    /// Starts from a variable that no pattern ends in. A pattern that ends in a known variable only
    /// keeps the traversers that arrive there.
    pub(super) fn match_step(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        self.require_element("match()")?;
        self.require_unsequenced("match()")?;
        let mut patterns = Vec::new();
        let mut conditions = Vec::new();
        self.patterns(&instruction.args, &mut patterns, &mut conditions)?;

        let mut variables: Vec<&str> = Vec::new();
        for pattern in &patterns {
            for variable in [Some(pattern.start), pattern.end].into_iter().flatten() {
                if !variables.contains(&variable) {
                    variables.push(variable);
                }
            }
        }
        let mut roots = variables.iter().filter(|variable| {
            !patterns
                .iter()
                .any(|pattern| pattern.end == Some(**variable))
        });
        let first = patterns
            .first()
            .ok_or_else(|| QueryError("match() requires a pattern that starts with as()".into()))?;
        let root = *roots.next().unwrap_or(&first.start);
        let known = |compiler: &Self, variable: &str| {
            compiler
                .labels
                .iter()
                .any(|(existing, _)| existing == variable)
        };
        // Like TinkerPop, starts from earlier labels if a pattern starts with one of them.
        if !patterns.iter().any(|pattern| known(self, pattern.start)) {
            if roots.next().is_some() {
                return Err(unsolvable());
            }
            self.name(root);
        }
        self.path_lost = true;
        // Whether the variables that a pattern compares with are known.
        let comparable = |compiler: &Self, pattern: &Pattern| {
            pattern
                .compared
                .iter()
                .all(|label| !variables.contains(label) || known(compiler, label))
        };

        let mut patterns = patterns.into_iter().collect::<VecDeque<_>>();
        while !(patterns.is_empty() && conditions.is_empty()) {
            // Filters come first, so that later patterns start from fewer traversers.
            let ready = conditions.iter().position(|condition| match condition {
                Condition::Nested(_, pattern) => {
                    [Some(pattern.start), pattern.end]
                        .into_iter()
                        .flatten()
                        .all(|variable| known(self, variable))
                        && comparable(self, pattern)
                }
                Condition::Compare(_, variables) => {
                    variables.iter().all(|variable| known(self, variable))
                }
            });
            if let Some(index) = ready {
                match conditions.remove(index) {
                    Condition::Compare(step, _) => {
                        self.count_steps(std::slice::from_ref(step))?;
                        self.where_step(step, &[])?;
                    }
                    Condition::Nested(step, pattern) => {
                        self.go_to(pattern.start)?;
                        let mut steps = pattern.steps.to_vec();
                        steps.extend(pattern.end.map(arrives_at));
                        let traversal = Value::Bytecode {
                            steps,
                            sources: vec![],
                        };
                        let matches = self.condition(&traversal, "match()")?;
                        let test = if step == "not" { "= 0" } else { "> 0" };
                        self.predicates.push(format!("{matches} {test}"));
                    }
                }
                continue;
            }
            let ready = |pattern: &Pattern| known(self, pattern.start) && comparable(self, pattern);
            let index = patterns.iter().position(ready).ok_or_else(unsolvable)?;
            let pattern = patterns.remove(index).expect("the index was just found");
            self.go_to(pattern.start)?;
            self.count_steps(pattern.steps)?;
            // Steps inside a pattern do not see the path or labels of the others.
            let nested = std::mem::replace(&mut self.nested, true);
            self.nested_steps(pattern.steps, "match()")?;
            self.nested = nested;
            self.require_element("A pattern of match()")?;
            match pattern.end {
                Some(end) if known(self, end) => self.where_step(&arrives_at(end), &[])?,
                Some(end) => self.name(end),
                None => {}
            }
        }
        self.matched = Some(variables.into_iter().map(String::from).collect());
        Ok(())
    }

    /// Compiles the map of all variables, unless the step needs only the variables.
    pub(super) fn finish_match(&mut self, next: &Instruction) -> Result<(), QueryError> {
        if self.matched.is_none() {
            return Ok(());
        }
        match (next.operator.as_str(), next.args.as_slice()) {
            ("select", args) if args.iter().all(|arg| matches!(arg, Value::String(_))) => {
                self.matched = None;
                Ok(())
            }
            ("limit" | "range" | "skip", [Value::Scope(Scope::Local), ..]) => {
                self.materialize_match()
            }
            ("where", [Value::String(_), _])
            | ("identity", [])
            | ("limit" | "range" | "skip", _) => Ok(()),
            _ if collections::is_global_count(next) => Ok(()),
            _ => self.materialize_match(),
        }
    }

    pub(super) fn materialize_match(&mut self) -> Result<(), QueryError> {
        let Some(variables) = self.matched.take() else {
            return Ok(());
        };
        if self.terminal {
            return Ok(());
        }
        self.flush_window();
        let mut pairs = Vec::with_capacity(variables.len());
        for variable in variables {
            let binding = self.labeled(&variable, "match()")?;
            let object = self.modulated(&binding, &[])?;
            let label = self.parameter(Scalar::String(variable));
            pairs.push(format!("[{label}, {object}]"));
        }
        self.composite(pairs, ResultKind::Select);
        self.entry = (Shape::Value, Shape::Object);
        Ok(())
    }

    /// Splits the arguments of `match()` and of `and()` inside it.
    fn patterns<'a>(
        &self,
        traversals: &'a [Value],
        patterns: &mut Vec<Pattern<'a>>,
        conditions: &mut Vec<Condition<'a>>,
    ) -> Result<(), QueryError> {
        if traversals.len() > MAX_ARGUMENTS {
            return Err(QueryError(format!(
                "match() accepts at most {MAX_ARGUMENTS} patterns"
            )));
        }
        for traversal in traversals {
            // Each of them has at least one step, so the later check would fail too.
            if patterns.len() + conditions.len() >= MAX_NESTED_STEPS {
                return Err(QueryError(format!(
                    "Nested traversals are limited to {MAX_NESTED_STEPS} steps in total"
                )));
            }
            let steps = match traversal {
                Value::Bytecode { steps, sources } if sources.is_empty() => steps.as_slice(),
                _ => return Err(QueryError("match() requires anonymous traversals".into())),
            };
            let [step] = steps else {
                patterns.push(Pattern::new(steps)?);
                continue;
            };
            match (step.operator.as_str(), step.args.as_slice()) {
                ("and", traversals @ [_, ..]) => {
                    self.patterns(traversals, patterns, conditions)?;
                }
                (operator @ ("where" | "not"), [Value::Bytecode { steps, sources }])
                    if sources.is_empty() =>
                {
                    conditions.push(Condition::Nested(operator, Pattern::new(steps)?));
                }
                ("where", [Value::String(left), Value::Predicate { args, .. }]) => {
                    let [Value::String(right)] = args.as_slice() else {
                        return Err(QueryError(
                            "where() in match() supports only P.eq(label) and P.neq(label)".into(),
                        ));
                    };
                    conditions.push(Condition::Compare(step, [left, right]));
                }
                _ => {
                    return Err(QueryError(format!(
                        "Unsupported pattern '{}' in match()",
                        step.operator
                    )))
                }
            }
        }
        Ok(())
    }

    fn go_to(&mut self, variable: &str) -> Result<(), QueryError> {
        let binding = self.labeled(variable, "match()")?;
        self.go_to_element(binding);
        Ok(())
    }

    /// Names the current element.
    fn name(&mut self, variable: &str) {
        let binding = Binding {
            present: None,
            variable: self.current.clone(),
            kind: self.kind,
            edge: self.edge.clone(),
        };
        self.labels.push((variable.to_owned(), binding));
    }
}

impl<'a> Pattern<'a> {
    fn new(steps: &'a [Instruction]) -> Result<Self, QueryError> {
        let variable = |step: &'a Instruction| match (step.operator.as_str(), step.args.as_slice())
        {
            ("as", [Value::String(variable)]) => Some(variable.as_str()),
            _ => None,
        };
        let Some((start, steps)) = steps
            .split_first()
            .and_then(|(first, steps)| Some((variable(first)?, steps)))
        else {
            return Err(QueryError(
                "Every pattern of match() must start with as() and one label".into(),
            ));
        };
        let (end, steps) = match steps.split_last() {
            Some((last, steps)) if last.operator == "as" => match variable(last) {
                Some(end) => (Some(end), steps),
                None => {
                    return Err(QueryError(
                        "A pattern of match() can end with only one label".into(),
                    ))
                }
            },
            _ => (None, steps),
        };
        if steps.iter().all(|step| step.operator == "identity") {
            return Err(QueryError(
                "Every pattern of match() requires steps after as()".into(),
            ));
        }
        let mut compared = Vec::new();
        compared_labels(steps, &mut compared);
        Ok(Self {
            start,
            steps,
            end,
            compared,
        })
    }
}

fn compared_labels<'a>(steps: &'a [Instruction], labels: &mut Vec<&'a str>) {
    for step in steps {
        for arg in &step.args {
            match arg {
                Value::Bytecode { steps, .. } => compared_labels(steps, labels),
                Value::String(label) if step.operator == "where" => labels.push(label),
                Value::Predicate { args, .. } if step.operator == "where" => {
                    labels.extend(args.iter().filter_map(|arg| match arg {
                        Value::String(label) => Some(label.as_str()),
                        _ => None,
                    }));
                }
                _ => {}
            }
        }
    }
}

fn arrives_at(variable: &str) -> Instruction {
    Instruction {
        operator: "where".into(),
        args: vec![Value::Predicate {
            text: false,
            name: "eq".into(),
            args: vec![Value::String(variable.into())],
        }],
    }
}

fn unsolvable() -> QueryError {
    QueryError(
        "The patterns of match() must all follow from one variable, or from earlier as() labels"
            .into(),
    )
}
