use crate::protocol::{Instruction, Merge, Order, Request, Value};
use crate::{Direction, Token};
use std::fmt;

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
    /// `elementMap()` rows as `[id, label, pairs]`, plus in/out vertex id and label for edges.
    ElementMap {
        edge: bool,
    },
    /// `select()` with several labels, as `[[label, object], ...]` with tagged objects.
    Select,
    /// `path()` as `[[labels, object], ...]` with tagged objects.
    Path,
    /// The traversal yields no results, whatever rows the query returns.
    Empty,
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
/// Total steps in all nested traversals of a request, which bounds the generated query.
const MAX_NESTED_STEPS: usize = 64;
/// Steps that keep their meaning when compiled into a per-traverser subquery.
const NESTED_STEPS: [&str; 20] = [
    "identity", "hasLabel", "has", "hasId", "out", "in", "both", "outE", "inE", "bothE", "inV",
    "outV", "otherV", "id", "label", "values", "where", "not", "union", "choose",
];

struct Compiler {
    clauses: String,
    predicates: Vec<String>,
    params: Vec<Scalar>,
    bound: Vec<String>,
    current: String,
    kind: Element,
    edge: Option<EdgeContext>,
    projection: Option<Projection>,
    result_kind: ResultKind,
    dedup: bool,
    window: Option<Window>,
    /// Clauses applied to `result` after the projection, in traversal order.
    tail: String,
    /// Sort keys of earlier order() steps, which break ties in later ones.
    order_keys: Vec<String>,
    /// dedup() followed an order(), whose element keys are then out of scope.
    dedup_dropped_keys: bool,
    /// An order() or range step has fixed the traverser sequence.
    sequenced: bool,
    /// Visited elements in path order, each with its `as()` labels.
    history: Vec<(Binding, Vec<String>)>,
    labels: Vec<(String, Binding)>,
    /// Branches visit different elements, so the path after them is not known statically.
    path_lost: bool,
    nested_steps: usize,
    count: bool,
    drop: bool,
    /// Writes are exempt from the result limit, so their windows are too.
    is_write: bool,
    /// `property()` keys and values to set on every result.
    updates: Vec<(String, String)>,
    terminal: bool,
    drop_null: bool,
    max_results: usize,
    variable_index: usize,
    /// FalkorDB collapses parallel edges whose alias is never referenced, so traversed edges
    /// must be projected before the result to preserve Gremlin traverser multiplicity.
    project_edges: bool,
}

impl Compiler {
    fn new() -> Self {
        Self {
            clauses: String::new(),
            predicates: Vec::new(),
            params: Vec::new(),
            bound: Vec::new(),
            current: String::new(),
            kind: Element::Vertex,
            edge: None,
            projection: None,
            result_kind: ResultKind::Vertex,
            dedup: false,
            window: None,
            tail: String::new(),
            order_keys: Vec::new(),
            dedup_dropped_keys: false,
            sequenced: false,
            history: Vec::new(),
            labels: Vec::new(),
            path_lost: false,
            nested_steps: 0,
            count: false,
            drop: false,
            is_write: false,
            updates: Vec::new(),
            terminal: false,
            drop_null: false,
            max_results: 10_000,
            variable_index: 0,
            project_edges: false,
        }
    }

    fn parameter(&mut self, value: Scalar) -> String {
        let name = format!("p{}", self.params.len());
        self.params.push(value);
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
        let name = format!("{prefix}{}", self.variable_index);
        self.variable_index += 1;
        name
    }

    fn fresh_vertex(&mut self) -> String {
        self.fresh('v')
    }

    fn push_match(&mut self, pattern: &str) {
        self.clauses.push_str("MATCH ");
        self.clauses.push_str(pattern);
        self.clauses.push(' ');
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
        self.variable_index = 1;
        if edges {
            let out_vertex = "v0".to_owned();
            let edge = self.fresh('e');
            let in_vertex = self.fresh_vertex();
            self.push_match(&format!("({out_vertex})-[{edge}]->({in_vertex})"));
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
            self.push_match("(v0)");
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
        self.clauses = format!(
            "UNWIND [{}] AS requested_id {}",
            ids.join(", "),
            self.clauses
        );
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
            if self.terminal {
                return Err(QueryError(format!(
                    "Traversal step '{}' cannot follow count() or drop()",
                    instruction.operator
                )));
            }
            let operator = instruction.operator.as_str();
            if !self.updates.is_empty() && operator != "property" {
                return Err(QueryError(
                    "Only property() steps may follow a mutation".into(),
                ));
            }
            let window_step = matches!(operator, "limit" | "range" | "skip");
            if self.dedup
                && !window_step
                && !matches!(operator, "order" | "count" | "drop" | "property")
            {
                return Err(QueryError(
                    "dedup() must follow traversal steps and precede only order(), range(), skip(), limit(), count(), drop(), or property()"
                        .into(),
                ));
            }
            if !window_step && operator != "count" {
                self.flush_window();
            }

            let mut modulators = Vec::new();
            if matches!(operator, "order" | "select" | "path") {
                while let Some(modulator) = remaining.next_if(|next| next.operator == "by") {
                    modulators.push(modulator);
                }
            }
            self.apply(instruction, &modulators)?;
        }

        self.flush_predicates();
        if self.project_edges {
            self.clauses
                .push_str(&format!("WITH {} ", self.bound.join(", ")));
        }
        let mut query = format!("{prefix}{}", self.clauses);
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
        } else {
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
                | ResultKind::Select
                | ResultKind::Path => &["result", "toJSON(result)"],
                ResultKind::Scalar | ResultKind::Empty => &["result"],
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
        compiled.has_end_marker = !self.count;
        Ok(compiled)
    }

    fn apply(
        &mut self,
        instruction: &Instruction,
        modulators: &[&Instruction],
    ) -> Result<(), QueryError> {
        match instruction.operator.as_str() {
            "hasLabel" => self.has_label(instruction)?,
            "has" => self.has(instruction)?,
            "hasId" => self.has_id(instruction)?,
            "out" | "in" | "both" => self.traverse(instruction, false)?,
            "outE" | "inE" | "bothE" => self.traverse(instruction, true)?,
            "inV" => self.edge_endpoint(instruction, false)?,
            "outV" => self.edge_endpoint(instruction, true)?,
            "otherV" => self.other_vertex(instruction)?,
            "id" => self.project(instruction, "id", ResultKind::Scalar)?,
            "label" => self.project(instruction, "label", ResultKind::Scalar)?,
            "values" => self.values(instruction)?,
            "valueMap" => self.property_map(instruction, false)?,
            "elementMap" => self.property_map(instruction, true)?,
            "dedup" => self.dedup(instruction)?,
            "order" => self.order(instruction, modulators)?,
            "identity" => {}
            "as" => self.label_step(instruction)?,
            "select" => self.select(instruction, modulators)?,
            "path" => self.path(instruction, modulators)?,
            "where" => self.where_step(instruction)?,
            "not" => self.not(instruction)?,
            "union" => self.union(instruction)?,
            "choose" => self.choose(instruction)?,
            "limit" => self.limit(instruction)?,
            "range" => self.range(instruction)?,
            "skip" => self.skip(instruction)?,
            "count" => self.count(instruction)?,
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
            },
            Vec::new(),
        ));
    }

    /// Closes the current clause so that a subquery can import every bound variable.
    fn close_clause(&mut self) {
        self.flush_predicates();
        self.project_edges = false;
        self.clauses
            .push_str(&format!("WITH {} ", self.bound.join(", ")));
    }

    fn label_step(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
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

    fn labeled(&self, label: &str, step: &str) -> Result<Binding, QueryError> {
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
    fn modulated(&mut self, binding: &Binding, args: &[Value]) -> Result<String, QueryError> {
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

    fn select(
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

    fn path(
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

    fn composite(&mut self, pairs: Vec<String>, result_kind: ResultKind) {
        self.projection = Some(Projection::Expression(format!("[{}]", pairs.join(", "))));
        self.kind = Element::Value;
        self.edge = None;
        self.result_kind = result_kind;
    }

    fn where_step(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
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

    fn not(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        self.require_element("not()")?;
        let [traversal] = instruction.args.as_slice() else {
            return Err(QueryError("not() requires one traversal".into()));
        };
        let matches = self.condition(traversal, "not()")?;
        self.predicates.push(format!("{matches} = 0"));
        Ok(())
    }

    /// Binds 1 for each traverser with a nested result and 0 for the others, stopping at the first.
    fn condition(&mut self, traversal: &Value, step: &str) -> Result<String, QueryError> {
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

    fn require_unsequenced(&self, step: &str) -> Result<(), QueryError> {
        if self.sequenced {
            return Err(QueryError(format!(
                "{step} with a nested traversal cannot follow order(), range(), skip(), or limit()"
            )));
        }
        Ok(())
    }

    /// Compiles an anonymous traversal into the clauses of a subquery over the current traverser.
    fn branch(
        &mut self,
        traversal: &Value,
        step: &str,
        guard: Option<String>,
    ) -> Result<Compiler, QueryError> {
        let steps = match traversal {
            Value::Bytecode { steps, sources } if sources.is_empty() => steps,
            _ => return Err(QueryError(format!("{step} requires anonymous traversals"))),
        };
        // Each branch costs a step, so empty branches cannot multiply the query for free.
        self.nested_steps += steps.len() + 1;
        if self.nested_steps > MAX_NESTED_STEPS {
            return Err(QueryError(format!(
                "Nested traversals are limited to {MAX_NESTED_STEPS} steps in total"
            )));
        }
        let bound = self.bound.join(", ");
        let mut branch = Compiler {
            // An importing WITH cannot carry WHERE, so a second one accepts the first filter.
            clauses: format!("WITH {bound} WITH {bound} "),
            predicates: guard.into_iter().collect(),
            params: std::mem::take(&mut self.params),
            bound: self.bound.clone(),
            current: self.current.clone(),
            kind: self.kind,
            edge: self.edge.clone(),
            result_kind: self.result_kind,
            variable_index: self.variable_index,
            labels: self.labels.clone(),
            nested_steps: self.nested_steps,
            ..Compiler::new()
        };
        for instruction in steps {
            if !NESTED_STEPS.contains(&instruction.operator.as_str()) {
                return Err(QueryError(format!(
                    "Unsupported step '{}' inside {step}",
                    instruction.operator
                )));
            }
            branch.apply(instruction, &[])?;
        }
        branch.flush_predicates();
        if branch.project_edges {
            branch.close_clause();
        }
        Ok(branch)
    }

    /// Takes back the parameters and counters that a finished branch extended.
    fn join(&mut self, branch: Compiler) {
        self.params = branch.params;
        self.variable_index = branch.variable_index;
        self.nested_steps = branch.nested_steps;
    }

    /// The branch's clauses, with a projected value bound to `value`.
    fn branch_rows(&self, value: &str) -> String {
        match &self.projection {
            None => self.clauses.clone(),
            Some(Projection::Expression(expression)) => format!(
                "{}WITH {expression} AS {value} WHERE {value} IS NOT NULL ",
                self.clauses
            ),
            Some(Projection::Unwind(expression)) => format!(
                "{}UNWIND {expression} AS {value} WITH {value} WHERE {value} IS NOT NULL ",
                self.clauses
            ),
        }
    }

    fn union(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        self.require_element("union()")?;
        self.require_unsequenced("union()")?;
        if instruction.args.is_empty() {
            return Err(QueryError("union() requires at least one traversal".into()));
        }
        self.close_clause();
        let branches = instruction
            .args
            .iter()
            .map(|traversal| (traversal, None))
            .collect::<Vec<_>>();
        self.combine(&branches, "union()")
    }

    fn choose(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        self.require_element("choose()")?;
        let identity = Value::Bytecode {
            steps: Vec::new(),
            sources: Vec::new(),
        };
        let (condition, matched, otherwise) = match instruction.args.as_slice() {
            [condition @ Value::Bytecode { .. }, matched] => (condition, matched, &identity),
            [condition @ Value::Bytecode { .. }, matched, otherwise] => {
                (condition, matched, otherwise)
            }
            _ => {
                return Err(QueryError(
                    "choose() requires a condition traversal and one or two branch traversals"
                        .into(),
                ))
            }
        };
        let matches = self.condition(condition, "choose()")?;
        self.combine(
            &[
                (matched, Some(format!("{matches} > 0"))),
                (otherwise, Some(format!("{matches} = 0"))),
            ],
            "choose()",
        )
    }

    /// Replaces each traverser with the results of every branch.
    fn combine(
        &mut self,
        branches: &[(&Value, Option<String>)],
        step: &str,
    ) -> Result<(), QueryError> {
        let value = self.fresh('u');
        let (out_vertex, in_vertex) = (format!("{value}_out"), format!("{value}_in"));
        let other_vertex = format!("{value}_other");
        let mut kind = None;
        let mut bodies = Vec::with_capacity(branches.len());
        for (traversal, guard) in branches {
            let branch = self.branch(traversal, step, guard.clone())?;
            if *kind.get_or_insert(branch.kind) != branch.kind {
                return Err(QueryError(format!(
                    "{step} branches must all return vertices, all return edges, or all return values"
                )));
            }
            let rows = branch.branch_rows(&value);
            let columns = match (branch.kind, &branch.edge) {
                (Element::Value, _) => value.clone(),
                (Element::Edge, Some(edge)) => format!(
                    "{} AS {value}, {} AS {out_vertex}, {} AS {in_vertex}",
                    branch.current, edge.out_vertex, edge.in_vertex
                ),
                _ => format!("{} AS {value}", branch.current),
            };
            // A projected value keeps its edge context, but the edge's vertices are out of scope.
            let other = match (branch.kind, &branch.edge) {
                (Element::Edge, Some(edge)) => edge.other.clone(),
                _ => None,
            };
            bodies.push((format!("{rows}RETURN {columns}"), other));
            self.join(branch);
        }
        let kind = kind.expect("at least one branch");
        // otherV() stays available when every branch knows which vertex it came from.
        let has_other = bodies.iter().all(|(_, other)| other.is_some());
        let bodies = bodies
            .into_iter()
            .map(|(body, other)| match other {
                Some(other) if has_other => format!("{body}, {other} AS {other_vertex}"),
                _ => body,
            })
            .collect::<Vec<_>>();
        let mut columns = vec![value.clone()];
        self.edge = None;
        match kind {
            Element::Vertex => self.result_kind = ResultKind::Vertex,
            Element::Edge => {
                columns.extend([out_vertex.clone(), in_vertex.clone()]);
                if has_other {
                    columns.push(other_vertex.clone());
                }
                self.result_kind = ResultKind::Edge;
                self.edge = Some(EdgeContext {
                    out_vertex,
                    in_vertex,
                    other: has_other.then_some(other_vertex),
                });
            }
            Element::Value => {
                self.result_kind = ResultKind::Property;
                self.projection = Some(Projection::Expression(value.clone()));
            }
        }
        self.clauses.push_str(&format!(
            "CALL {{ {} }} WITH {}, {} ",
            bodies.join(" UNION ALL "),
            self.bound.join(", "),
            columns.join(", ")
        ));
        self.bound.append(&mut columns);
        self.current = value;
        self.kind = kind;
        self.path_lost = true;
        self.visit();
        Ok(())
    }

    fn compile_write(mut self, instructions: &[Instruction]) -> Result<CompiledQuery, QueryError> {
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
    fn property(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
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

    fn set_clause(&self) -> String {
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
    fn compile_merge(mut self, instructions: &[Instruction]) -> Result<CompiledQuery, QueryError> {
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

        let (kind, columns) = if edge {
            (ResultKind::Edge, EDGE_COLUMNS)
        } else {
            (ResultKind::Vertex, VERTEX_COLUMNS)
        };
        if !self.count {
            query.push_str(&format!(" RETURN {columns}"));
        }
        Ok(self.finish(query, kind, true))
    }

    fn finish(&self, query: String, kind: ResultKind, is_write: bool) -> CompiledQuery {
        let mut params = String::new();
        for (index, value) in self.params.iter().enumerate() {
            params.push_str(&format!("p{index}={} ", cypher_literal(value)));
        }
        CompiledQuery {
            text: format!("CYPHER {params}{query}"),
            kind,
            max_results: self.max_results,
            is_write,
            drops_all: false,
            has_end_marker: false,
        }
    }

    fn has_label(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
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

    fn has(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        let variable = self.require_element("has()")?;
        if instruction.args.len() != 2 {
            return Err(QueryError(
                "has() supports exactly a property key and a scalar value or predicate".into(),
            ));
        }
        let Value::String(key) = &instruction.args[0] else {
            return Err(QueryError("has() property keys must be strings".into()));
        };
        let key = cypher_identifier(key)?;
        let expression = format!("{variable}.{key}");
        let predicate = match &instruction.args[1] {
            Value::Predicate { text, name, args } => {
                self.predicate(&expression, *text, name, args, scalar, "has()")?
            }
            value => {
                let value = scalar(value).ok_or_else(|| {
                    QueryError(
                        "has() supports scalar equality values or eq/neq/within/without/TextP predicates only".into(),
                    )
                })?;
                format!("{expression} = {}", self.parameter(value))
            }
        };
        self.predicates.push(predicate);
        Ok(())
    }

    fn has_id(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        let variable = self.require_element("hasId()")?;
        let expression = format!("id({variable})");
        let predicate = match instruction.args.as_slice() {
            [] => return Err(QueryError("hasId() requires at least one id".into())),
            [Value::Predicate { text, name, args }] => {
                if *text {
                    return Err(QueryError(
                        "hasId() supports only eq/neq/within/without predicates".into(),
                    ));
                }
                self.predicate(&expression, false, name, args, integer_id, "hasId()")?
            }
            args => self.membership(&expression, args, false, integer_id, "hasId()")?,
        };
        self.predicates.push(predicate);
        Ok(())
    }

    /// Compiles a supported `P`/`TextP` predicate over `expression` with parameterized values.
    fn predicate(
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
            (true, "startingWith" | "endingWith" | "containing") => {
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
                "Unsupported text predicate '{name}'; only startingWith, endingWith, and containing are supported"
            ))),
            (false, name) => Err(QueryError(format!(
                "Unsupported predicate '{name}'; only eq, neq, within, and without are supported"
            ))),
        }
    }

    fn membership(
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

    fn traverse(&mut self, instruction: &Instruction, edge_result: bool) -> Result<(), QueryError> {
        let from = self.require_vertex(&instruction.operator)?.to_owned();
        if self.sequenced {
            return Err(QueryError(format!(
                "{}() cannot follow order(), range(), skip(), or limit()",
                instruction.operator
            )));
        }
        if instruction.args.len() > MAX_ARGUMENTS {
            return Err(QueryError(format!(
                "{} accepts at most {MAX_ARGUMENTS} labels",
                instruction.operator
            )));
        }
        let next = self.fresh_vertex();
        let edge = self.fresh('e');
        let operator = instruction.operator.as_str();
        let pattern = if operator.starts_with("out") {
            format!("({from})-[{edge}]->({next})")
        } else if operator.starts_with("in") {
            format!("({next})-[{edge}]->({from})")
        } else {
            format!("({from})-[{edge}]-({next})")
        };
        self.push_match(&pattern);
        self.project_edges = true;
        self.bound.push(edge.clone());
        self.bound.push(next.clone());

        if !instruction.args.is_empty() {
            let mut labels = Vec::with_capacity(instruction.args.len());
            for label in &instruction.args {
                let Value::String(label) = label else {
                    return Err(QueryError(format!(
                        "{} labels must be strings",
                        instruction.operator
                    )));
                };
                labels.push(self.parameter(Scalar::String(label.clone())));
            }
            let predicate = if labels.len() == 1 {
                format!("type({edge}) = {}", labels[0])
            } else {
                format!("type({edge}) IN [{}]", labels.join(", "))
            };
            self.predicates.push(predicate);
        }

        let context = if operator.starts_with("out") {
            EdgeContext {
                out_vertex: from,
                in_vertex: next.clone(),
                other: Some(next.clone()),
            }
        } else if operator.starts_with("in") {
            EdgeContext {
                out_vertex: next.clone(),
                in_vertex: from,
                other: Some(next.clone()),
            }
        } else {
            // An undirected pattern yields a self-loop once, but Gremlin's both()/bothE()
            // traverse it once in each direction.
            self.flush_predicates();
            self.project_edges = false;
            let duplicate = self.fresh('d');
            self.clauses.push_str(&format!(
                "UNWIND CASE WHEN id(startNode({edge})) = id(endNode({edge})) THEN [0, 1] ELSE [0] END AS {duplicate} WITH {} ",
                self.bound.join(", ")
            ));
            EdgeContext {
                out_vertex: format!("startNode({edge})"),
                in_vertex: format!("endNode({edge})"),
                other: Some(next.clone()),
            }
        };

        if edge_result {
            self.current = edge;
            self.kind = Element::Edge;
            self.edge = Some(context);
            self.result_kind = ResultKind::Edge;
        } else {
            self.current = next;
            self.kind = Element::Vertex;
            self.edge = None;
            self.result_kind = ResultKind::Vertex;
        }
        self.visit();
        Ok(())
    }

    fn edge_endpoint(&mut self, instruction: &Instruction, out: bool) -> Result<(), QueryError> {
        self.value()?;
        if !instruction.args.is_empty() {
            return Err(QueryError(format!(
                "{} does not accept arguments",
                instruction.operator
            )));
        }
        if self.kind != Element::Edge {
            return Err(QueryError(format!(
                "{} requires an edge traverser",
                instruction.operator
            )));
        }
        let context = self.edge.take().expect("edge endpoints exist");
        let endpoint = if out {
            context.out_vertex
        } else {
            context.in_vertex
        };
        self.current = if self.bound.contains(&endpoint) {
            endpoint
        } else {
            self.bind(&endpoint)
        };
        self.kind = Element::Vertex;
        self.result_kind = ResultKind::Vertex;
        self.visit();
        Ok(())
    }

    fn other_vertex(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        self.value()?;
        if !instruction.args.is_empty() {
            return Err(QueryError("otherV does not accept arguments".into()));
        }
        if self.kind != Element::Edge {
            return Err(QueryError("otherV requires an edge traverser".into()));
        }
        let Some(other) = self.edge.as_ref().and_then(|edge| edge.other.clone()) else {
            return Err(QueryError(
                "otherV requires an edge reached from a vertex with outE(), inE(), or bothE()"
                    .into(),
            ));
        };
        self.edge = None;
        self.current = other;
        self.kind = Element::Vertex;
        self.result_kind = ResultKind::Vertex;
        self.visit();
        Ok(())
    }

    fn project(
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
    fn property_keys(&mut self, instruction: &Instruction) -> Result<Vec<String>, QueryError> {
        self.property_key_list(&instruction.operator, &instruction.args)
    }

    fn property_key_list(&mut self, step: &str, args: &[Value]) -> Result<Vec<String>, QueryError> {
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

    fn values(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        let variable = self.require_element("values()")?;
        if instruction.args.is_empty() {
            return Err(QueryError(
                "values() requires at least one property key".into(),
            ));
        }
        let projection = if let [Value::String(key)] = instruction.args.as_slice() {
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

    fn property_map(&mut self, instruction: &Instruction, element: bool) -> Result<(), QueryError> {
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

    fn dedup(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        self.value()?;
        if !instruction.args.is_empty() {
            return Err(QueryError("dedup() does not accept arguments".into()));
        }
        self.dedup = true;
        self.dedup_dropped_keys = !self.order_keys.is_empty();
        let columns = self.result_columns();
        if self.kind == Element::Value {
            // DISTINCT treats 1 and 1.0 as equal, but Gremlin does not.
            self.tail
                .push_str(" WITH DISTINCT result, typeOf(result) AS result_type WITH result");
        } else {
            self.tail.push_str(&format!(" WITH DISTINCT {columns}"));
        }
        Ok(())
    }

    fn result_columns(&self) -> &'static str {
        if self.result_kind == ResultKind::Edge {
            "result, in_vertex, out_vertex"
        } else {
            "result"
        }
    }

    /// Whether the next clause applies to the projected `result` instead of the bound variables.
    fn in_tail(&self) -> bool {
        self.projection.is_some() || self.dedup
    }

    /// Applies ordering or pagination to the current traversers.
    ///
    /// Later filters, projections, and DISTINCT rely on FalkorDB streaming rows in order. Cypher
    /// does not guarantee that, so the integration suite checks it against the pinned image.
    fn sequence(&mut self, suffix: &str) {
        self.sequenced = true;
        if self.in_tail() {
            let columns = self.result_columns();
            self.tail.push_str(&format!(" WITH {columns}{suffix}"));
        } else {
            self.flush_predicates();
            self.project_edges = false;
            let bound = self.bound.join(", ");
            // The second WITH keeps later filters from binding to this clause.
            self.clauses
                .push_str(&format!("WITH {bound}{suffix} WITH {bound} "));
        }
    }

    fn window_clause(&mut self, window: Window) -> String {
        let mut clause = String::new();
        if window.skip > 0 {
            clause.push_str(&format!(
                " SKIP {}",
                self.parameter(Scalar::Long(window.skip))
            ));
        }
        if let Some(limit) = window.limit {
            clause.push_str(&format!(" LIMIT {}", self.parameter(Scalar::Long(limit))));
        }
        clause
    }

    fn flush_window(&mut self) {
        if let Some(window) = self.window.take() {
            let clause = self.window_clause(window);
            if self.in_tail() {
                self.tail.push_str(&format!(" {WINDOW_BARRIER}"));
            } else {
                self.flush_predicates();
                let bound = self.bound.join(", ");
                self.clauses
                    .push_str(&format!("WITH {bound} {WINDOW_BARRIER} "));
            }
            self.sequence(&clause);
        }
    }

    fn order(
        &mut self,
        instruction: &Instruction,
        modulators: &[&Instruction],
    ) -> Result<(), QueryError> {
        self.value()?;
        if !instruction.args.is_empty() {
            return Err(QueryError("order() does not accept arguments".into()));
        }
        if matches!(
            self.result_kind,
            ResultKind::ValueMap { .. }
                | ResultKind::ElementMap { .. }
                | ResultKind::Select
                | ResultKind::Path
        ) {
            return Err(QueryError(
                "order() cannot follow valueMap(), elementMap(), path(), or select() with several labels".into(),
            ));
        }
        if self.dedup_dropped_keys && self.kind != Element::Value {
            return Err(QueryError(
                "order() cannot follow an earlier order() and dedup()".into(),
            ));
        }
        let variable = if self.in_tail() {
            "result".to_owned()
        } else {
            self.current.clone()
        };
        let mut keys = Vec::new();
        let mut required = Vec::new();
        if modulators.is_empty() {
            self.order_key(&variable, &[], &mut keys, &mut required)?;
        }
        for modulator in modulators {
            self.order_key(&variable, &modulator.args, &mut keys, &mut required)?;
        }
        if self.kind == Element::Value {
            // Element sort keys are out of scope after a projection, and equal values are ties.
            self.order_keys.clear();
        }
        // order() is stable, so earlier keys, including their id tie-breakers, break ties.
        keys.append(&mut self.order_keys);
        if self.kind != Element::Value {
            // FalkorDB's sort is not stable; the id makes pagination deterministic.
            let id = format!("id({variable})");
            if !keys.contains(&id) {
                keys.push(id);
            }
        }
        self.order_keys.clone_from(&keys);
        // Gremlin drops traversers for which a by() modulator produces nothing.
        if !required.is_empty() {
            if self.in_tail() {
                let columns = self.result_columns();
                self.tail
                    .push_str(&format!(" WITH {columns} WHERE {}", required.join(" AND ")));
            } else {
                self.predicates.append(&mut required);
            }
        }
        self.sequence(&format!(" ORDER BY {}", keys.join(", ")));
        Ok(())
    }

    /// Adds the sort keys for one `by()` modulator, or for the traverser itself without arguments.
    fn order_key(
        &self,
        variable: &str,
        args: &[Value],
        keys: &mut Vec<String>,
        required: &mut Vec<String>,
    ) -> Result<(), QueryError> {
        let (projection, direction) = match args {
            [Value::Order(order)] => (None, *order),
            [] => (None, Order::Asc),
            [projection] => (Some(projection), Order::Asc),
            [projection, Value::Order(order)] => (Some(projection), *order),
            _ => {
                return Err(QueryError(
                    "order().by() supports a property key, T.id, or T.label with Order.asc or Order.desc".into(),
                ))
            }
        };
        let direction = match direction {
            Order::Asc => "",
            Order::Desc => " DESC",
        };
        let is_value = self.kind == Element::Value;
        let expression = match projection {
            None if is_value => variable.to_owned(),
            Some(_) if is_value => {
                return Err(QueryError(
                    "order().by() projections require an element traverser".into(),
                ))
            }
            None | Some(Value::Token(Token::Id)) => {
                keys.push(format!("id({variable}){direction}"));
                return Ok(());
            }
            Some(Value::Token(Token::Label)) => {
                let label = if self.kind == Element::Edge {
                    format!("type({variable})")
                } else {
                    format!("coalesce(head(labels({variable})), '')")
                };
                keys.push(format!("{label}{direction}"));
                return Ok(());
            }
            Some(Value::String(key)) => {
                let expression = format!("{variable}.{}", cypher_identifier(key)?);
                required.push(format!("{expression} IS NOT NULL"));
                expression
            }
            Some(_) => {
                return Err(QueryError(
                    "order().by() supports a property key, T.id, or T.label with Order.asc or Order.desc".into(),
                ))
            }
        };
        // FalkorDB sorts strings before booleans before numbers; Gremlin sorts booleans, then
        // numbers, then strings, so mixed-type values need an explicit rank.
        keys.push(format!(
            "CASE typeOf({expression}) WHEN 'Boolean' THEN 0 WHEN 'Integer' THEN 1 WHEN 'Float' THEN 1 WHEN 'String' THEN 2 ELSE 3 END{direction}"
        ));
        keys.push(format!("{expression}{direction}"));
        Ok(())
    }

    fn limit(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        let [limit] = instruction.args.as_slice() else {
            return Err(QueryError(
                "limit() requires one non-negative integer".into(),
            ));
        };
        let limit = window_bound(limit)
            .ok_or_else(|| QueryError("limit() requires one non-negative integer".into()))?;
        if !self.is_write && limit > self.max_results as i64 {
            return Err(QueryError(format!(
                "limit({limit}) exceeds the configured maximum of {} results",
                self.max_results
            )));
        }
        self.window(0, Some(limit))
    }

    fn skip(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        let [skip] = instruction.args.as_slice() else {
            return Err(QueryError(
                "skip() requires one non-negative integer".into(),
            ));
        };
        let skip = window_bound(skip)
            .ok_or_else(|| QueryError("skip() requires one non-negative integer".into()))?;
        self.window(skip, None)
    }

    fn range(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        let invalid = || {
            QueryError(
                "range() requires integers low and high with 0 <= low <= high, or high -1 for no upper bound".into(),
            )
        };
        let [low, high] = instruction.args.as_slice() else {
            return Err(invalid());
        };
        let low = window_bound(low).ok_or_else(invalid)?;
        if matches!(high, Value::Int(-1) | Value::Long(-1)) {
            return self.window(low, None);
        }
        let high = window_bound(high).ok_or_else(invalid)?;
        let limit = high.checked_sub(low).filter(|limit| *limit >= 0);
        let limit = limit.ok_or_else(invalid)?;
        if !self.is_write && limit > self.max_results as i64 {
            return Err(QueryError(format!(
                "range({low}, {high}) exceeds the configured maximum of {} results",
                self.max_results
            )));
        }
        self.window(low, Some(limit))
    }

    /// Narrows the pending window; consecutive range steps apply to each other's output.
    fn window(&mut self, skip: i64, limit: Option<i64>) -> Result<(), QueryError> {
        self.value()?;
        let current = self.window.unwrap_or(Window {
            skip: 0,
            limit: None,
        });
        let available = current.limit.map(|limit| (limit - skip).max(0));
        self.window = Some(Window {
            skip: current.skip.saturating_add(skip),
            limit: match (available, limit) {
                (Some(available), Some(limit)) => Some(available.min(limit)),
                (available, limit) => available.or(limit),
            },
        });
        Ok(())
    }

    fn drop(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        self.require_element("drop()")?;
        if !instruction.args.is_empty() {
            return Err(QueryError("drop() does not accept arguments".into()));
        }
        self.drop = true;
        self.terminal = true;
        Ok(())
    }

    fn count(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        self.value()?;
        if !instruction.args.is_empty() {
            return Err(QueryError("count() does not accept arguments".into()));
        }
        self.count = true;
        self.terminal = true;
        Ok(())
    }
}

pub fn compile(request: &Request) -> Result<CompiledQuery, QueryError> {
    compile_with_result_limit(request, 10_000)
}

pub fn compile_with_result_limit(
    request: &Request,
    max_results: usize,
) -> Result<CompiledQuery, QueryError> {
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
    let Some(Value::Bytecode { steps, sources }) = request.args.get("gremlin") else {
        return Err(QueryError(
            "Request must contain Gremlin bytecode in 'gremlin'".into(),
        ));
    };
    if !sources.is_empty() {
        return Err(QueryError(
            "Traversal source instructions and strategies are unsupported".into(),
        ));
    }
    if request
        .args
        .keys()
        .any(|key| !matches!(key.as_str(), "gremlin" | "aliases"))
    {
        return Err(QueryError("Unsupported request arguments".into()));
    }
    if let Some(aliases) = request.args.get("aliases") {
        let Value::Map(aliases) = aliases else {
            return Err(QueryError("Traversal aliases must be a map".into()));
        };
        if aliases.len() != 1 || aliases.get("g") != Some(&Value::String("g".into())) {
            return Err(QueryError(
                "Only the configured traversal source alias 'g' is supported".into(),
            ));
        }
    }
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
    compiler.count = discard;
    let mut compiled = if steps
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
        compiled.kind = ResultKind::Empty;
    }
    compiled.drops_all = drops_all(steps);
    Ok(compiled)
}

/// The entries of a merge map; null means an empty map, as in Gremlin's option().
fn merge_entries<'a>(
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

fn merge_scalar(value: &Value, step: &str) -> Result<Scalar, QueryError> {
    scalar(value)
        .ok_or_else(|| QueryError(format!("{step}() property values must be non-null scalars")))
}

/// `V()` or `E()` without IDs that reaches `drop()` through steps that keep every element.
fn drops_all(steps: &[Instruction]) -> bool {
    let [source, middle @ .., last] = steps else {
        return false;
    };
    last.operator == "drop"
        && matches!(source.operator.as_str(), "V" | "E")
        && source.args.is_empty()
        && middle.iter().all(
            |step| match (step.operator.as_str(), step.args.as_slice()) {
                ("identity" | "as" | "dedup" | "order", _) => true,
                // Ordering by a property key drops the elements that lack it.
                ("by", args) => !matches!(args.first(), Some(Value::String(_))),
                ("skip", [low]) => window_bound(low) == Some(0),
                ("range", [low, Value::Int(-1) | Value::Long(-1)]) => window_bound(low) == Some(0),
                _ => false,
            },
        )
}

/// `V(id)` or `E(id)` followed directly by `property()`. Bare `V()` and `E()` also take this path,
/// which rejects them for lack of an id, so that an update cannot cover the whole graph by accident.
fn single_element_update(steps: &[Instruction]) -> bool {
    matches!(steps, [element, update, ..]
        if matches!(element.operator.as_str(), "V" | "E")
            && element.args.len() <= 1
            && update.operator == "property")
}

/// Gremlin allows a cardinality on a new edge, but not when updating an existing one.
fn reject_edge_cardinality(property: &Instruction) -> Result<(), QueryError> {
    if matches!(property.args.first(), Some(Value::SingleCardinality)) {
        return Err(QueryError(
            "property() on an existing edge does not accept a cardinality".into(),
        ));
    }
    Ok(())
}

fn non_negative_id(value: &Value) -> Option<Scalar> {
    window_bound(value).and_then(|_| integer_id(value))
}

fn write_id(instruction: &Instruction) -> Result<Scalar, QueryError> {
    match instruction.args.as_slice() {
        [Value::Int(id)] if *id >= 0 => Ok(Scalar::Int(*id)),
        [Value::Long(id)] if *id >= 0 => Ok(Scalar::Long(*id)),
        _ => Err(QueryError(format!(
            "{}() in a write traversal requires exactly one non-negative integer graph ID",
            instruction.operator
        ))),
    }
}

fn write_name(args: &[Value], error: &str) -> Result<String, QueryError> {
    match args {
        [Value::String(name)] => write_identifier(name),
        _ => Err(QueryError(error.into())),
    }
}

fn write_identifier(name: &str) -> Result<String, QueryError> {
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

fn window_bound(value: &Value) -> Option<i64> {
    match value {
        Value::Int(value) => Some(i64::from(*value)),
        Value::Long(value) => Some(*value),
        _ => None,
    }
    .filter(|value| *value >= 0)
}

fn label_expression(binding: &Binding) -> String {
    let variable = &binding.variable;
    match binding.kind {
        Element::Edge => format!("type({variable})"),
        _ => format!("coalesce(head(labels({variable})), '')"),
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{Instruction, Request, Value};
    use std::collections::BTreeMap;

    fn request(steps: Vec<Instruction>) -> Request {
        Request {
            id: [0; 16],
            op: "bytecode".into(),
            processor: "traversal".into(),
            args: BTreeMap::from([
                (
                    "aliases".into(),
                    Value::Map(BTreeMap::from([("g".into(), Value::String("g".into()))])),
                ),
                (
                    "gremlin".into(),
                    Value::Bytecode {
                        steps,
                        sources: vec![],
                    },
                ),
            ]),
        }
    }

    fn step(operator: &str, args: Vec<Value>) -> Instruction {
        Instruction {
            operator: operator.into(),
            args,
        }
    }

    #[test]
    fn compiles_count_with_parameterized_label() {
        let request = request(vec![
            step("V", vec![]),
            step("hasLabel", vec![Value::String("Person' MATCH (x)".into())]),
            step("count", vec![]),
        ]);
        let query = compile(&request).unwrap();
        assert_eq!(
            query.text,
            "CYPHER p0=\"Person' MATCH (x)\" MATCH (v0) WHERE ($p0 IN labels(v0)) WITH v0 AS result RETURN count(result)"
        );
        assert_eq!(query.kind, ResultKind::Scalar);
    }

    #[test]
    fn compiles_has_out_values_without_interpolating_identifiers() {
        let request = request(vec![
            step("V", vec![]),
            step(
                "has",
                vec![
                    Value::String("name'{};".into()),
                    Value::String("Ada".into()),
                ],
            ),
            step("out", vec![Value::String("KNOWS".into())]),
            step("values", vec![Value::String("name".into())]),
        ]);
        let query = compile(&request).unwrap();
        assert!(query.text.contains("v0.`name'{};` = $p0"));
        assert!(query.text.contains("type(e2) = $p1"));
        assert!(query.text.contains("v1.`name` AS result"));
        assert!(query
            .text
            .starts_with("CYPHER p0=\"Ada\" p1=\"KNOWS\" p2=10001 "));
    }

    #[test]
    fn compiles_edge_direction_and_endpoint_steps() {
        let query = compile(&request(vec![
            step("V", vec![]),
            step("outE", vec![Value::String("LIKES".into())]),
            step("inV", vec![]),
            step("id", vec![]),
        ]))
        .unwrap();
        assert!(query.text.contains("MATCH (v0)-[e2]->(v1)"));
        assert!(query.text.contains("type(e2) = $p0"));
        assert!(query.text.contains("WITH id(v1) AS result"));

        let revisit = compile(&request(vec![
            step("V", vec![]),
            step("out", vec![Value::String("KNOWS".into())]),
            step("in", vec![Value::String("KNOWS".into())]),
        ]))
        .unwrap();
        assert!(revisit
            .text
            .contains("MATCH (v0)-[e2]->(v1) MATCH (v3)-[e4]->(v1)"));
    }

    #[test]
    fn rejects_backticks_where_falkordb_cannot_quote_them() {
        let key = || string("a` = 1 OR `b");
        for steps in [
            vec![step("has", vec![key(), Value::Int(1)])],
            vec![step("values", vec![key()])],
            vec![step("order", vec![]), step("by", vec![key()])],
            vec![
                step("as", vec![string("x"), string("y")]),
                step("select", vec![string("x"), string("y")]),
                step("by", vec![key()]),
            ],
        ] {
            let mut traversal = vec![step("V", vec![])];
            traversal.extend(steps);
            let error = compile(&request(traversal)).unwrap_err();
            assert!(error.0.contains("backtick"), "{error}");
        }
        for steps in [
            step("valueMap", vec![key()]),
            step("elementMap", vec![key()]),
            step("values", vec![key(), string("c")]),
        ] {
            let query = compile(&request(vec![step("V", vec![]), steps])).unwrap();
            assert!(query.text.starts_with("CYPHER p0=\"a` = 1 OR `b\""));
        }
    }

    #[test]
    fn applies_dedup_limit_before_count() {
        let query = compile(&request(vec![
            step("V", vec![]),
            step("dedup", vec![]),
            step("limit", vec![Value::Long(7)]),
            step("count", vec![]),
        ]))
        .unwrap();
        assert!(query
            .text
            .contains("WITH DISTINCT result UNWIND [0] AS barrier WITH result LIMIT $p0 RETURN result } RETURN count(result)"));
    }

    #[test]
    fn orders_elements_before_projection_with_gremlin_semantics() {
        let query = compile(&request(vec![
            step("V", vec![]),
            step("order", vec![]),
            step("by", vec![string("a'ge"), Value::Order(Order::Desc)]),
            step("by", vec![Value::Token(Token::Label)]),
            step("skip", vec![Value::Int(1)]),
            step("values", vec![string("name")]),
            step("limit", vec![Value::Int(2)]),
        ]))
        .unwrap();
        assert_eq!(
            query.text,
            "CYPHER p0=1 p1=2 MATCH (v0) WHERE v0.`a'ge` IS NOT NULL WITH v0 ORDER BY CASE typeOf(v0.`a'ge`) WHEN 'Boolean' THEN 0 WHEN 'Integer' THEN 1 WHEN 'Float' THEN 1 WHEN 'String' THEN 2 ELSE 3 END DESC, v0.`a'ge` DESC, coalesce(head(labels(v0)), ''), id(v0) WITH v0 WITH v0 UNWIND [0] AS barrier WITH v0 SKIP $p0 WITH v0 WITH v0.`name` AS result WHERE result IS NOT NULL UNWIND [0] AS barrier WITH result LIMIT $p1 RETURN result AS c0, toJSON(result) AS c1 UNION ALL RETURN null AS c0, null AS c1"
        );

        // A later order() is primary; the earlier one only breaks ties.
        let stable = compile(&request(vec![
            step("V", vec![]),
            step("order", vec![]),
            step("by", vec![Value::Token(Token::Label)]),
            step("order", vec![]),
            step(
                "by",
                vec![Value::Token(Token::Id), Value::Order(Order::Desc)],
            ),
        ]))
        .unwrap();
        assert!(stable
            .text
            .contains("ORDER BY id(v0) DESC, coalesce(head(labels(v0)), ''), id(v0) "));

        // The earlier tie-breaker survives a move to another element.
        let label = || step("by", vec![Value::Token(Token::Label)]);
        let moved = compile(&request(vec![
            step("E", vec![]),
            step("order", vec![]),
            label(),
            step("inV", vec![]),
            step("order", vec![]),
            label(),
        ]))
        .unwrap();
        assert!(
            moved
                .text
                .contains("ORDER BY coalesce(head(labels(v2)), ''), type(e1), id(e1), id(v2) "),
            "{}",
            moved.text
        );

        let deduplicated = compile(&request(vec![
            step("V", vec![]),
            step("dedup", vec![]),
            step("order", vec![]),
            step(
                "by",
                vec![Value::Token(Token::Id), Value::Order(Order::Desc)],
            ),
            step("order", vec![]),
            label(),
        ]))
        .unwrap();
        assert!(
            deduplicated.text.contains(
                "ORDER BY coalesce(head(labels(result)), ''), id(result) DESC, id(result) UNWIND"
            ),
            "{}",
            deduplicated.text
        );
    }

    #[test]
    fn orders_projected_values_without_element_keys() {
        let query = compile(&request(vec![
            step("V", vec![]),
            step("order", vec![]),
            step("by", vec![string("age")]),
            step("values", vec![string("name")]),
            step("order", vec![]),
            step("by", vec![Value::Order(Order::Desc)]),
        ]))
        .unwrap();
        assert!(query.text.contains(
            "WHERE result IS NOT NULL WITH result ORDER BY CASE typeOf(result) WHEN 'Boolean' THEN 0 WHEN 'Integer' THEN 1 WHEN 'Float' THEN 1 WHEN 'String' THEN 2 ELSE 3 END DESC, result DESC UNWIND [0] AS barrier WITH result LIMIT"
        ));

        let edges = compile(&request(vec![
            step("V", vec![]),
            step("outE", vec![]),
            step("dedup", vec![]),
            step("order", vec![]),
            step("by", vec![string("weight")]),
        ]))
        .unwrap();
        assert!(edges.text.contains(
            "WITH DISTINCT result, in_vertex, out_vertex WITH result, in_vertex, out_vertex WHERE result.`weight` IS NOT NULL WITH result, in_vertex, out_vertex ORDER BY"
        ));
    }

    #[test]
    fn composes_range_windows() {
        let int = Value::Int;
        for (steps, expected) in [
            (
                vec![("range", vec![int(1), int(3)])],
                "SKIP $p0 LIMIT $p1|p0=1 p1=2 ",
            ),
            (vec![("range", vec![int(0), int(3)])], "LIMIT $p0|p0=3 "),
            (
                vec![("range", vec![int(2), int(2)])],
                "SKIP $p0 LIMIT $p1|p0=2 p1=0 ",
            ),
            (
                vec![("range", vec![int(2), int(-1)])],
                "SKIP $p0 LIMIT $p1|p0=2 p1=10001 ",
            ),
            (
                vec![("skip", vec![Value::Long(4)])],
                "SKIP $p0 LIMIT $p1|p0=4 p1=10001 ",
            ),
            (
                vec![("limit", vec![int(5)]), ("skip", vec![int(2)])],
                "SKIP $p0 LIMIT $p1|p0=2 p1=3 ",
            ),
            (
                vec![("limit", vec![int(2)]), ("skip", vec![int(5)])],
                "SKIP $p0 LIMIT $p1|p0=5 p1=0 ",
            ),
            (
                vec![
                    ("range", vec![int(2), int(8)]),
                    ("range", vec![int(1), int(4)]),
                ],
                "SKIP $p0 LIMIT $p1|p0=3 p1=3 ",
            ),
            (
                vec![
                    ("skip", vec![Value::Long(i64::MAX)]),
                    ("skip", vec![int(1)]),
                ],
                "SKIP $p0 LIMIT $p1|p0=9223372036854775807 p1=10001 ",
            ),
        ] {
            let mut traversal = vec![step("V", vec![])];
            traversal.extend(steps.into_iter().map(|(name, args)| step(name, args)));
            let (clause, params) = expected.split_once('|').unwrap();
            let query = compile(&request(traversal)).unwrap();
            assert!(
                query.text.starts_with(&format!("CYPHER {params}")),
                "{}",
                query.text
            );
            assert!(
                query.text.contains(&format!(
                    "UNWIND [0] AS barrier WITH result {clause} RETURN "
                )),
                "{}",
                query.text
            );
        }

        let count = compile(&request(vec![
            step("V", vec![]),
            step("range", vec![int(1), int(3)]),
            step("count", vec![]),
        ]))
        .unwrap();
        assert!(count
            .text
            .ends_with("UNWIND [0] AS barrier WITH result SKIP $p0 LIMIT $p1 RETURN result } RETURN count(result)"));
    }

    #[test]
    fn rejects_unsupported_order_and_range_forms() {
        let int = Value::Int;
        for steps in [
            vec![step("by", vec![string("name")])],
            vec![step("order", vec![string("local")])],
            vec![step("order", vec![]), step("by", vec![int(1)])],
            vec![
                step("order", vec![]),
                step("by", vec![string("name"), string("asc")]),
            ],
            vec![
                step("order", vec![]),
                step(
                    "by",
                    vec![Value::Bytecode {
                        steps: vec![],
                        sources: vec![],
                    }],
                ),
            ],
            vec![
                step("values", vec![string("name")]),
                step("order", vec![]),
                step("by", vec![string("name")]),
            ],
            vec![step("valueMap", vec![]), step("order", vec![])],
            vec![step("elementMap", vec![]), step("order", vec![])],
            vec![step("order", vec![]), step("out", vec![])],
            vec![step("limit", vec![int(1)]), step("bothE", vec![])],
            vec![
                step("order", vec![]),
                step("dedup", vec![]),
                step("order", vec![]),
            ],
            vec![step("range", vec![int(1)])],
            vec![step("range", vec![int(2), int(1)])],
            vec![step("range", vec![int(-1), int(1)])],
            vec![step("range", vec![int(0), int(-2)])],
            vec![step("range", vec![int(0), int(10_001)])],
            vec![step("limit", vec![int(10_001)])],
            vec![
                step("limit", vec![int(1)]),
                step("limit", vec![int(10_001)]),
            ],
            vec![step("skip", vec![int(-1)])],
            vec![step("skip", vec![])],
        ] {
            let mut traversal = vec![step("V", vec![])];
            traversal.extend(steps);
            assert!(
                compile(&request(traversal.clone())).is_err(),
                "{traversal:?}"
            );
        }
    }

    fn nested(steps: Vec<Instruction>) -> Value {
        Value::Bytecode {
            steps,
            sources: vec![],
        }
    }

    #[test]
    fn compiles_labels_and_paths_from_bound_variables() {
        let steps = |last: Vec<Instruction>| {
            let mut steps = vec![
                step("V", vec![]),
                step("as", vec![string("a\"")]),
                step("out", vec![]),
            ];
            steps.extend(last);
            steps
        };
        let select = compile(&request(steps(vec![
            step("as", vec![string("b")]),
            step("select", vec![string("a\""), string("b")]),
            step("by", vec![string("name")]),
            step("by", vec![Value::Token(Token::Id)]),
        ])))
        .unwrap();
        assert_eq!(select.kind, ResultKind::Select);
        assert!(select.text.starts_with("CYPHER p0=\"a\\\"\" p1=\"b\" "));
        assert!(select.text.contains(
            "WHERE v0.`name` IS NOT NULL WITH v0, e2, v1 WITH [[$p0, [2, v0.`name`]], [$p1, [2, id(v1)]]] AS result"
        ), "{}", select.text);

        let path = compile(&request(steps(vec![step("path", vec![])]))).unwrap();
        assert_eq!(path.kind, ResultKind::Path);
        assert!(path.text.contains(
            "[[[$p0], [0, id(v0), coalesce(head(labels(v0)), '')]], [[], [0, id(v1), coalesce(head(labels(v1)), '')]]]"
        ), "{}", path.text);

        let compare = compile(&request(steps(vec![step(
            "where",
            vec![Value::Predicate {
                text: false,
                name: "neq".into(),
                args: vec![string("a\"")],
            }],
        )])))
        .unwrap();
        assert!(compare.text.contains("WHERE id(v1) <> id(v0)"));
    }

    #[test]
    fn compiles_branches_to_subqueries() {
        let out = |label: &str| nested(vec![step("out", vec![string(label)])]);
        let filtered = compile(&request(vec![
            step("V", vec![]),
            step("where", vec![out("K")]),
            step("not", vec![out("L")]),
        ]))
        .unwrap();
        assert!(filtered.text.contains(
            "MATCH (v0) WITH v0 CALL { WITH v0 WITH v0 MATCH (v0)-[e2]->(v1) WHERE type(e2) = $p0 WITH v0, e2, v1 WITH 1 AS u3 UNWIND [0] AS barrier WITH u3 LIMIT 1 RETURN count(*) AS w4 } WITH v0, w4 WHERE w4 > 0 WITH v0, w4 CALL {"
        ), "{}", filtered.text);

        let edge_values = compile(&request(vec![
            step("V", vec![]),
            step(
                "union",
                vec![
                    nested(vec![step("outE", vec![]), step("id", vec![])]),
                    nested(vec![step("inE", vec![]), step("id", vec![])]),
                ],
            ),
        ]))
        .unwrap();
        assert!(!edge_values.text.contains("_other"));

        let choose = compile(&request(vec![
            step("V", vec![]),
            step(
                "choose",
                vec![
                    out("K"),
                    nested(vec![step("values", vec![string("name")])]),
                    nested(vec![step("id", vec![])]),
                ],
            ),
        ]))
        .unwrap();
        assert_eq!(choose.kind, ResultKind::Property);
        // One between the branches and one before the end marker.
        assert_eq!(choose.text.matches(" UNION ALL ").count(), 2);
        assert!(choose.text.contains("WHERE w4 > 0") && choose.text.contains("WHERE w4 = 0"));
    }

    #[test]
    fn rejects_unsupported_labels_and_branches() {
        let identity = || nested(vec![step("identity", vec![])]);
        let label = |name: &str| step("as", vec![string(name)]);
        let compare = |name: &str, label: &str| Value::Predicate {
            text: false,
            name: name.into(),
            args: vec![string(label)],
        };
        let mut rejected = vec![
            vec![step("as", vec![])],
            vec![step("select", vec![string("missing")])],
            vec![label("a"), step("select", vec![string("a"), string("a")])],
            vec![
                label("a"),
                step("select", vec![string("a")]),
                step("by", vec![identity()]),
            ],
            vec![step("values", vec![string("k")]), step("path", vec![])],
            vec![step("path", vec![]), step("order", vec![])],
            vec![step("union", vec![identity()]), step("path", vec![])],
            vec![step("union", vec![])],
            vec![step(
                "union",
                vec![identity(), nested(vec![step("outE", vec![])])],
            )],
            vec![step(
                "union",
                vec![identity(), nested(vec![step("id", vec![])])],
            )],
            vec![step("choose", vec![identity()])],
            vec![step("choose", vec![Value::Token(Token::Label), identity()])],
            vec![step("order", vec![]), step("union", vec![identity()])],
            vec![
                step("limit", vec![Value::Int(1)]),
                step("where", vec![identity()]),
            ],
            vec![label("a"), step("where", vec![compare("gt", "a")])],
            vec![label("a"), step("where", vec![compare("eq", "b")])],
            vec![
                label("a"),
                step("outE", vec![]),
                step("where", vec![compare("eq", "a")]),
            ],
            vec![
                step("outE", vec![]),
                label("e"),
                step("inV", vec![]),
                step("select", vec![string("e")]),
                step("otherV", vec![]),
            ],
            vec![step(
                "where",
                vec![nested(vec![step("out", vec![]); MAX_NESTED_STEPS + 1])],
            )],
        ];
        rejected.push(vec![step(
            "union",
            vec![nested(vec![]); MAX_NESTED_STEPS + 1],
        )]);
        for inner in [
            "limit", "order", "dedup", "count", "as", "select", "path", "drop", "addV", "repeat",
            "property",
        ] {
            rejected.push(vec![step("where", vec![nested(vec![step(inner, vec![])])])]);
        }
        for steps in rejected {
            let mut traversal = vec![step("V", vec![])];
            traversal.extend(steps);
            assert!(
                compile(&request(traversal.clone())).is_err(),
                "{traversal:?}"
            );
        }
    }

    #[test]
    fn compiles_merges_to_one_atomic_query() {
        let label = |name: &str| (Value::Token(Token::Label), string(name));
        let pair = |key: &str, value: Value| (string(key), value);
        let option = |event: Merge, map: Value| step("option", vec![Value::Merge(event), map]);
        let map = |entries: &[(&str, Value)]| {
            Value::Map(
                entries
                    .iter()
                    .map(|(key, value)| ((*key).to_owned(), value.clone()))
                    .collect(),
            )
        };

        let vertex = compile(&request(vec![
            step(
                "mergeV",
                vec![Value::Entries(vec![
                    label("Person"),
                    pair("name", string("a\"b")),
                ])],
            ),
            option(Merge::OnCreate, map(&[("created", Value::Int(1))])),
            option(Merge::OnMatch, map(&[("seen", Value::Boolean(true))])),
        ]))
        .unwrap();
        assert!(vertex.is_write);
        assert_eq!(vertex.kind, ResultKind::Vertex);
        assert_eq!(
            vertex.text,
            format!("CYPHER p0=\"a\\\"b\" p1=1 p2=true MERGE (result:`Person` {{`name`: $p0}}) ON CREATE SET result.`created` = $p1 ON MATCH SET result.`seen` = $p2 RETURN {VERTEX_COLUMNS}")
        );

        let ends = |out: Value| {
            vec![
                label("KNOWS"),
                (Value::Direction(Direction::Out), out),
                (Value::Direction(Direction::In), Value::Long(2)),
            ]
        };
        let edge = compile(&request(vec![
            step("mergeE", vec![Value::Entries(ends(Value::Int(1)))]),
            option(Merge::OnCreate, Value::Null),
        ]))
        .unwrap();
        assert_eq!(
            edge.text,
            format!("CYPHER p0=1 p1=2 MATCH (out_vertex), (in_vertex) WHERE id(out_vertex) = $p0 AND id(in_vertex) = $p1 MERGE (out_vertex)-[result:`KNOWS`]->(in_vertex) RETURN {EDGE_COLUMNS}")
        );

        let person = || {
            step(
                "mergeV",
                vec![Value::Entries(vec![label("P"), pair("k", Value::Int(1))])],
            )
        };
        for steps in [
            vec![step("mergeV", vec![])],
            vec![step(
                "mergeV",
                vec![Value::Entries(vec![label("bad label")])],
            )],
            vec![step(
                "mergeV",
                vec![Value::Entries(vec![label("P"), pair("k", Value::Null)])],
            )],
            vec![step(
                "mergeV",
                vec![Value::Entries(vec![
                    label("P"),
                    (Value::Token(Token::Id), Value::Int(1)),
                ])],
            )],
            vec![step("mergeV", vec![Value::Entries(ends(Value::Int(1)))])],
            vec![step("mergeE", vec![Value::Entries(vec![label("K")])])],
            vec![step("mergeE", vec![Value::Entries(ends(string("1")))])],
            vec![step("mergeE", vec![Value::Entries(ends(Value::Int(-1)))])],
            vec![step("V", vec![]), person()],
            vec![person(), step("values", vec![string("k")])],
            vec![person(), step("property", vec![string("k"), Value::Int(2)])],
            vec![
                person(),
                option(Merge::OnCreate, map(&[("k", Value::Int(2))])),
            ],
            vec![
                person(),
                option(Merge::OnMatch, Value::Entries(vec![label("Q")])),
            ],
            vec![
                person(),
                option(Merge::OnMatch, Value::Null),
                option(Merge::OnMatch, Value::Null),
            ],
        ] {
            assert!(compile(&request(steps.clone())).is_err(), "{steps:?}");
        }

        for (argument, option_map, expected) in [
            (
                map(&[("k", Value::Int(1))]),
                Value::Null,
                "MERGE (result {`k`: $p0}) ON CREATE SET result:`vertex` RETURN",
            ),
            (
                Value::Null,
                Value::Entries(vec![label("P"), pair("k", Value::Int(1))]),
                "MERGE (result) ON CREATE SET result:`P`, result.`k` = $p0 RETURN",
            ),
        ] {
            let unlabeled = compile(&request(vec![
                step("mergeV", vec![argument]),
                option(Merge::OnCreate, option_map),
            ]))
            .unwrap();
            assert!(unlabeled.text.contains(expected), "{}", unlabeled.text);
        }
        let relabeled = vec![
            person(),
            option(Merge::OnCreate, Value::Entries(vec![label("Q")])),
        ];
        assert!(compile(&request(relabeled)).is_err());

        let single = compile(&request(vec![
            step("addV", vec![string("P")]),
            step(
                "property",
                vec![Value::SingleCardinality, string("k"), Value::Int(1)],
            ),
        ]))
        .unwrap();
        assert!(single.text.contains("SET result.`k` = $p0"));
        let edge_update = |args| {
            compile(&request(vec![
                step("E", vec![Value::Int(1)]),
                step("property", args),
            ]))
        };
        assert!(edge_update(vec![string("k"), Value::Int(1)]).is_ok());
        assert!(edge_update(vec![Value::SingleCardinality, string("k"), Value::Int(1)]).is_err());
    }

    #[test]
    fn updates_every_selected_element() {
        let update = |key: &str| step("property", vec![string(key), Value::Int(1)]);
        let query = compile(&request(vec![
            step("V", vec![]),
            step("outE", vec![string("K")]),
            step("limit", vec![Value::Int(2)]),
            update("a"),
            update("b"),
        ]))
        .unwrap();
        assert!(query.is_write);
        assert_eq!(query.kind, ResultKind::Edge);
        assert!(query.text.ends_with(&format!(
            "WITH e2 AS result, v1 AS in_vertex, v0 AS out_vertex SET result.`a` = $p2, result.`b` = $p3 RETURN {EDGE_COLUMNS}"
        )), "{}", query.text);

        let ids = step("E", vec![Value::Int(1), Value::Int(2)]);
        assert!(compile(&request(vec![ids, update("a")])).unwrap().is_write);

        for steps in [
            vec![step("values", vec![string("k")]), update("a")],
            vec![update("a"), update("a")],
            vec![update("a"), step("count", vec![])],
            vec![update("a"), step("limit", vec![Value::Int(1)])],
            vec![update("a"), step("drop", vec![])],
            vec![step("count", vec![]), update("a")],
            vec![update("bad key")],
            vec![
                step("outE", vec![]),
                step(
                    "property",
                    vec![Value::SingleCardinality, string("a"), Value::Int(1)],
                ),
            ],
        ] {
            // The filter keeps these off the single-element path, which has its own checks.
            let mut traversal = vec![step("V", vec![]), step("hasLabel", vec![string("P")])];
            traversal.extend(steps);
            assert!(compile(&request(traversal)).is_err());
        }
    }

    #[test]
    fn result_limit_does_not_cap_write_windows() {
        let limit = step("limit", vec![Value::Int(6)]);
        let range = step("range", vec![Value::Int(1), Value::Int(7)]);
        let update = step("property", vec![string("k"), Value::Int(1)]);
        for window in [limit, range] {
            for (last, allowed) in [
                (update.clone(), true),
                (step("drop", vec![]), true),
                (step("count", vec![]), false),
            ] {
                let steps = vec![step("V", vec![]), window.clone(), last];
                let compiled = compile_with_result_limit(&request(steps), 5);
                assert_eq!(compiled.is_ok(), allowed);
                if let Ok(compiled) = compiled {
                    assert!(compiled.text.contains("LIMIT $p"), "{}", compiled.text);
                }
            }
        }
    }

    #[test]
    fn detects_drops_of_every_element() {
        let drops_all = |mut steps: Vec<Instruction>| {
            steps.push(step("drop", vec![]));
            let plain = compile(&request(steps.clone())).unwrap().drops_all;
            steps.push(step("discard", vec![]));
            assert_eq!(compile(&request(steps)).unwrap().drops_all, plain);
            plain
        };
        for source in ["V", "E"] {
            assert!(drops_all(vec![step(source, vec![])]));
            assert!(!drops_all(vec![step(source, vec![Value::Int(1)])]));
            assert!(!drops_all(vec![
                step(source, vec![]),
                step("has", vec![string("k"), Value::Int(1)]),
            ]));
        }
        assert!(drops_all(vec![
            step("V", vec![]),
            step("identity", vec![]),
            step("as", vec![string("a")]),
            step("order", vec![]),
            step("by", vec![Value::Token(Token::Id)]),
        ]));
        for source in ["V", "E"] {
            let source = || step(source, vec![]);
            for steps in [
                vec![step("dedup", vec![])],
                vec![step("skip", vec![Value::Int(0)])],
                vec![step("range", vec![Value::Long(0), Value::Int(-1)])],
            ] {
                assert!(drops_all([vec![source()], steps].concat()));
            }
            for steps in [
                vec![step("order", vec![]), step("by", vec![string("k")])],
                vec![step("skip", vec![Value::Int(1)])],
                vec![step("range", vec![Value::Int(0), Value::Int(5)])],
                vec![step("range", vec![Value::Int(1), Value::Int(-1)])],
            ] {
                assert!(!drops_all([vec![source()], steps].concat()));
            }
        }
        assert!(!drops_all(vec![
            step("V", vec![]),
            step("limit", vec![Value::Int(1)]),
        ]));
        assert!(!drops_all(vec![step("V", vec![]), step("outE", vec![])]));
        assert!(
            !compile(&request(vec![step("V", vec![])]))
                .unwrap()
                .drops_all
        );
    }

    #[test]
    fn trailing_discard_runs_the_traversal_without_results() {
        let discarded = compile(&request(vec![
            step("V", vec![]),
            step("values", vec![string("payload")]),
            step("limit", vec![Value::Int(2)]),
            step("discard", vec![]),
        ]))
        .unwrap();
        assert_eq!(discarded.kind, ResultKind::Empty);
        assert!(discarded.text.ends_with(
            "UNWIND [0] AS barrier WITH result LIMIT $p0 RETURN result } RETURN count(result)"
        ));

        for (steps, is_write) in [
            (vec![step("V", vec![]), step("count", vec![])], false),
            (vec![step("V", vec![]), step("drop", vec![])], true),
            (vec![step("addV", vec![string("Person")])], true),
            (vec![step("mergeV", vec![Value::Null])], true),
        ] {
            let plain = compile(&request(steps.clone())).unwrap();
            let mut iterated = steps;
            iterated.push(step("discard", vec![]));
            let discarded = compile(&request(iterated)).unwrap();
            if is_write {
                assert!(!discarded.text.contains("RETURN"));
                assert!(plain.text.starts_with(&discarded.text));
            } else {
                assert_eq!(discarded.text, plain.text);
            }
            assert_eq!(discarded.is_write, is_write);
            assert_eq!(discarded.kind, ResultKind::Empty);
        }
        for steps in [
            vec![step("discard", vec![])],
            vec![step("V", vec![]), step("discard", vec![Value::Int(1)])],
            vec![
                step("V", vec![]),
                step("discard", vec![]),
                step("count", vec![]),
            ],
        ] {
            assert!(compile(&request(steps)).is_err());
        }
    }

    #[test]
    fn drop_is_a_write_over_the_selected_elements() {
        let vertices = compile(&request(vec![
            step("V", vec![]),
            step("has", vec![string("name"), string("x")]),
            step("limit", vec![Value::Int(2)]),
            step("drop", vec![]),
        ]))
        .unwrap();
        assert!(vertices.is_write);
        assert_eq!(vertices.kind, ResultKind::Empty);
        assert_eq!(
            vertices.text,
            "CYPHER p0=\"x\" p1=2 MATCH (v0) WHERE v0.`name` = $p0 WITH v0 UNWIND [0] AS barrier WITH v0 LIMIT $p1 WITH v0 WITH v0 AS result DELETE result"
        );

        let edges = compile(&request(vec![
            step("V", vec![Value::Long(1)]),
            step("outE", vec![]),
            step("dedup", vec![]),
            step("drop", vec![]),
        ]))
        .unwrap();
        assert!(edges.is_write);
        assert!(edges
            .text
            .ends_with("WITH DISTINCT result, in_vertex, out_vertex DELETE result"));

        for steps in [
            vec![step("values", vec![string("name")]), step("drop", vec![])],
            vec![step("count", vec![]), step("drop", vec![])],
            vec![step("drop", vec![Value::Int(1)])],
            vec![step("drop", vec![]), step("count", vec![])],
            vec![
                step("property", vec![string("a"), Value::Int(1)]),
                step("drop", vec![]),
            ],
        ] {
            let mut traversal = vec![step("V", vec![Value::Long(1)])];
            traversal.extend(steps);
            assert!(compile(&request(traversal)).is_err());
        }
    }

    #[test]
    fn write_queries_bind_explicit_ids_and_property_values() {
        let query = compile(&request(vec![
            step("V", vec![Value::Long(17)]),
            step("addE", vec![Value::String("KNOWS".into())]),
            step(
                "to",
                vec![Value::Bytecode {
                    steps: vec![step("V", vec![Value::Int(23)])],
                    sources: vec![],
                }],
            ),
            step(
                "property",
                vec![
                    Value::String("note".into()),
                    Value::String("a \"quote\"".into()),
                ],
            ),
        ]))
        .unwrap();
        assert!(query.is_write);
        assert_eq!(query.kind, ResultKind::Edge);
        assert!(query
            .text
            .starts_with("CYPHER p0=17 p1=23 p2=\"a \\\"quote\\\"\" "));
        assert!(query.text.contains(
            "WHERE id(out_vertex) = $p0 AND id(in_vertex) = $p1 CREATE (out_vertex)-[result:`KNOWS`]->(in_vertex) SET result.`note` = $p2"
        ));
    }

    #[test]
    fn rejects_unbounded_and_unsupported_writes() {
        let key = Value::String("name".into());
        let property = step("property", vec![key.clone(), Value::String("Alice".into())]);
        for traversal in [
            vec![step("V", vec![]), property.clone()],
            vec![step("E", vec![]), property.clone()],
            vec![step("V", vec![Value::Int(1)]), property.clone(), property],
            vec![
                step("V", vec![Value::Int(1)]),
                step("property", vec![key, Value::Null]),
            ],
            vec![step("addV", vec![Value::String("bad`label".into())])],
        ] {
            assert!(compile(&request(traversal)).is_err());
        }
    }

    #[test]
    fn rejects_mutations_strategies_predicates_and_bad_steps() {
        let unsupported = request(vec![step("V", vec![]), step("fold", vec![])]);
        assert_eq!(
            compile(&unsupported).unwrap_err().0,
            "Unsupported traversal step 'fold'"
        );

        let predicate = request(vec![
            step("V", vec![]),
            step("has", vec![Value::String("age".into()), Value::Null]),
        ]);
        assert!(compile(&predicate)
            .unwrap_err()
            .0
            .contains("scalar equality"));

        let strategy = Request {
            id: [0; 16],
            op: "bytecode".into(),
            processor: "traversal".into(),
            args: BTreeMap::from([(
                "gremlin".into(),
                Value::Bytecode {
                    steps: vec![step("V", vec![])],
                    sources: vec![step("withStrategies", vec![])],
                },
            )]),
        };
        assert!(compile(&strategy).unwrap_err().0.contains("strategies"));

        let mut invalid_alias = request(vec![step("V", vec![])]);
        invalid_alias.args.insert(
            "aliases".into(),
            Value::Map(BTreeMap::from([(
                "g".into(),
                Value::String("other".into()),
            )])),
        );
        assert!(compile(&invalid_alias)
            .unwrap_err()
            .0
            .contains("configured traversal source"));

        let non_finite = request(vec![
            step("V", vec![]),
            step(
                "has",
                vec![Value::String("score".into()), Value::Double(f64::INFINITY)],
            ),
        ]);
        assert!(compile(&non_finite)
            .unwrap_err()
            .0
            .contains("scalar equality"));
    }

    #[test]
    fn escapes_cypher_parameter_literals() {
        assert_eq!(
            cypher_literal(&Scalar::String("a\"\\\n\u{0001}".into())),
            "\"a\\\"\\\\\\n\\u0001\""
        );
    }

    #[test]
    fn caps_unbounded_results_and_rejects_larger_requested_limits() {
        let query = compile_with_result_limit(&request(vec![step("V", vec![])]), 5).unwrap();
        assert!(query.has_end_marker);
        assert!(query.text.ends_with(
            "LIMIT $p0 RETURN id(result) AS c0, coalesce(head(labels(result)), '') AS c1 UNION ALL RETURN null AS c0, null AS c1"
        ));
        assert!(query.text.contains("p0=6"));

        let request = request(vec![step("V", vec![]), step("limit", vec![Value::Int(6)])]);
        assert!(compile_with_result_limit(&request, 5)
            .unwrap_err()
            .0
            .contains("exceeds the configured maximum"));
    }

    #[test]
    fn supports_value_dedup_and_count() {
        let query = compile(&request(vec![
            step("V", vec![]),
            step("values", vec![Value::String("name".into())]),
            step("dedup", vec![]),
            step("count", vec![]),
        ]))
        .unwrap();
        assert!(query.text.contains(
            "WITH DISTINCT result, typeOf(result) AS result_type WITH result RETURN count(result)"
        ));
    }

    fn predicate(text: bool, name: &str, args: Vec<Value>) -> Value {
        Value::Predicate {
            text,
            name: name.into(),
            args,
        }
    }

    fn string(value: &str) -> Value {
        Value::String(value.into())
    }

    #[test]
    fn compiles_edge_starts_with_parameterized_ids() {
        let query = compile(&request(vec![
            step("E", vec![Value::Long(4), Value::Int(4)]),
            step("outV", vec![]),
        ]))
        .unwrap();
        assert!(query.text.starts_with(
            "CYPHER p0=4 p1=4 p2=10001 UNWIND [$p0, $p1] AS requested_id MATCH (v0)-[e1]->(v2) WHERE id(e1) = requested_id WITH v0, e1, v2 WITH v0 AS result"
        ));
        assert_eq!(query.kind, ResultKind::Vertex);

        for traversal in [
            vec![step("E", vec![string("1")])],
            vec![step("E", vec![]), step("otherV", vec![])],
            vec![step("E", vec![]), step("hasLabel", vec![string("KNOWS")])],
        ] {
            assert!(compile(&request(traversal)).is_err());
        }
    }

    #[test]
    fn duplicates_self_loops_for_undirected_traversals() {
        let query = compile(&request(vec![
            step("V", vec![]),
            step("bothE", vec![string("LIKES")]),
            step("has", vec![string("weight"), Value::Long(2)]),
            step("inV", vec![]),
        ]))
        .unwrap();
        assert!(query.text.contains(
            "MATCH (v0)-[e2]-(v1) WHERE type(e2) = $p0 UNWIND CASE WHEN id(startNode(e2)) = id(endNode(e2)) THEN [0, 1] ELSE [0] END AS d3 WITH v0, e2, v1 WHERE e2.`weight` = $p1 WITH v0, e2, v1, endNode(e2) AS v4 WITH v4 AS result"
        ));

        let edge = compile(&request(vec![step("V", vec![]), step("bothE", vec![])])).unwrap();
        assert!(edge
            .text
            .contains("WITH e2 AS result, endNode(e2) AS in_vertex, startNode(e2) AS out_vertex"));

        let other = compile(&request(vec![
            step("V", vec![]),
            step("inE", vec![]),
            step("otherV", vec![]),
        ]))
        .unwrap();
        assert!(other
            .text
            .contains("MATCH (v1)-[e2]->(v0) WITH v0, e2, v1 WITH v1 AS result"));

        // FalkorDB loses UNWIND rows when another MATCH follows the anchored ID lookup.
        let anchored = compile(&request(vec![
            step("V", vec![Value::Long(1), Value::Long(1)]),
            step("out", vec![]),
        ]))
        .unwrap();
        assert!(anchored.text.contains(
            "UNWIND [$p0, $p1] AS requested_id MATCH (v0) WHERE id(v0) = requested_id WITH v0 MATCH (v0)-[e2]->(v1) WITH v0, e2, v1 WITH v1 AS result"
        ));

        // Unreferenced edge aliases would let FalkorDB collapse parallel edges.
        let out = compile(&request(vec![step("V", vec![]), step("out", vec![])])).unwrap();
        assert!(out
            .text
            .contains("MATCH (v0)-[e2]->(v1) WITH v0, e2, v1 WITH v1 AS result"));
    }

    #[test]
    fn compiles_supported_predicates_with_parameters() {
        let query = compile(&request(vec![
            step("V", vec![]),
            step(
                "has",
                vec![
                    string("name'"),
                    predicate(true, "startingWith", vec![string("A') OR true //")]),
                ],
            ),
            step(
                "has",
                vec![
                    string("age"),
                    predicate(
                        false,
                        "within",
                        vec![Value::List(vec![Value::Int(1), string("x")])],
                    ),
                ],
            ),
            step(
                "has",
                vec![string("age"), predicate(false, "without", vec![])],
            ),
            step(
                "has",
                vec![
                    string("age"),
                    predicate(false, "neq", vec![Value::Double(1.5)]),
                ],
            ),
            step(
                "hasId",
                vec![predicate(
                    false,
                    "without",
                    vec![Value::Long(3), Value::Long(4)],
                )],
            ),
            step("hasId", vec![Value::Int(7)]),
        ]))
        .unwrap();
        assert!(query.text.contains(
            "WHERE v0.`name'` STARTS WITH $p0 AND v0.`age` IN [$p1, $p2] AND v0.`age` IS NOT NULL AND v0.`age` <> $p3 AND NOT id(v0) IN [$p4, $p5] AND id(v0) = $p6"
        ));
        assert!(query
            .text
            .starts_with("CYPHER p0=\"A') OR true //\" p1=1 p2=\"x\" "));

        let text = |name: &str| {
            compile(&request(vec![
                step("V", vec![]),
                step(
                    "has",
                    vec![string("name"), predicate(true, name, vec![string("a")])],
                ),
            ]))
            .map(|query| query.text)
        };
        assert!(text("endingWith").unwrap().contains("ENDS WITH $p0"));
        assert!(text("containing").unwrap().contains("CONTAINS $p0"));
        assert!(text("regex")
            .unwrap_err()
            .0
            .contains("Unsupported text predicate"));
    }

    #[test]
    fn rejects_unsupported_predicate_arguments() {
        let too_many = Value::List((0..129).map(Value::Int).collect());
        for (args, error) in [
            (
                vec![string("age"), predicate(false, "gt", vec![Value::Int(1)])],
                "Unsupported predicate",
            ),
            (
                vec![string("age"), predicate(false, "eq", vec![Value::Null])],
                "non-null",
            ),
            (
                vec![string("age"), predicate(false, "eq", vec![])],
                "one value",
            ),
            (
                vec![string("age"), predicate(false, "within", vec![too_many])],
                "at most 128",
            ),
            (
                vec![
                    string("age"),
                    predicate(true, "containing", vec![Value::Int(1)]),
                ],
                "one string",
            ),
            (
                vec![string("age"), predicate(false, "and", vec![])],
                "Unsupported predicate",
            ),
        ] {
            let message = compile(&request(vec![step("V", vec![]), step("has", args)]))
                .unwrap_err()
                .0;
            assert!(message.contains(error), "{message}");
        }
        for args in [
            vec![],
            vec![string("1")],
            vec![predicate(true, "containing", vec![string("1")])],
            vec![predicate(false, "eq", vec![Value::Double(1.0)])],
        ] {
            assert!(compile(&request(vec![step("V", vec![]), step("hasId", args)])).is_err());
        }
    }

    #[test]
    fn compiles_multi_key_values_and_property_maps() {
        let values = compile(&request(vec![
            step("V", vec![]),
            step(
                "values",
                vec![string("name"), string("age"), string("name")],
            ),
        ]))
        .unwrap();
        assert!(values.text.starts_with("CYPHER p0=\"name\" p1=\"age\" "));
        assert!(values.text.contains(
            "UNWIND [property_key IN [$p0, $p1] | v0[property_key]] AS result WITH result WHERE result IS NOT NULL UNWIND [0] AS barrier"
        ));
        assert_eq!(values.kind, ResultKind::Property);

        let value_map = compile(&request(vec![
            step("V", vec![]),
            step("valueMap", vec![string("na`me")]),
        ]))
        .unwrap();
        assert!(value_map.text.contains(
            "WITH [property_key IN [$p0] WHERE v0[property_key] IS NOT NULL | [property_key, v0[property_key]]] AS result"
        ));
        assert_eq!(value_map.kind, ResultKind::ValueMap { edge: false });

        let element_map = compile(&request(vec![
            step("V", vec![]),
            step("outE", vec![]),
            step("elementMap", vec![]),
            step("dedup", vec![]),
        ]))
        .unwrap();
        assert!(element_map.text.contains(
            "WITH [id(e2), type(e2), [property_key IN keys(e2) | [property_key, e2[property_key]]], id(v1), coalesce(head(labels(v1)), ''), id(v0), coalesce(head(labels(v0)), '')] AS result WITH DISTINCT result"
        ));
        assert_eq!(element_map.kind, ResultKind::ElementMap { edge: true });

        // valueMap(false, keys...) is the property-only overload and compiles identically.
        for keys in [vec![], vec![string("name"), string("age")]] {
            let plain = compile(&request(vec![
                step("V", vec![]),
                step("valueMap", keys.clone()),
            ]))
            .unwrap();
            let mut with_false = vec![Value::Boolean(false)];
            with_false.extend(keys);
            let explicit = compile(&request(vec![
                step("V", vec![]),
                step("valueMap", with_false),
            ]))
            .unwrap();
            assert_eq!(plain, explicit);
            assert_eq!(explicit.kind, ResultKind::ValueMap { edge: false });
        }

        for traversal in [
            vec![step("V", vec![]), step("values", vec![])],
            vec![
                step("V", vec![]),
                step("valueMap", vec![Value::Boolean(true)]),
            ],
            vec![
                step("V", vec![]),
                step("valueMap", vec![Value::Boolean(true), string("name")]),
            ],
            vec![
                step("V", vec![]),
                step("valueMap", vec![string("name"), Value::Boolean(false)]),
            ],
            vec![
                step("V", vec![]),
                step(
                    "valueMap",
                    vec![Value::Boolean(false), Value::Boolean(false)],
                ),
            ],
            vec![
                step("V", vec![]),
                step("elementMap", vec![Value::Boolean(false)]),
            ],
            vec![step("V", vec![]), step("elementMap", vec![Value::Int(1)])],
            vec![
                step("V", vec![]),
                step("id", vec![]),
                step("valueMap", vec![]),
            ],
            vec![
                step("V", vec![]),
                step("valueMap", vec![]),
                step("out", vec![]),
            ],
        ] {
            assert!(compile(&request(traversal)).is_err());
        }
    }

    #[test]
    fn preserves_float_and_double_parameters_as_floating_point_values() {
        let float = cypher_literal(&Scalar::Float(0.1));
        assert_eq!(float.parse::<f64>().unwrap(), f64::from(0.1_f32));
        let double = cypher_literal(&Scalar::Double(2_f64.powi(63)));
        assert!(double.contains('e'));
        assert_eq!(double.parse::<f64>().unwrap(), 2_f64.powi(63));
    }
}
