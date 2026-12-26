//! `repeat()`, and the path filters `simplePath()` and `cyclicPath()`.

use super::*;

/// Every loop adds the whole traversal to the query.
const MAX_LOOPS: i64 = 10;

impl Compiler {
    /// Compiles the steps of a nested traversal.
    pub(super) fn nested_steps(
        &mut self,
        steps: &[Instruction],
        step: &str,
    ) -> Result<(), QueryError> {
        let mut remaining = steps.iter();
        while let Some(instruction) = remaining.next() {
            let operator = instruction.operator.as_str();
            if matches!(operator, "repeat" | "times") {
                self.repeat(instruction, remaining.next())?;
                continue;
            }
            // In repeat(), the path so far is known, unless repeat() itself is nested.
            let on_path = matches!(operator, "as" | "simplePath" | "cyclicPath") && !self.nested;
            if !on_path && !NESTED_STEPS.contains(&operator) {
                return Err(QueryError(format!(
                    "Unsupported step '{operator}' inside {step}"
                )));
            }
            self.apply(instruction, &[])?;
        }
        Ok(())
    }

    /// `repeat(traversal).times(n)` or `times(n).repeat(traversal)`: the steps, `n` times.
    ///
    /// FalkorDB's variable-length paths would leave out walks that use an edge twice.
    pub(super) fn repeat(
        &mut self,
        first: &Instruction,
        second: Option<&Instruction>,
    ) -> Result<(), QueryError> {
        self.value()?;
        let (body, times) = match second {
            Some(second) if first.operator == "repeat" && second.operator == "times" => {
                (first, second)
            }
            Some(second) if first.operator == "times" && second.operator == "repeat" => {
                (second, first)
            }
            _ => {
                return Err(QueryError(
                    "repeat() requires times() directly before or after it".into(),
                ))
            }
        };
        let [Value::Bytecode { steps, sources }] = body.args.as_slice() else {
            return Err(QueryError("repeat() requires one traversal".into()));
        };
        if !sources.is_empty() {
            return Err(QueryError(
                "repeat() requires an anonymous traversal".into(),
            ));
        }
        let times = match times.args.as_slice() {
            [times] => window_bound(times),
            _ => None,
        }
        .filter(|times| (1..=MAX_LOOPS).contains(times))
        .ok_or_else(|| QueryError(format!("times() requires an integer from 1 to {MAX_LOOPS}")))?;
        let outer = self.loops;
        self.loops *= times;
        if self.loops > MAX_LOOPS {
            return Err(QueryError(format!(
                "Nested repeat() steps are limited to {MAX_LOOPS} loops in total"
            )));
        }
        for _ in 0..times {
            self.nested_steps += steps.len() + 1;
            if self.nested_steps > MAX_NESTED_STEPS {
                return Err(QueryError(format!(
                    "Nested traversals are limited to {MAX_NESTED_STEPS} steps in total, and repeat() counts its steps once per loop"
                )));
            }
            self.nested_steps(steps, "repeat()")?;
        }
        self.loops = outer;
        Ok(())
    }

    /// Keeps traversers that have not visited any element twice.
    pub(super) fn simple_path(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        let from = self.simple;
        let repeated = self.repeated_elements(instruction, from)?;
        self.simple = self.history.len();
        for (first, second) in repeated {
            self.predicates.push(if first == second {
                "false".into()
            } else {
                format!("id({first}) <> id({second})")
            });
        }
        Ok(())
    }

    /// Keeps traversers that have visited an element twice.
    pub(super) fn cyclic_path(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        let from = self.simple;
        let repeated = self.repeated_elements(instruction, from)?;
        if repeated.iter().any(|(first, second)| first == second) {
            return Ok(());
        }
        let equal = repeated
            .iter()
            .map(|(first, second)| format!("id({first}) = id({second})"))
            .collect::<Vec<_>>();
        self.predicates.push(if equal.is_empty() {
            "false".into()
        } else {
            format!("({})", equal.join(" OR "))
        });
        Ok(())
    }

    /// The pairs of variables on the path that could be the same element. The second one of each
    /// is at `from` or later.
    fn repeated_elements(
        &self,
        instruction: &Instruction,
        from: usize,
    ) -> Result<Vec<(String, String)>, QueryError> {
        let step = &instruction.operator;
        self.require_element(&format!("{step}()"))?;
        if !instruction.args.is_empty() {
            return Err(QueryError(format!("{step}() does not accept arguments")));
        }
        if self.path_lost || self.nested {
            return Err(QueryError(format!(
                "{step}() requires a known path, so it cannot follow union(), choose(), coalesce(), optional(), or fold(), or be inside another nested traversal than repeat()"
            )));
        }
        let mut pairs = Vec::new();
        for (index, (second, _)) in self.history.iter().enumerate().skip(from) {
            for (first, _) in &self.history[..index] {
                if first.kind == second.kind {
                    pairs.push((first.variable.clone(), second.variable.clone()));
                }
            }
        }
        Ok(pairs)
    }
}
