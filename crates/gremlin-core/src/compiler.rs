//! Compiles Gremlin bytecode to one parameterized Cypher query.

mod branches;
mod collections;
mod filters;
mod local;
mod loops;
mod matching;
mod projections;
mod results;
#[cfg(test)]
mod tests;
mod traverse;
mod writes;

use crate::options::{graph_name, request_options, RequestOptions};
use crate::protocol::{Column, Instruction, Merge, Order, Request, Scope, Value};
use crate::{Direction, Token};
use branches::identity;
use collections::Shape;
use results::reduce_clause;
use std::collections::VecDeque;
use std::fmt;
use writes::{drops_all, reject_edge_cardinality, single_element_update};

const VERTEX_COLUMNS: &str = "id(result), coalesce(head(labels(result)), '')";
const EDGE_COLUMNS: &str = "id(result), type(result), id(in_vertex), coalesce(head(labels(in_vertex)), ''), id(out_vertex), coalesce(head(labels(out_vertex)), '')";

#[derive(Clone, Debug, PartialEq)]
pub enum Scalar {
    Boolean(bool),
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    String(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResultKind {
    Scalar,
    Property,
    Vertex,
    Edge,
    /// `valueMap()` rows as `[[key, value], ...]`; vertex values are wrapped in lists.
    ValueMap {
        edge: bool,
    },
    /// `properties()` rows as `[element id, key, value]`.
    Properties {
        edge: bool,
    },
    /// `elementMap()` rows as `[id, label, pairs]`, plus in/out vertex id and label for edges.
    ElementMap {
        edge: bool,
    },
    /// `project()`, or `select()` with several labels, as `[[label, object], ...]` with tagged
    /// objects. Entries without an object are left out.
    Select,
    /// An entry of a map, such as the one from `group()`, as `[key, value]` with tagged objects.
    Entry,
    /// One tagged object: an element, a value, or a collection.
    Object,
    /// `path()` as `[[labels, object], ...]` with tagged objects.
    Path,
    /// `sum()`, `min()`, `max()`, or `mean()`. One row with the value types, the number of values, and
    /// then for `min()` and `max()` the value and its JSON. The others return numbers as text: the
    /// sum of the doubles, which can be `inf` and is not JSON then, and the sums of the high, middle, and low digits of the integers in base
    /// `2^22`. FalkorDB adds integers as doubles, so only sums of small numbers are exact.
    Reduce(Reduce),
    /// The traversal yields no results, whatever rows the query returns.
    Empty,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Output {
    /// One result for each row.
    Rows,
    /// `fold()`: all rows together are one list.
    List,
    /// `group()` and `groupCount()`: all rows together are one map.
    Map,
    /// `select(keys)` after `group()`: all rows together are one set.
    Set,
    /// `discard()`: nothing, once the rows have been checked.
    Nothing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reduce {
    Sum,
    Min,
    Max,
    Mean,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryError(pub String);

impl fmt::Display for QueryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for QueryError {}

#[derive(Clone, Debug, PartialEq)]
pub struct CompiledQuery {
    pub text: String,
    pub kind: ResultKind,
    pub max_results: usize,
    pub is_write: bool,
    /// Deletes every vertex or edge because nothing narrows the traversal.
    pub drops_all: bool,
    /// The last row is all nulls. Without it, FalkorDB truncated the result.
    pub has_end_marker: bool,
    pub output: Output,
}

/// A compiled traversal together with the client metadata validated during compilation.
#[derive(Debug)]
pub struct CompiledRequest<'a> {
    pub query: CompiledQuery,
    pub options: RequestOptions,
    pub graph: &'a str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Element {
    Vertex,
    Edge,
    Value,
}

/// Endpoints of the current edge traverser as Cypher expressions. They are bound variable
/// names unless the edge was reached undirected, in which case they are `startNode()`/`endNode()`.
#[derive(Clone, Debug)]
struct EdgeContext {
    out_vertex: String,
    in_vertex: String,
    other: Option<String>,
}

/// An element the traverser visited, which stays bound for `select()` and `path()`.
#[derive(Clone, Debug)]
struct Binding {
    variable: String,
    kind: Element,
    edge: Option<EdgeContext>,
    /// A condition for elements that only some paths have, because loops can end early.
    present: Option<String>,
}

#[derive(Clone, Debug)]
enum Projection {
    Expression(String),
    Unwind(String),
}

/// Half-open window over the current traversers, not yet written to the query.
#[derive(Clone, Copy, Debug)]
struct Window {
    skip: i64,
    limit: Option<i64>,
}

const MAX_ARGUMENTS: usize = 128;
/// Precedes every SKIP and LIMIT. FalkorDB 6 applies them to the first of several MATCH hops, which
/// loses rows (FalkorDB/FalkorDB#2957); it does not push them below UNWIND.
const WINDOW_BARRIER: &str = "UNWIND [0] AS barrier";
/// With a limit up to this size, FalkorDB sorts faster when it keeps only the first rows. With 10,001
/// rows, the default result cap, that is slower than sorting everything.
const MAX_TOP_ROWS: i64 = 1000;
/// Total steps in all nested traversals of a request, which bounds the generated query.
const MAX_NESTED_STEPS: usize = 64;
/// Steps that keep their meaning when compiled into a per-traverser subquery.
/// `repeat()` and its modulators.
const LOOP_STEPS: [&str; 4] = ["repeat", "times", "until", "emit"];

const NESTED_STEPS: [&str; 30] = [
    "identity", "hasLabel", "has", "hasId", "out", "in", "both", "outE", "inE", "bothE", "inV",
    "outV", "otherV", "id", "label", "values", "where", "not", "union", "choose", "hasNot", "is",
    "and", "or", "filter", "bothV", "coalesce", "optional", "constant", "local",
];

fn by_modulators<'a>(
    remaining: &mut std::iter::Peekable<impl Iterator<Item = &'a Instruction>>,
) -> Vec<&'a Instruction> {
    std::iter::from_fn(|| remaining.next_if(|next| next.operator == "by")).collect()
}

#[derive(Default)]
struct Allocation {
    params: Vec<Scalar>,
    variable_index: usize,
    nested_steps: usize,
}

impl Allocation {
    fn subquery(&mut self) -> Self {
        Self {
            params: std::mem::take(&mut self.params),
            variable_index: self.variable_index,
            nested_steps: self.nested_steps,
        }
    }

    fn charge(&mut self, steps: &[Instruction]) -> bool {
        // Each branch costs a step, so empty branches cannot multiply the query for free.
        self.nested_steps += steps.len() + 1;
        self.nested_steps <= MAX_NESTED_STEPS
    }
}

struct Compiler {
    clauses: String,
    /// Where a label can be added to each new variable of the last MATCH, as offsets in `clauses`.
    slots: Vec<(String, usize)>,
    /// The length of `clauses` after the last MATCH. Once a clause follows, the slots are closed.
    match_end: usize,
    predicates: Vec<String>,
    allocation: Allocation,
    bound: Vec<String>,
    current: String,
    kind: Element,
    edge: Option<EdgeContext>,
    projection: Option<Projection>,
    result_kind: ResultKind,
    dedup: bool,
    window: Option<Window>,
    /// The ORDER BY of the last order() step, until the next step shows whether a limit follows.
    sort: Option<String>,
    /// Clauses applied to `result` after the projection, in traversal order.
    tail: String,
    /// Sort keys of earlier order() steps, which break ties in later ones.
    order_keys: Vec<String>,
    /// dedup() followed an order(), whose element keys are then out of scope.
    dedup_dropped_keys: bool,
    /// There was an order() step.
    ordered: bool,
    /// An order() or range step has fixed the traverser sequence.
    sequenced: bool,
    /// Visited elements in path order, each with its `as()` labels.
    history: Vec<(Binding, Vec<String>)>,
    labels: Vec<(String, Binding)>,
    /// This many elements at the start of the path are known to be different.
    simple: usize,
    /// Branches visit different elements, so the path after them is not known statically.
    path_lost: bool,
    /// The variables of a `match()` whose map of them is not compiled yet, because the next steps
    /// may use only some of them.
    matched: Option<Vec<String>>,
    /// Loops that can end early: where the path continues after them, and how many elements each
    /// loop adds.
    shifts: Vec<(usize, usize)>,
    /// The current element is not the last one of `history`, but of a loop that ended early.
    ended_early: bool,
    /// The bound variables from outside of this subquery.
    imported: Vec<String>,
    /// Inside a loop that can end early.
    can_end_early: bool,
    /// Inside a nested traversal, which does not know the path of its traverser.
    nested: bool,
    /// How often the enclosing `repeat()` steps run their traversal.
    loops: i64,
    count: bool,
    /// After `fold()` or `group()`, all rows together are the only traverser.
    output: Output,
    /// The key and the value of rows of kind `Entry`.
    entry: (Shape, Shape),
    /// The rows of kind `Object`.
    object: Shape,
    /// A `by()` traversal ends in `fold()`.
    nested_lists: bool,
    drop: bool,
    /// Keys of the last `properties()` step, for a `drop()` after it.
    property_keys: Vec<String>,
    /// Writes are exempt from the result limit, so their windows are too.
    is_write: bool,
    /// `property()` keys and values to set on every result.
    updates: Vec<(String, String)>,
    terminal: bool,
    drop_null: bool,
    max_results: usize,
    /// FalkorDB collapses parallel edges whose alias is never referenced, so traversed edges
    /// must be projected before the result to preserve Gremlin traverser multiplicity.
    project_edges: bool,
}

impl Compiler {
    fn new() -> Self {
        Self {
            clauses: String::new(),
            slots: Vec::new(),
            match_end: 0,
            predicates: Vec::new(),
            allocation: Allocation::default(),
            bound: Vec::new(),
            current: String::new(),
            kind: Element::Vertex,
            edge: None,
            projection: None,
            result_kind: ResultKind::Vertex,
            dedup: false,
            window: None,
            sort: None,
            tail: String::new(),
            order_keys: Vec::new(),
            dedup_dropped_keys: false,
            ordered: false,
            sequenced: false,
            history: Vec::new(),
            labels: Vec::new(),
            simple: 0,
            path_lost: false,
            matched: None,
            shifts: Vec::new(),
            ended_early: false,
            imported: Vec::new(),
            can_end_early: false,
            nested: false,
            loops: 1,
            count: false,
            output: Output::Rows,
            entry: (Shape::Object, Shape::Object),
            object: Shape::Object,
            nested_lists: false,
            drop: false,
            property_keys: Vec::new(),
            is_write: false,
            updates: Vec::new(),
            terminal: false,
            drop_null: false,
            max_results: 10_000,
            project_edges: false,
        }
    }

    /// Starts a subquery at the current traverser. Callers decide whether it follows the same path.
    fn subquery(&mut self) -> Self {
        Self {
            allocation: self.allocation.subquery(),
            bound: self.bound.clone(),
            current: self.current.clone(),
            kind: self.kind,
            edge: self.edge.clone(),
            result_kind: self.result_kind,
            labels: self.labels.clone(),
            loops: self.loops,
            max_results: self.max_results,
            is_write: self.is_write,
            ..Self::new()
        }
    }

    fn parameter(&mut self, value: Scalar) -> String {
        let name = format!("p{}", self.allocation.params.len());
        self.allocation.params.push(value);
        format!("${name}")
    }

    fn value(&self) -> Result<&str, QueryError> {
        if self.terminal {
            return Err(QueryError(
                "Traversal step cannot follow a value projection".into(),
            ));
        }
        Ok(&self.current)
    }

    fn require_vertex(&self, step: &str) -> Result<&str, QueryError> {
        let value = self.value()?;
        if self.kind != Element::Vertex {
            return Err(QueryError(format!("{step} requires a vertex traverser")));
        }
        Ok(value)
    }

    fn require_element(&self, step: &str) -> Result<String, QueryError> {
        let value = self.value()?.to_owned();
        if self.kind == Element::Value {
            return Err(QueryError(format!("{step} requires an element traverser")));
        }
        Ok(value)
    }

    fn fresh(&mut self, prefix: char) -> String {
        let name = format!("{prefix}{}", self.allocation.variable_index);
        self.allocation.variable_index += 1;
        name
    }

    fn fresh_vertex(&mut self) -> String {
        self.fresh('v')
    }

    /// Adds a MATCH. `variables` are the ones it introduces, which can still get a label.
    fn push_match(&mut self, pattern: &str, variables: &[&str]) {
        self.clauses.push_str("MATCH ");
        let start = self.clauses.len();
        self.clauses.push_str(pattern);
        self.clauses.push(' ');
        self.match_end = self.clauses.len();
        self.slots = variables
            .iter()
            .filter_map(|variable| {
                let end = [')', ']']
                    .iter()
                    .find_map(|close| pattern.find(&format!("{variable}{close}")))?;
                Some(((*variable).to_owned(), start + end + variable.len()))
            })
            .collect();
    }

    /// Starts the query text again. Label positions in the old text would be wrong in the new one.
    fn replace_clauses(&mut self, clauses: String) {
        self.clauses = clauses;
        self.slots.clear();
    }

    /// Requires one of these labels in the MATCH that introduced the variable, where FalkorDB can
    /// use its label matrices and indexes. Returns false if they need a test in WHERE instead.
    fn match_labels(&mut self, variable: &str, labels: &[&str]) -> bool {
        if self.clauses.len() != self.match_end {
            return false;
        }
        let Some(slot) = self.slots.iter().position(|(name, _)| name == variable) else {
            return false;
        };
        let mut names = Vec::with_capacity(labels.len());
        for label in labels {
            let Some(name) = quoted_label(label) else {
                return false;
            };
            if !names.contains(&name) {
                names.push(name);
            }
        }
        let text = format!(":{}", names.join("|"));
        let (_, offset) = self.slots.swap_remove(slot);
        self.clauses.insert_str(offset, &text);
        self.match_end += text.len();
        for (_, other) in &mut self.slots {
            if *other > offset {
                *other += text.len();
            }
        }
        true
    }

    /// Attaches pending predicates to the preceding MATCH clauses.
    fn flush_predicates(&mut self) {
        if !self.predicates.is_empty() {
            self.clauses.push_str("WHERE ");
            self.clauses.push_str(&self.predicates.join(" AND "));
            self.clauses.push(' ');
            self.predicates.clear();
        }
    }

    /// Binds an expression to a fresh variable while keeping every bound variable in scope.
    fn bind(&mut self, expression: &str) -> String {
        self.flush_predicates();
        self.project_edges = false;
        let variable = self.fresh_vertex();
        self.clauses.push_str(&format!(
            "WITH {}, {expression} AS {variable} ",
            self.bound.join(", ")
        ));
        self.bound.push(variable.clone());
        variable
    }

    fn start(&mut self, first: &Instruction) -> Result<String, QueryError> {
        let edges = match first.operator.as_str() {
            "V" => false,
            "E" => true,
            _ => {
                return Err(QueryError(
                    "Only V() and E() traversals are supported".into(),
                ))
            }
        };
        if first.args.len() > MAX_ARGUMENTS {
            return Err(QueryError(format!(
                "{}() accepts at most {MAX_ARGUMENTS} ids",
                first.operator
            )));
        }
        self.allocation.variable_index = 1;
        if edges {
            let out_vertex = "v0".to_owned();
            let edge = self.fresh('e');
            let in_vertex = self.fresh_vertex();
            self.push_match(
                &format!("({out_vertex})-[{edge}]->({in_vertex})"),
                &[&out_vertex, &edge, &in_vertex],
            );
            self.project_edges = true;
            self.bound = vec![out_vertex.clone(), edge.clone(), in_vertex.clone()];
            self.current = edge;
            self.kind = Element::Edge;
            self.result_kind = ResultKind::Edge;
            self.edge = Some(EdgeContext {
                out_vertex,
                in_vertex,
                other: None,
            });
        } else {
            self.current = "v0".into();
            self.push_match("(v0)", &["v0"]);
            self.bound = vec!["v0".into()];
        }
        if first.args.is_empty() {
            return Ok(String::new());
        }
        let mut ids = Vec::with_capacity(first.args.len());
        for id in &first.args {
            let id = integer_id(id).ok_or_else(|| {
                QueryError(format!(
                    "{}() ids must be integer graph ids",
                    first.operator
                ))
            })?;
            ids.push(self.parameter(id));
        }
        self.predicates
            .push(format!("id({}) = requested_id", self.current));
        self.replace_clauses(format!(
            "UNWIND [{}] AS requested_id {}",
            ids.join(", "),
            self.clauses
        ));
        // FalkorDB drops the UNWIND input when a later MATCH follows the anchored one, so close
        // the ID lookup with WITH before any traversal.
        self.flush_predicates();
        self.clauses
            .push_str(&format!("WITH {} ", self.bound.join(", ")));
        self.project_edges = false;
        Ok(String::new())
    }

    fn compile(mut self, instructions: &[Instruction]) -> Result<CompiledQuery, QueryError> {
        let Some(first) = instructions.first() else {
            return Err(QueryError("Traversal bytecode must contain V()".into()));
        };
        let prefix = self.start(first)?;
        self.visit();

        let mut remaining = instructions[1..].iter().peekable();
        while let Some(instruction) = remaining.next() {
            let operator = instruction.operator.as_str();
            self.finish_match(instruction)?;
            // Steps on the one list or map from fold() or group().
            let collected = self.terminal
                && self.output != Output::Rows
                && matches!(
                    operator,
                    "unfold" | "select" | "count" | "order" | "limit" | "range" | "skip" | "tail"
                );
            if self.terminal && !collected {
                return Err(QueryError(format!(
                    "Traversal step '{}' cannot follow count(), fold(), group(), groupCount(), sum(), min(), max(), mean(), or drop()",
                    instruction.operator
                )));
            }
            if !self.updates.is_empty() && operator != "property" {
                return Err(QueryError(
                    "Only property() steps may follow a mutation".into(),
                ));
            }
            let window_step = matches!(operator, "limit" | "range" | "skip");
            let property_step = matches!(self.result_kind, ResultKind::Properties { .. })
                && matches!(operator, "hasKey" | "hasValue" | "key" | "value");
            if self.dedup
                && !collected
                && !window_step
                && !property_step
                && !matches!(
                    operator,
                    "order"
                        | "tail"
                        | "count"
                        | "fold"
                        | "sum"
                        | "min"
                        | "max"
                        | "mean"
                        | "drop"
                        | "property"
                )
            {
                return Err(QueryError(
                    "dedup() must follow traversal steps and precede only order(), range(), skip(), limit(), tail(), count(), fold(), sum(), min(), max(), mean(), drop(), or property()"
                        .into(),
                ));
            }
            if !window_step && !matches!(operator, "count" | "tail") {
                self.flush_window();
            }

            if LOOP_STEPS.contains(&operator) {
                self.repeat(instruction, &mut remaining)?;
                continue;
            }
            let modulators = if matches!(
                operator,
                "order" | "select" | "path" | "project" | "group" | "groupCount" | "where"
            ) {
                by_modulators(&mut remaining)
            } else {
                Vec::new()
            };
            if collected {
                self.collected_step(instruction, &modulators)?;
            } else {
                self.apply(instruction, &modulators)?;
            }
        }
        self.materialize_match()?;

        if self.sort.is_some() {
            if self.count {
                // The order does not change the count.
                self.sort = None;
            } else {
                self.flush_window();
            }
        }
        self.flush_predicates();
        if self.project_edges {
            self.clauses
                .push_str(&format!("WITH {} ", self.bound.join(", ")));
        }
        let mut query = format!("{prefix}{}", self.clauses);
        if self.drop && matches!(self.result_kind, ResultKind::Properties { .. }) {
            let variable = &self.current;
            let removals = if self.property_keys.is_empty() {
                format!("{variable} = {{}}")
            } else {
                self.property_keys
                    .iter()
                    .map(|key| format!("{variable}.{key} = NULL"))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            query.push_str(&format!(" SET {removals}"));
            return Ok(self.finish(query, ResultKind::Empty, true));
        }
        match (self.result_kind, &self.projection) {
            (ResultKind::Edge, _) => {
                let edge = self.edge.clone().expect("edge endpoints exist");
                query.push_str(&format!(
                    "WITH {} AS result, {} AS in_vertex, {} AS out_vertex",
                    self.current, edge.in_vertex, edge.out_vertex
                ));
            }
            (_, Some(Projection::Expression(expression))) => {
                query.push_str(&format!("WITH {expression} AS result"));
            }
            (_, Some(Projection::Unwind(expression))) => {
                query.push_str(&format!("UNWIND {expression} AS result WITH result"));
            }
            (_, None) => query.push_str(&format!("WITH {} AS result", self.current)),
        }

        if self.drop_null {
            query.push_str(" WHERE result IS NOT NULL");
        }
        query.push_str(&self.tail);
        if self.drop {
            query.push_str(" DELETE result");
            return Ok(self.finish(query, ResultKind::Empty, true));
        }
        if !self.updates.is_empty() {
            query.push_str(&self.set_clause());
            if !self.count {
                let columns = if self.result_kind == ResultKind::Edge {
                    EDGE_COLUMNS
                } else {
                    VERTEX_COLUMNS
                };
                query.push_str(&format!(" RETURN {columns}"));
            }
            return Ok(self.finish(query, self.result_kind, true));
        }
        if self.count {
            if let Some(window) = self.window {
                let window = self.window_clause(window);
                query = format!(
                    "CALL {{ {query} {WINDOW_BARRIER} WITH result{window} RETURN result }} RETURN count(result)"
                );
            } else {
                query.push_str(" RETURN count(result)");
            }
        } else if let ResultKind::Reduce(reduce) = self.result_kind {
            query.push_str(&reduce_clause(reduce));
        } else {
            let clause = self.cap_lists();
            query.push_str(&clause);
            let cap = self.max_results as i64 + 1;
            let window = self.window.unwrap_or(Window {
                skip: 0,
                limit: None,
            });
            let window = self.window_clause(Window {
                limit: Some(window.limit.map_or(cap, |limit| limit.min(cap))),
                ..window
            });
            let columns: &[&str] = match self.result_kind {
                ResultKind::Edge => &[
                    "id(result)",
                    "type(result)",
                    "id(in_vertex)",
                    "coalesce(head(labels(in_vertex)), '')",
                    "id(out_vertex)",
                    "coalesce(head(labels(out_vertex)), '')",
                ],
                ResultKind::Vertex => &["id(result)", "coalesce(head(labels(result)), '')"],
                ResultKind::Property
                | ResultKind::ValueMap { .. }
                | ResultKind::ElementMap { .. }
                | ResultKind::Properties { .. }
                | ResultKind::Select
                | ResultKind::Entry
                | ResultKind::Object
                | ResultKind::Path => &["result", "toJSON(result)"],
                ResultKind::Scalar | ResultKind::Empty | ResultKind::Reduce(_) => &["result"],
            };
            let aliased = |values: &[&str]| {
                values
                    .iter()
                    .enumerate()
                    .map(|(index, value)| format!("{value} AS c{index}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            // FalkorDB cuts results at RESULTSET_SIZE without an error, which removes this last row.
            query.push_str(&format!(
                " {WINDOW_BARRIER} WITH {}{window} RETURN {} UNION ALL RETURN {}",
                self.result_columns(),
                aliased(columns),
                aliased(&vec!["null"; columns.len()])
            ));
        }

        let kind = if self.count {
            ResultKind::Scalar
        } else {
            self.result_kind
        };
        let mut compiled = self.finish(query, kind, false);
        compiled.has_end_marker = !self.count && !matches!(kind, ResultKind::Reduce(_));
        Ok(compiled)
    }

    fn apply(
        &mut self,
        instruction: &Instruction,
        modulators: &[&Instruction],
    ) -> Result<(), QueryError> {
        if let (
            "count" | "order" | "limit" | "range" | "skip" | "tail",
            [Value::Scope(scope), args @ ..],
        ) = (instruction.operator.as_str(), instruction.args.as_slice())
        {
            collections::one_scope(&instruction.operator, args)?;
            let instruction = Instruction {
                operator: instruction.operator.clone(),
                args: args.to_vec(),
            };
            return match scope {
                Scope::Global => self.apply(&instruction, modulators),
                Scope::Local => self.local_step(&instruction),
            };
        }
        match instruction.operator.as_str() {
            "hasLabel" => self.has_label(instruction)?,
            "has" => self.has(instruction)?,
            "hasId" => self.has_id(instruction)?,
            "hasNot" => self.has_not(instruction)?,
            "is" => self.is(instruction)?,
            "out" | "in" | "both" => self.traverse(instruction, false)?,
            "outE" | "inE" | "bothE" => self.traverse(instruction, true)?,
            "inV" => self.edge_endpoint(instruction, false)?,
            "outV" => self.edge_endpoint(instruction, true)?,
            "bothV" => self.both_vertices(instruction)?,
            "otherV" => self.other_vertex(instruction)?,
            "id" => self.project(instruction, "id", ResultKind::Scalar)?,
            "label" => self.project(instruction, "label", ResultKind::Scalar)?,
            "values" => self.values(instruction)?,
            "properties" => self.properties(instruction)?,
            "hasKey" | "hasValue" => self.filter_property(instruction)?,
            "key" => self.property_part(instruction, 1)?,
            "value" => self.property_part(instruction, 2)?,
            "valueMap" => self.property_map(instruction, false)?,
            "elementMap" => self.property_map(instruction, true)?,
            "dedup" => self.dedup(instruction)?,
            "order" => self.order(instruction, modulators)?,
            "identity" => {
                if !instruction.args.is_empty() {
                    return Err(QueryError("identity() does not accept arguments".into()));
                }
            }
            "as" => self.label_step(instruction)?,
            "select" => match instruction.args.as_slice() {
                [Value::Column(column)] => self.select_column(*column, modulators)?,
                _ => self.select(instruction, modulators)?,
            },
            "unfold" => self.unfold(instruction)?,
            "path" => self.path(instruction, modulators)?,
            "simplePath" => self.simple_path(instruction)?,
            "match" => self.match_step(instruction)?,
            "local" => self.local(instruction)?,
            "cyclicPath" => self.cyclic_path(instruction)?,
            "project" => self.project_step(instruction, modulators)?,
            "where" => self.where_step(instruction, modulators)?,
            "not" => self.not(instruction)?,
            "filter" => self.filter(instruction)?,
            "and" => self.and(instruction)?,
            "or" => self.or(instruction)?,
            "union" => self.union(instruction)?,
            "choose" => self.choose(instruction)?,
            "coalesce" => self.coalesce(&instruction.args, "coalesce()")?,
            "optional" => match instruction.args.as_slice() {
                [traversal] => self.coalesce(&[traversal.clone(), identity()], "optional()")?,
                _ => return Err(QueryError("optional() requires one traversal".into())),
            },
            "constant" => self.constant(instruction)?,
            "limit" | "range" | "skip" => {
                let (skip, limit) = self.window_bounds(instruction)?;
                self.window(skip, limit)?;
            }
            "tail" => {
                let limit = self.tail_limit(instruction)?;
                self.require_order()?;
                self.keep_last(limit)?;
            }
            "count" => self.count(instruction)?,
            "fold" => self.fold(instruction)?,
            "group" | "groupCount" => self.group(instruction, modulators)?,
            "sum" => self.reduce(instruction, Reduce::Sum)?,
            "min" => self.reduce(instruction, Reduce::Min)?,
            "max" => self.reduce(instruction, Reduce::Max)?,
            "mean" => self.reduce(instruction, Reduce::Mean)?,
            "drop" => self.drop(instruction)?,
            "property" => {
                self.require_element("property()")?;
                if self.kind == Element::Edge {
                    reject_edge_cardinality(instruction)?;
                }
                self.property(instruction)?;
            }
            unsupported => {
                return Err(QueryError(format!(
                    "Unsupported traversal step '{unsupported}'"
                )));
            }
        }
        Ok(())
    }

    /// Records the current element as the next object in the path.
    fn visit(&mut self) {
        self.history.push((
            Binding {
                variable: self.current.clone(),
                kind: self.kind,
                edge: self.edge.clone(),
                present: None,
            },
            Vec::new(),
        ));
        self.ended_early = false;
    }

    /// Closes the current clause so that a subquery can import every bound variable.
    fn close_clause(&mut self) {
        self.flush_predicates();
        self.project_edges = false;
        self.clauses
            .push_str(&format!("WITH {} ", self.bound.join(", ")));
    }

    fn finish(&self, query: String, kind: ResultKind, is_write: bool) -> CompiledQuery {
        let mut params = String::new();
        for (index, value) in self.allocation.params.iter().enumerate() {
            params.push_str(&format!("p{index}={} ", cypher_literal(value)));
        }
        CompiledQuery {
            text: format!("CYPHER {params}{query}"),
            kind,
            max_results: self.max_results,
            is_write,
            drops_all: false,
            has_end_marker: false,
            output: self.output,
        }
    }
}

pub fn compile(request: &Request) -> Result<CompiledQuery, QueryError> {
    compile_with_result_limit(request, 10_000)
}

pub fn compile_with_result_limit(
    request: &Request,
    max_results: usize,
) -> Result<CompiledQuery, QueryError> {
    compile_request(request, max_results).map(|compiled| compiled.query)
}

/// Compiles with the given result limit and returns the validated graph and request options.
pub fn compile_request(
    request: &Request,
    max_results: usize,
) -> Result<CompiledRequest<'_>, QueryError> {
    if max_results == 0 || max_results > 100_000 {
        return Err(QueryError(
            "Maximum results must be between 1 and 100000".into(),
        ));
    }
    if request.op != "bytecode" {
        return Err(QueryError(format!(
            "Unsupported operation '{}'",
            request.op
        )));
    }
    if request.processor != "traversal" {
        return Err(QueryError(
            "Only the sessionless traversal processor is supported".into(),
        ));
    }
    let Some(Value::Bytecode { steps, .. }) = request.args.get("gremlin") else {
        return Err(QueryError(
            "Request must contain Gremlin bytecode in 'gremlin'".into(),
        ));
    };
    let options = request_options(request)?;
    let graph = graph_name(request)?;
    if steps.len() > 32 {
        return Err(QueryError("Traversals are limited to 32 steps".into()));
    }
    // Drivers end iterate() with discard(), which runs the traversal and returns nothing.
    let (steps, discard) = match steps.split_last() {
        Some((last, rest)) if last.operator == "discard" && !rest.is_empty() => {
            if !last.args.is_empty() {
                return Err(QueryError("discard() does not accept arguments".into()));
            }
            (rest, true)
        }
        _ => (steps.as_slice(), false),
    };
    let mut compiler = Compiler::new();
    compiler.max_results = max_results;
    compiler.is_write = steps
        .iter()
        .any(|step| matches!(step.operator.as_str(), "drop" | "property"));
    // Evaluate without transferring discarded rows: reads return a count, writes nothing.
    // Reductions still run, because they fail for some values.
    let reduces = steps
        .last()
        .is_some_and(|step| matches!(step.operator.as_str(), "sum" | "min" | "max" | "mean"));
    compiler.count = discard && !reduces;
    let mut compiled = if let Some(query) = compiler.count_walks(steps) {
        query
    } else if let Some(query) = compiler.count_elements(steps) {
        query
    } else if steps
        .iter()
        .any(|step| matches!(step.operator.as_str(), "mergeV" | "mergeE"))
    {
        compiler.compile_merge(steps)?
    } else if steps
        .iter()
        .any(|step| matches!(step.operator.as_str(), "addV" | "addE"))
        || single_element_update(steps)
    {
        compiler.compile_write(steps)?
    } else {
        compiler.compile(steps)?
    };
    if discard {
        if !reduces {
            compiled.kind = ResultKind::Empty;
        }
        compiled.output = Output::Nothing;
    }
    compiled.drops_all = drops_all(steps);
    Ok(CompiledRequest {
        query: compiled,
        options,
        graph,
    })
}

fn window_bound(value: &Value) -> Option<i64> {
    match value {
        Value::Int(value) => Some(i64::from(*value)),
        Value::Long(value) => Some(*value),
        _ => None,
    }
    .filter(|value| *value >= 0)
}

fn integer_id(value: &Value) -> Option<Scalar> {
    match value {
        Value::Int(id) => Some(Scalar::Int(*id)),
        Value::Long(id) => Some(Scalar::Long(*id)),
        _ => None,
    }
}

fn scalar(value: &Value) -> Option<Scalar> {
    match value {
        Value::Boolean(value) => Some(Scalar::Boolean(*value)),
        Value::Int(value) => Some(Scalar::Int(*value)),
        Value::Long(value) => Some(Scalar::Long(*value)),
        Value::Float(value) if value.is_finite() => Some(Scalar::Float(*value)),
        Value::Double(value) if value.is_finite() => Some(Scalar::Double(*value)),
        Value::String(value) => Some(Scalar::String(value.clone())),
        _ => None,
    }
}

fn label_name(value: &Value) -> Option<Scalar> {
    match value {
        Value::String(label) => Some(Scalar::String(label.clone())),
        _ => None,
    }
}

fn cypher_literal(value: &Scalar) -> String {
    match value {
        Scalar::Boolean(value) => value.to_string(),
        Scalar::Int(value) => value.to_string(),
        Scalar::Long(value) => value.to_string(),
        Scalar::Float(value) if value.is_finite() => format!("{:e}", f64::from(*value)),
        Scalar::Double(value) if value.is_finite() => format!("{value:e}"),
        Scalar::Float(_) | Scalar::Double(_) => "null".into(),
        Scalar::String(value) => {
            let mut encoded = String::with_capacity(value.len() + 2);
            encoded.push('"');
            for character in value.chars() {
                match character {
                    '\\' => encoded.push_str("\\\\"),
                    '"' => encoded.push_str("\\\""),
                    '\n' => encoded.push_str("\\n"),
                    '\r' => encoded.push_str("\\r"),
                    '\t' => encoded.push_str("\\t"),
                    '\u{08}' => encoded.push_str("\\b"),
                    '\u{0c}' => encoded.push_str("\\f"),
                    ch if ch.is_control() => {
                        encoded.push_str(&format!("\\u{:04x}", ch as u32));
                    }
                    ch => encoded.push(ch),
                }
            }
            encoded.push('"');
            encoded
        }
    }
}

/// A label or relationship type for a pattern, unless FalkorDB cannot express it as an identifier.
fn quoted_label(label: &str) -> Option<String> {
    // FalkorDB rejects longer identifiers, and has no way to escape a backtick inside one.
    const MAX_IDENTIFIER: usize = 512;
    let plain = !label.is_empty()
        && label.len() <= MAX_IDENTIFIER
        && !label.chars().any(|ch| ch == '`' || ch.is_control());
    plain.then(|| format!("`{label}`"))
}

fn cypher_identifier(value: &str) -> Result<String, QueryError> {
    property_key(value)?;
    // FalkorDB has no way to escape a backtick inside a quoted identifier.
    if value.contains('`') {
        return Err(QueryError(
            "Property keys with a backtick are supported only by valueMap(), elementMap(), and values() with several keys".into(),
        ));
    }
    Ok(format!("`{value}`"))
}

fn property_key(value: &str) -> Result<(), QueryError> {
    if value.is_empty() || value.chars().any(char::is_control) {
        return Err(QueryError(
            "Property keys must be non-empty and contain no control characters".into(),
        ));
    }
    Ok(())
}
