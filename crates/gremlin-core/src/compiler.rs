use crate::protocol::{Instruction, Request, Value};
use std::fmt;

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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Element {
    Vertex,
    Edge,
    Value,
}

struct Compiler {
    pattern: String,
    predicates: Vec<String>,
    params: Vec<Scalar>,
    current: String,
    kind: Element,
    edge: Option<(String, String)>,
    projection: Option<String>,
    result_kind: ResultKind,
    dedup: bool,
    limit: Option<i64>,
    count: bool,
    terminal: bool,
    drop_null: bool,
    max_results: usize,
    variable_index: usize,
}

impl Compiler {
    fn new() -> Self {
        Self {
            pattern: String::new(),
            predicates: Vec::new(),
            params: Vec::new(),
            current: String::new(),
            kind: Element::Vertex,
            edge: None,
            projection: None,
            result_kind: ResultKind::Vertex,
            dedup: false,
            limit: None,
            count: false,
            terminal: false,
            drop_null: false,
            max_results: 10_000,
            variable_index: 0,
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

    fn fresh_vertex(&mut self) -> String {
        let name = format!("v{}", self.variable_index);
        self.variable_index += 1;
        name
    }

    fn compile(mut self, instructions: &[Instruction]) -> Result<CompiledQuery, QueryError> {
        let Some(first) = instructions.first() else {
            return Err(QueryError("Traversal bytecode must contain V()".into()));
        };
        if first.operator != "V" {
            return Err(QueryError("Only V() traversals are supported".into()));
        }
        if first.args.len() > 128 {
            return Err(QueryError("V() accepts at most 128 ids".into()));
        }

        self.current = "v0".into();
        self.variable_index = 1;
        self.pattern = "(v0)".into();
        let mut prefix = String::new();
        if !first.args.is_empty() {
            let mut ids = Vec::with_capacity(first.args.len());
            for id in &first.args {
                let id = match id {
                    Value::Int(id) => Scalar::Int(*id),
                    Value::Long(id) => Scalar::Long(*id),
                    _ => return Err(QueryError("V() ids must be integer graph ids".into())),
                };
                ids.push(self.parameter(id));
            }
            prefix = format!("UNWIND [{}] AS requested_id ", ids.join(", "));
            self.predicates.push("id(v0) = requested_id".into());
        }

        for instruction in instructions.iter().skip(1) {
            if self.terminal {
                return Err(QueryError(format!(
                    "Traversal step '{}' cannot follow count()",
                    instruction.operator
                )));
            }
            if self.limit.is_some() && instruction.operator != "count" {
                return Err(QueryError(
                    "limit() must be the final traversal step before count()".into(),
                ));
            }
            if self.dedup && !matches!(instruction.operator.as_str(), "limit" | "count") {
                return Err(QueryError(
                    "dedup() must follow traversal steps and precede only limit() or count()"
                        .into(),
                ));
            }

            match instruction.operator.as_str() {
                "hasLabel" => self.has_label(instruction)?,
                "has" => self.has(instruction)?,
                "out" | "in" => self.traverse(instruction, false)?,
                "outE" | "inE" => self.traverse(instruction, true)?,
                "inV" => self.edge_endpoint(instruction, false)?,
                "outV" => self.edge_endpoint(instruction, true)?,
                "id" => self.project(instruction, "id", ResultKind::Scalar)?,
                "label" => self.project(instruction, "label", ResultKind::Scalar)?,
                "values" => self.values(instruction)?,
                "dedup" => self.dedup(instruction)?,
                "limit" => self.limit(instruction)?,
                "count" => self.count(instruction)?,
                unsupported => {
                    return Err(QueryError(format!(
                        "Unsupported traversal step '{unsupported}'"
                    )));
                }
            }
        }

        let mut query = format!("{prefix}MATCH {} ", self.pattern);
        if !self.predicates.is_empty() {
            query.push_str("WHERE ");
            query.push_str(&self.predicates.join(" AND "));
            query.push(' ');
        }
        query.push_str("WITH ");
        if self.result_kind == ResultKind::Edge {
            let (out_vertex, in_vertex) = self.edge.clone().expect("edge endpoints exist");
            query.push_str(&format!(
                "{} AS result, {} AS in_vertex, {} AS out_vertex",
                self.current, in_vertex, out_vertex
            ));
        } else {
            let projection = self.projection.clone().unwrap_or_else(|| match self.kind {
                Element::Vertex => self.current.clone(),
                Element::Edge => self.current.clone(),
                Element::Value => unreachable!("value projections are stored explicitly"),
            });
            query.push_str(&projection);
            query.push_str(" AS result");
        }

        if self.drop_null {
            query.push_str(" WHERE result IS NOT NULL");
        }
        if self.dedup {
            if self.result_kind == ResultKind::Edge {
                query.push_str(" WITH DISTINCT result, in_vertex, out_vertex");
            } else {
                query.push_str(" WITH DISTINCT result");
            }
        }
        if self.count {
            if let Some(limit) = self.limit {
                let parameter = self.parameter(Scalar::Long(limit));
                query = format!(
                    "CALL {{ {query} RETURN result LIMIT {parameter} }} RETURN count(result)"
                );
            } else {
                query.push_str(" RETURN count(result)");
            }
        } else if self.result_kind == ResultKind::Edge {
            let limit = self.limit.unwrap_or(self.max_results as i64 + 1);
            let parameter = self.parameter(Scalar::Long(limit));
            query.push_str(&format!(
                " RETURN id(result), type(result), id(in_vertex), coalesce(head(labels(in_vertex)), ''), id(out_vertex), coalesce(head(labels(out_vertex)), '') LIMIT {parameter}"
            ));
        } else {
            let limit = self.limit.unwrap_or(self.max_results as i64 + 1);
            let parameter = self.parameter(Scalar::Long(limit));
            let projection = match self.result_kind {
                ResultKind::Vertex => "id(result), coalesce(head(labels(result)), '')",
                ResultKind::Property => "result, toJSON(result)",
                _ => "result",
            };
            query.push_str(&format!(" RETURN {projection} LIMIT {parameter}"));
        }

        let mut params = String::new();
        for (index, value) in self.params.iter().enumerate() {
            params.push_str(&format!("p{index}={} ", cypher_literal(value)));
        }

        Ok(CompiledQuery {
            text: format!("CYPHER {params}{query}"),
            kind: if self.count {
                ResultKind::Scalar
            } else {
                self.result_kind
            },
            max_results: self.max_results,
        })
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
        let variable = self.value()?.to_owned();
        if self.kind == Element::Value {
            return Err(QueryError("has() requires an element traverser".into()));
        }
        if instruction.args.len() != 2 {
            return Err(QueryError(
                "has() supports exactly a key and scalar equality value".into(),
            ));
        }
        let Value::String(key) = &instruction.args[0] else {
            return Err(QueryError("has() property keys must be strings".into()));
        };
        let value = scalar(&instruction.args[1])
            .ok_or_else(|| QueryError("has() supports scalar equality values only".into()))?;
        let value = self.parameter(value);
        let key = cypher_identifier(key)?;
        self.predicates.push(format!("{variable}.{key} = {value}"));
        Ok(())
    }

    fn traverse(&mut self, instruction: &Instruction, edge_result: bool) -> Result<(), QueryError> {
        let from = self.require_vertex(&instruction.operator)?.to_owned();
        let next = self.fresh_vertex();
        let edge = format!("e{}", self.variable_index);
        self.variable_index += 1;
        let directed = instruction.operator.starts_with("out");
        let pattern = if directed {
            format!("({from})-[{edge}]->({next})")
        } else {
            format!("({next})-[{edge}]->({from})")
        };
        self.pattern.push_str(&format!("MATCH {pattern} "));

        if instruction.args.len() > 128 {
            return Err(QueryError(format!(
                "{} accepts at most 128 labels",
                instruction.operator
            )));
        }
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

        if edge_result {
            self.current = edge;
            self.kind = Element::Edge;
            self.edge = Some(if directed { (from, next) } else { (next, from) });
            self.result_kind = ResultKind::Edge;
        } else {
            self.current = next;
            self.kind = Element::Vertex;
            self.edge = None;
            self.result_kind = ResultKind::Vertex;
        }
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
        let (source, target) = self.edge.take().expect("edge endpoints exist");
        self.current = if out { source } else { target };
        self.kind = Element::Vertex;
        self.result_kind = ResultKind::Vertex;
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
        self.projection = Some(expression);
        self.kind = Element::Value;
        self.result_kind = result_kind;
        Ok(())
    }

    fn values(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        let variable = self.value()?.to_owned();
        if self.kind == Element::Value {
            return Err(QueryError("values() requires an element traverser".into()));
        }
        if instruction.args.len() != 1 {
            return Err(QueryError(
                "values() supports exactly one property key".into(),
            ));
        }
        let Value::String(key) = &instruction.args[0] else {
            return Err(QueryError("values() property keys must be strings".into()));
        };
        let key = cypher_identifier(key)?;
        self.projection = Some(format!("{variable}.{key}"));
        self.kind = Element::Value;
        self.result_kind = ResultKind::Property;
        self.drop_null = true;
        Ok(())
    }

    fn dedup(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        self.value()?;
        if !instruction.args.is_empty() {
            return Err(QueryError("dedup() does not accept arguments".into()));
        }
        self.dedup = true;
        Ok(())
    }

    fn limit(&mut self, instruction: &Instruction) -> Result<(), QueryError> {
        self.value()?;
        if instruction.args.len() != 1 {
            return Err(QueryError(
                "limit() requires one non-negative integer".into(),
            ));
        }
        let limit = match instruction.args[0] {
            Value::Int(limit) => i64::from(limit),
            Value::Long(limit) => limit,
            _ => {
                return Err(QueryError(
                    "limit() requires one non-negative integer".into(),
                ))
            }
        };
        if limit < 0 {
            return Err(QueryError("limit() must be non-negative".into()));
        }
        self.limit = Some(self.limit.map_or(limit, |current| current.min(limit)));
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
    if let Some(Value::Long(limit)) = steps
        .iter()
        .find(|step| step.operator == "limit")
        .and_then(|step| step.args.first())
    {
        if *limit > max_results as i64 {
            return Err(QueryError(format!(
                "limit({limit}) exceeds the configured maximum of {max_results} results"
            )));
        }
    } else if let Some(Value::Int(limit)) = steps
        .iter()
        .find(|step| step.operator == "limit")
        .and_then(|step| step.args.first())
    {
        if *limit >= 0 && *limit as usize > max_results {
            return Err(QueryError(format!(
                "limit({limit}) exceeds the configured maximum of {max_results} results"
            )));
        }
    }
    let mut compiler = Compiler::new();
    compiler.max_results = max_results;
    compiler.compile(steps)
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
    if value.is_empty() || value.chars().any(char::is_control) {
        return Err(QueryError(
            "Property keys must be non-empty and contain no control characters".into(),
        ));
    }
    Ok(format!("`{}`", value.replace('`', "``")))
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
                    Value::String("name`{};".into()),
                    Value::String("Ada".into()),
                ],
            ),
            step("out", vec![Value::String("KNOWS".into())]),
            step("values", vec![Value::String("name".into())]),
        ]);
        let query = compile(&request).unwrap();
        assert!(query.text.contains("v0.`name``{};` = $p0"));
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
            .contains("WITH DISTINCT result RETURN result LIMIT $p0 } RETURN count(result)"));
    }

    #[test]
    fn rejects_mutations_strategies_predicates_and_bad_steps() {
        let unsupported = request(vec![step("V", vec![]), step("drop", vec![])]);
        assert_eq!(
            compile(&unsupported).unwrap_err().0,
            "Unsupported traversal step 'drop'"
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
        assert!(query.text.ends_with("LIMIT $p0"));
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
        assert!(query
            .text
            .contains("WITH DISTINCT result RETURN count(result)"));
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
