//! Steps on lists and maps: `unfold()`, `select(keys)`, `select(values)`, and `Scope.local`.

use super::*;
use crate::result_tag::{LIST, SET, VALUE};

/// What is known about a tagged object before the query runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Shape {
    /// `[2, value]`.
    Value,
    /// Any object.
    Object,
    /// `[3, objects]` with only values.
    ValueList,
    /// `[3, objects]`, or `[4, objects]` for a set.
    ObjectList,
}

impl Shape {
    /// The result of `by()` without a traversal.
    pub(super) fn of_modulator(args: &[Value]) -> Self {
        if args.is_empty() {
            Self::Object
        } else {
            Self::Value
        }
    }

    /// What is known about every one of several objects.
    pub(super) fn common(shapes: &[Self]) -> Self {
        match shapes {
            [first, rest @ ..] if rest.iter().all(|shape| shape == first) => *first,
            _ => Self::Object,
        }
    }

    fn is_list(self) -> bool {
        matches!(self, Self::ValueList | Self::ObjectList)
    }
}

/// `project()` and `select()` with several labels keep entries without an object as null.
const ENTRIES: &str = "[entry IN result WHERE entry[1] IS NOT NULL]";

/// Whether a tagged object is a list or set, or a property with a list.
fn is_list() -> String {
    format!("result[0] IN [{LIST}, {SET}] OR typeOf(result[1]) = 'List'")
}

/// Every further scope would add a level of recursion.
pub(super) fn one_scope(step: &str, args: &[Value]) -> Result<(), QueryError> {
    match args {
        [Value::Scope(_), ..] => Err(QueryError(format!("{step}() accepts one Scope"))),
        _ => Ok(()),
    }
}

/// The arguments without `Scope.global`, which is the default.
pub(super) fn without_global(args: &[Value]) -> &[Value] {
    match args {
        [Value::Scope(Scope::Global), args @ ..] => args,
        args => args,
    }
}

/// `count()` of all traversers, not of a list or map in each result.
pub(super) fn is_global_count(step: &Instruction) -> bool {
    step.operator == "count" && without_global(&step.args).is_empty()
}

/// The rows can be maps from `valueMap()` or `elementMap()`, which are kept as they are.
fn inside_map(step: &str) -> QueryError {
    QueryError(format!(
        "{step} is unsupported on the results of valueMap() and elementMap() in by()"
    ))
}

impl Compiler {
    /// A step on the only list or map after `fold()` or `group()`. A local step on it is the same as
    /// the global step on its elements.
    pub(super) fn collected_step(
        &mut self,
        instruction: &Instruction,
        modulators: &[&Instruction],
    ) -> Result<(), QueryError> {
        let step = instruction.operator.as_str();
        match (step, instruction.args.as_slice()) {
            ("unfold", []) => {
                self.output = Output::Rows;
                self.terminal = false;
                // Traversers after fold() or group() have no earlier path.
                self.labels.clear();
                self.path_lost = true;
                if let Some(edge) = &mut self.edge {
                    edge.other = None;
                }
                Ok(())
            }
            ("select", [Value::Column(column)]) if self.output == Output::Map => {
                self.output = match column {
                    Column::Keys => Output::Set,
                    Column::Values => Output::List,
                };
                self.select_column(*column, modulators)
            }
            ("count" | "order" | "limit" | "range" | "skip" | "tail", [Value::Scope(Scope::Local), args @ ..]) => {
                one_scope(step, args)?;
                let instruction = Instruction {
                    operator: step.into(),
                    args: args.to_vec(),
                };
                // Steps check that the traversal has not ended.
                self.terminal = false;
                if step == "tail" {
                    // Like limit(), this works on a list in any order.
                    let limit = self.tail_limit(&instruction)?;
                    self.keep_last(limit)?;
                } else {
                    self.apply(&instruction, modulators)?;
                }
                self.terminal = true;
                match (step, self.output) {
                    ("count", _) => self.output = Output::Rows,
                    ("order", Output::Set) => self.output = Output::List,
                    _ => {}
                }
                Ok(())
            }
            _ => Err(QueryError(format!(
                "After fold(), group(), or groupCount(), {step}() supports only Scope.local, or Column.keys and Column.values of a map"
            ))),
        }
    }

    /// `Scope.local` on a list or map in every result.
    pub(super) fn local_step(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        let step = instruction.operator.as_str();
        self.flush_window();
        let is_map = self.result_kind == ResultKind::Select;
        if step == "order" || !(is_map || self.result_kind == ResultKind::Object) {
            return Err(QueryError(format!(
                "{step}() with Scope.local requires a list or map, such as one from fold() or group(){}",
                if step == "order" { ", as the only result" } else { "" }
            )));
        }
        if !is_map && self.nested_maps && !self.object.is_list() {
            return Err(inside_map(&format!("{step}() with Scope.local")));
        }
        if step == "count" {
            if !instruction.args.is_empty() {
                return Err(QueryError("count() does not accept arguments".into()));
            }
            let size = if is_map {
                format!("size({ENTRIES})")
            } else {
                format!("CASE WHEN {} THEN size(result[1]) ELSE 1 END", is_list())
            };
            self.rows(&size, ResultKind::Property);
            return Ok(());
        }
        if step == "tail" {
            let limit = self.tail_limit(instruction)?;
            // A negative zero would keep everything.
            let range = if limit == 0 {
                "[0..0]".to_owned()
            } else {
                format!("[{}..]", self.parameter(Scalar::Long(-limit)))
            };
            self.slice(&range, is_map);
            return Ok(());
        }
        let (skip, limit) = self.window_bounds(instruction)?;
        let end = match limit {
            Some(limit) => self.parameter(Scalar::Long(skip.saturating_add(limit))),
            None => String::new(),
        };
        let skip = self.parameter(Scalar::Long(skip));
        self.slice(&format!("[{skip}..{end}]"), is_map);
        Ok(())
    }

    /// Keeps a part of the list or map in every result. Anything else stays the same.
    fn slice(&mut self, range: &str, is_map: bool) {
        if is_map {
            self.rows(&format!("{ENTRIES}{range}"), ResultKind::Select);
        } else {
            self.rows(
                &format!(
                    "CASE WHEN {} THEN [result[0], result[1]{range}] ELSE result END",
                    is_list()
                ),
                ResultKind::Object,
            );
        }
    }

    pub(super) fn select_column(
        &mut self,
        column: Column,
        modulators: &[&Instruction],
    ) -> Result<(), QueryError> {
        if !modulators.is_empty() {
            return Err(QueryError(
                "select() of Column.keys or Column.values does not accept by()".into(),
            ));
        }
        let (tag, index) = match column {
            Column::Keys => (SET, 0),
            Column::Values => (LIST, 1),
        };
        match self.result_kind {
            ResultKind::Entry => {
                let shape = [self.entry.0, self.entry.1][index];
                self.object_rows(&format!("result[{index}]"), shape);
            }
            ResultKind::Select => {
                let object = match column {
                    Column::Keys => format!("[{VALUE}, entry[0]]"),
                    Column::Values => "entry[1]".into(),
                };
                self.rows(
                    &format!("[{tag}, [entry IN {ENTRIES} | {object}]]"),
                    ResultKind::Object,
                );
                let shape = [self.entry.0, self.entry.1][index];
                self.object = match shape {
                    Shape::Value => Shape::ValueList,
                    _ => Shape::ObjectList,
                };
            }
            _ => {
                return Err(QueryError(
                    "select(keys) and select(values) require a map from group(), groupCount(), project(), or select() with several labels".into(),
                ))
            }
        }
        Ok(())
    }

    pub(super) fn unfold(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        if !instruction.args.is_empty() {
            return Err(QueryError("unfold() does not accept arguments".into()));
        }
        match self.result_kind {
            // Not a collection, so it stays the same.
            ResultKind::Vertex | ResultKind::Edge => self.visit(),
            ResultKind::Scalar => {}
            // A property can be a list.
            ResultKind::Property => self.unwind(
                "CASE typeOf(result) WHEN 'List' THEN result ELSE [result] END",
            ),
            ResultKind::Select => {
                self.unwind(ENTRIES);
                self.rows(&format!("[[{VALUE}, result[0]], result[1]]"), ResultKind::Entry);
            }
            ResultKind::Object if self.object.is_list() => {
                let shape = match self.object {
                    Shape::ValueList => Shape::Value,
                    _ => Shape::Object,
                };
                self.unwind("result[1]");
                self.object_rows("result", shape);
            }
            ResultKind::Object if self.nested_maps => return Err(inside_map("unfold()")),
            // The rows can be elements, values, and lists.
            ResultKind::Object => self.unwind(&format!(
                "CASE WHEN result[0] IN [{LIST}, {SET}] THEN result[1] \
                 WHEN typeOf(result[1]) = 'List' THEN [value IN result[1] | [{VALUE}, value]] ELSE [result] END",
            )),
            _ => {
                return Err(QueryError(
                    "unfold() requires elements, values, a list from fold() or group(), or a map from group(), groupCount(), project(), or select() with several labels".into(),
                ))
            }
        }
        Ok(())
    }

    /// The value to sort map entries by.
    pub(super) fn entry_value(&self, column: Column) -> Result<String, QueryError> {
        let (index, shape) = match column {
            Column::Keys => (0, self.entry.0),
            Column::Values => (1, self.entry.1),
        };
        if shape != Shape::Value {
            return Err(QueryError(
                "order() by the keys or values of a map requires single values, not elements or lists".into(),
            ));
        }
        Ok(format!("result[{index}][1]"))
    }

    /// Cuts long lists to one more than allowed, so that the reader of the result notices. Earlier
    /// steps need the whole lists.
    pub(super) fn cap_lists(&mut self) -> String {
        let limit = self.max_results as i64 + 1;
        let (before, list, after) = match self.result_kind {
            ResultKind::Select if self.nested_lists => {
                let limit = self.parameter(Scalar::Long(limit));
                return format!(
                    " WITH [entry IN result | [entry[0], CASE entry[1][0] WHEN {LIST} THEN [{LIST}, entry[1][1][0..{limit}]] ELSE entry[1] END]] AS result"
                );
            }
            ResultKind::Entry if self.entry.1.is_list() => ("[result[0], ", "result[1]", "]"),
            ResultKind::Object if self.object.is_list() => ("", "result", ""),
            _ => return String::new(),
        };
        let limit = self.parameter(Scalar::Long(limit));
        format!(" WITH {before}[{list}[0], {list}[1][0..{limit}]]{after} AS result")
    }

    /// Rows that are the tagged objects in `expression`.
    fn object_rows(&mut self, expression: &str, shape: Shape) {
        if shape == Shape::Value {
            self.rows(&format!("{expression}[1]"), ResultKind::Property);
        } else {
            self.rows(expression, ResultKind::Object);
            self.object = shape;
        }
    }

    fn rows(&mut self, expression: &str, result_kind: ResultKind) {
        self.tail.push_str(&format!(" WITH {expression} AS result"));
        self.result_kind = result_kind;
        self.order_keys.clear();
    }

    fn unwind(&mut self, expression: &str) {
        self.tail
            .push_str(&format!(" UNWIND {expression} AS item WITH item AS result"));
        self.order_keys.clear();
    }
}
