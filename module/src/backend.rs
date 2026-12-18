use gremlin_core::{CompiledQuery, GraphValue, ResultKind, Vertex};
use redis::{aio::MultiplexedConnection, AsyncConnectionConfig, Value as RedisValue};
use serde_json::Value as JsonValue;
use std::time::Duration;

const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

pub async fn authenticate(
    port: u16,
    username: &str,
    password: &str,
    query_timeout_ms: u64,
) -> Result<MultiplexedConnection, String> {
    let client = redis::Client::open(format!("redis://127.0.0.1:{port}/"))
        .map_err(|error| format!("Invalid Valkey endpoint: {error}"))?;
    let mut connection = client
        .get_multiplexed_async_connection_with_config(
            &AsyncConnectionConfig::new().set_response_timeout(Some(Duration::from_secs(5))),
        )
        .await
        .map_err(|_| "Could not authenticate with the local Valkey server".to_owned())?;
    connection.set_response_timeout(Duration::from_millis(query_timeout_ms));
    redis::cmd("AUTH")
        .arg(username)
        .arg(password)
        .query_async::<RedisValue>(&mut connection)
        .await
        .map_err(|_| "Could not authenticate with the local Valkey server".to_owned())?;
    Ok(connection)
}

pub async fn query(
    connection: &mut MultiplexedConnection,
    graph: &str,
    compiled: &CompiledQuery,
    timeout_ms: u64,
) -> Result<Vec<GraphValue>, String> {
    let response: RedisValue = redis::cmd("GRAPH.RO_QUERY")
        .arg(graph)
        .arg(&compiled.text)
        .arg("TIMEOUT")
        .arg(timeout_ms)
        .arg("--compact")
        .query_async(connection)
        .await
        .map_err(|error| format!("FalkorDB query failed: {error}"))?;

    let mut outer = match response {
        RedisValue::Array(values) if values.len() >= 2 => values,
        RedisValue::ServerError(error) => return Err(format!("FalkorDB query failed: {error}")),
        other => {
            return Err(format!(
                "Unexpected GRAPH.RO_QUERY response: {}",
                redis_value_kind(&other)
            ));
        }
    };
    let rows = outer.remove(1);
    let RedisValue::Array(rows) = rows else {
        return Err("FalkorDB returned an invalid result table".into());
    };
    if rows.len() > compiled.max_results {
        return Err(format!(
            "Traversal result exceeds the {} result limit",
            compiled.max_results
        ));
    }

    let mut values = Vec::with_capacity(rows.len());
    let mut estimated_bytes = 0usize;
    for row in rows {
        let RedisValue::Array(columns) = row else {
            return Err("FalkorDB returned a malformed row".into());
        };
        let value = parse_row(&columns, compiled.kind)?;
        estimated_bytes = estimated_bytes
            .checked_add(16usize.saturating_add(estimate_size(&value)))
            .ok_or("Traversal result is too large")?;
        if estimated_bytes > MAX_RESPONSE_BYTES {
            return Err("Traversal result exceeds the 16 MiB response limit".into());
        }
        values.push(value);
    }
    Ok(values)
}

fn parse_row(columns: &[RedisValue], kind: ResultKind) -> Result<GraphValue, String> {
    let vertex = |id, label| -> Result<Vertex, String> {
        let (3, RedisValue::Int(id)) = compact(id)? else {
            return Err("FalkorDB returned an invalid element id".into());
        };
        Ok(Vertex {
            id: *id,
            label: compact_string(label)?,
        })
    };
    match (kind, columns) {
        (ResultKind::Scalar, [value]) => parse_scalar(value, None),
        (ResultKind::Property, [value, json]) => {
            let json = compact_string(json)?;
            let exact = serde_json::from_str(&json)
                .map_err(|error| format!("FalkorDB returned invalid property JSON: {error}"))?;
            parse_scalar(value, Some(&exact))
        }
        (ResultKind::Vertex, [id, label]) => Ok(GraphValue::Vertex(vertex(id, label)?)),
        (ResultKind::Edge, [id, label, in_id, in_label, out_id, out_label]) => {
            let edge = vertex(id, label)?;
            Ok(GraphValue::Edge {
                id: edge.id,
                label: edge.label,
                in_vertex: vertex(in_id, in_label)?,
                out_vertex: vertex(out_id, out_label)?,
            })
        }
        _ => Err("FalkorDB returned an unexpected number of columns".into()),
    }
}

fn compact(value: &RedisValue) -> Result<(i64, &RedisValue), String> {
    if let RedisValue::Array(pair) = value {
        if let [RedisValue::Int(tag), payload] = pair.as_slice() {
            return Ok((*tag, payload));
        }
    }
    Err("FalkorDB returned a malformed compact value".into())
}

fn compact_string(value: &RedisValue) -> Result<String, String> {
    match compact(value)? {
        (2, payload) => string_value(payload),
        _ => Err("FalkorDB returned an invalid compact string".into()),
    }
}

fn parse_scalar(value: &RedisValue, exact: Option<&JsonValue>) -> Result<GraphValue, String> {
    match compact(value)? {
        (1, RedisValue::Nil) => Ok(GraphValue::Null),
        (2, payload) => string_value(payload).map(GraphValue::String),
        (3, RedisValue::Int(value)) => Ok(GraphValue::Long(*value)),
        (4, payload) => match string_value(payload)?.as_str() {
            "true" => Ok(GraphValue::Boolean(true)),
            "false" => Ok(GraphValue::Boolean(false)),
            _ => Err("FalkorDB returned an invalid boolean".into()),
        },
        // The compact Double payload is rounded; use the corresponding JSON number.
        (5, _) => exact
            .and_then(JsonValue::as_f64)
            .map(GraphValue::Double)
            .ok_or_else(|| "FalkorDB did not return a finite double".to_owned()),
        (6, RedisValue::Array(values)) => {
            let exact = exact
                .and_then(JsonValue::as_array)
                .filter(|exact| exact.len() == values.len())
                .ok_or("FalkorDB returned inconsistent array values")?;
            values
                .iter()
                .zip(exact)
                .map(|(value, exact)| parse_scalar(value, Some(exact)))
                .collect::<Result<Vec<_>, _>>()
                .map(GraphValue::List)
        }
        (tag, _) => Err(format!("Unsupported FalkorDB compact value type {tag}")),
    }
}

fn string_value(value: &RedisValue) -> Result<String, String> {
    match value {
        RedisValue::BulkString(value) => String::from_utf8(value.clone())
            .map_err(|_| "FalkorDB returned a non-UTF-8 string".into()),
        RedisValue::SimpleString(value) => Ok(value.clone()),
        RedisValue::VerbatimString { text, .. } => Ok(text.clone()),
        _ => Err("FalkorDB returned an invalid string value".into()),
    }
}

fn estimate_size(value: &GraphValue) -> usize {
    match value {
        GraphValue::Null => 3,
        GraphValue::Boolean(_) => 5,
        GraphValue::Int(_) | GraphValue::Float(_) => 10,
        GraphValue::Long(_) | GraphValue::Double(_) => 14,
        GraphValue::String(value) => value.len().saturating_add(8),
        GraphValue::List(values) => values.iter().fold(8usize, |size, value| {
            size.saturating_add(estimate_size(value))
        }),
        GraphValue::Map(values) => values.iter().fold(8usize, |size, (key, value)| {
            size.saturating_add(key.len())
                .saturating_add(8)
                .saturating_add(estimate_size(value))
        }),
        GraphValue::Vertex(vertex) => vertex.label.len().saturating_add(24),
        GraphValue::Edge {
            label,
            in_vertex,
            out_vertex,
            ..
        } => label
            .len()
            .saturating_add(in_vertex.label.len())
            .saturating_add(out_vertex.label.len())
            .saturating_add(56),
    }
}

fn redis_value_kind(value: &RedisValue) -> &'static str {
    match value {
        RedisValue::Nil => "null",
        RedisValue::Int(_) => "integer",
        RedisValue::BulkString(_) => "bulk string",
        RedisValue::Array(_) => "array",
        RedisValue::SimpleString(_) => "string",
        RedisValue::Okay => "OK",
        RedisValue::Map(_) => "map",
        RedisValue::Attribute { .. } => "attribute",
        RedisValue::Set(_) => "set",
        RedisValue::Double(_) => "double",
        RedisValue::Boolean(_) => "boolean",
        RedisValue::VerbatimString { .. } => "verbatim string",
        RedisValue::BigNumber(_) => "big number",
        RedisValue::Push { .. } => "push",
        RedisValue::ServerError(_) => "error",
        _ => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tagged(tag: i64, value: RedisValue) -> RedisValue {
        RedisValue::Array(vec![RedisValue::Int(tag), value])
    }

    fn text(value: &str) -> RedisValue {
        RedisValue::BulkString(value.as_bytes().to_vec())
    }

    #[test]
    fn converts_edge_projection_to_native_edge() {
        let edge = [
            tagged(3, RedisValue::Int(7)),
            tagged(2, text("KNOWS")),
            tagged(3, RedisValue::Int(2)),
            tagged(2, text("Person")),
            tagged(3, RedisValue::Int(1)),
            tagged(2, text("Person")),
        ];
        assert_eq!(
            parse_row(&edge, ResultKind::Edge).unwrap(),
            GraphValue::Edge {
                id: 7,
                label: "KNOWS".into(),
                in_vertex: Vertex {
                    id: 2,
                    label: "Person".into(),
                },
                out_vertex: Vertex {
                    id: 1,
                    label: "Person".into(),
                },
            }
        );
    }

    #[test]
    fn preserves_compact_types_and_exact_nested_doubles() {
        let value = tagged(
            6,
            RedisValue::Array(vec![
                tagged(3, RedisValue::Int(1)),
                tagged(5, text("1")),
                tagged(4, text("true")),
                tagged(2, text("true")),
            ]),
        );
        assert!(parse_scalar(&value, Some(&serde_json::json!([]))).is_err());
        assert_eq!(
            parse_row(
                &[
                    value,
                    tagged(2, text(r#"[1,1.0000000000000002,true,"true"]"#))
                ],
                ResultKind::Property
            )
            .unwrap(),
            GraphValue::List(vec![
                GraphValue::Long(1),
                GraphValue::Double(1.0000000000000002),
                GraphValue::Boolean(true),
                GraphValue::String("true".into()),
            ])
        );
    }
}
