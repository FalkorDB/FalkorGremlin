use gremlin_core::{CompiledQuery, GraphValue, ResultKind, Vertex};
use redis::{aio::MultiplexedConnection, Value as RedisValue};
use std::collections::BTreeMap;

const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

pub async fn authenticate(
    port: u16,
    username: &str,
    password: &str,
) -> Result<MultiplexedConnection, String> {
    let client = redis::Client::open(format!("redis://127.0.0.1:{port}/"))
        .map_err(|error| format!("Invalid Valkey endpoint: {error}"))?;
    let mut connection = client
        .get_multiplexed_async_connection()
        .await
        .map_err(|_| "Could not authenticate with the local Valkey server".to_owned())?;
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
        let RedisValue::Array(mut columns) = row else {
            return Err("FalkorDB returned a malformed row".into());
        };
        let value = if compiled.kind == ResultKind::Edge {
            if columns.len() != 6 {
                return Err("FalkorDB returned an invalid edge projection".into());
            }
            RedisValue::Array(columns)
        } else {
            if columns.len() != 1 {
                return Err("FalkorDB returned an unexpected number of columns".into());
            }
            columns.remove(0)
        };
        let value = parse_value(value, compiled.kind)?;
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

fn parse_value(value: RedisValue, kind: ResultKind) -> Result<GraphValue, String> {
    match kind {
        ResultKind::Scalar => parse_scalar(value),
        ResultKind::Vertex => parse_vertex(value),
        ResultKind::Edge => parse_edge(value),
    }
}

fn parse_vertex(value: RedisValue) -> Result<GraphValue, String> {
    let RedisValue::Array(fields) = value else {
        return Err(format!(
            "FalkorDB did not return a vertex (got {})",
            redis_value_kind(&value)
        ));
    };
    let mut id = None;
    let mut label = None;
    let mut has_properties = false;
    for field in fields {
        let RedisValue::Array(pair) = field else {
            return Err("FalkorDB returned a malformed vertex field".into());
        };
        if pair.len() != 2 {
            return Err("FalkorDB returned a malformed vertex field".into());
        }
        let key = string_value(&pair[0])?;
        match key.as_str() {
            "id" => id = integer(pair.get(1))?,
            "labels" => {
                let RedisValue::Array(labels) = &pair[1] else {
                    return Err("FalkorDB returned invalid vertex labels".into());
                };
                label = labels.first().map(string_value).transpose()?;
            }
            "properties" => {
                if !matches!(pair[1], RedisValue::Array(_)) {
                    return Err("FalkorDB returned invalid vertex properties".into());
                }
                has_properties = true;
            }
            _ => {}
        }
    }
    let id = id.ok_or("FalkorDB vertex has no id")?;
    let label = label.unwrap_or_default();
    if !has_properties {
        return Err("FalkorDB vertex has no properties field".into());
    }
    Ok(GraphValue::Vertex(Vertex { id, label }))
}

fn parse_edge(value: RedisValue) -> Result<GraphValue, String> {
    let RedisValue::Array(fields) = value else {
        return Err("FalkorDB did not return an edge".into());
    };
    if fields.len() != 6 {
        return Err("FalkorDB returned an invalid edge projection".into());
    }
    Ok(GraphValue::Edge {
        id: integer(fields.first())?.ok_or("FalkorDB edge has no id")?,
        label: string_value(&fields[1])?,
        in_vertex: Vertex {
            id: integer(fields.get(2))?.ok_or("FalkorDB edge has no in-vertex id")?,
            label: string_value(&fields[3])?,
        },
        out_vertex: Vertex {
            id: integer(fields.get(4))?.ok_or("FalkorDB edge has no out-vertex id")?,
            label: string_value(&fields[5])?,
        },
    })
}

fn parse_scalar(value: RedisValue) -> Result<GraphValue, String> {
    match value {
        RedisValue::Nil => Ok(GraphValue::Null),
        RedisValue::Int(value) => Ok(GraphValue::Long(value)),
        RedisValue::Double(value) => Ok(GraphValue::Double(value)),
        RedisValue::Boolean(value) => Ok(GraphValue::Boolean(value)),
        RedisValue::BulkString(value) => String::from_utf8(value)
            .map(GraphValue::String)
            .map_err(|_| "FalkorDB returned a non-UTF-8 string".into()),
        RedisValue::SimpleString(value) => Ok(GraphValue::String(value)),
        RedisValue::VerbatimString { text, .. } => Ok(GraphValue::String(text)),
        RedisValue::Array(values) => values
            .into_iter()
            .map(parse_scalar)
            .collect::<Result<Vec<_>, _>>()
            .map(GraphValue::List),
        RedisValue::Map(values) => {
            let mut map = BTreeMap::new();
            for (key, value) in values {
                map.insert(string_value(&key)?, parse_scalar(value)?);
            }
            Ok(GraphValue::Map(map))
        }
        RedisValue::Set(values) => values
            .into_iter()
            .map(parse_scalar)
            .collect::<Result<Vec<_>, _>>()
            .map(GraphValue::List),
        RedisValue::Attribute { data, .. } => parse_scalar(*data),
        RedisValue::ServerError(error) => Err(format!("FalkorDB query failed: {error}")),
        RedisValue::Okay | RedisValue::Push { .. } | RedisValue::BigNumber(_) => {
            Err("FalkorDB returned an unsupported value".into())
        }
        _ => Err("FalkorDB returned an unsupported value".into()),
    }
}

fn integer(value: Option<&RedisValue>) -> Result<Option<i64>, String> {
    match value {
        Some(RedisValue::Int(value)) => Ok(Some(*value)),
        Some(RedisValue::BulkString(value)) => std::str::from_utf8(value)
            .map_err(|_| "FalkorDB returned an invalid integer".to_owned())?
            .parse::<i64>()
            .map(Some)
            .map_err(|_| "FalkorDB returned an invalid integer".into()),
        Some(RedisValue::SimpleString(value)) => value
            .parse::<i64>()
            .map(Some)
            .map_err(|_| "FalkorDB returned an invalid integer".into()),
        Some(_) | None => Ok(None),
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

    #[test]
    fn maps_multi_label_node_to_one_gremlin_label() {
        let node = RedisValue::Array(vec![
            RedisValue::Array(vec![
                RedisValue::BulkString(b"id".to_vec()),
                RedisValue::Int(12),
            ]),
            RedisValue::Array(vec![
                RedisValue::BulkString(b"labels".to_vec()),
                RedisValue::Array(vec![
                    RedisValue::BulkString(b"Person".to_vec()),
                    RedisValue::BulkString(b"Employee".to_vec()),
                ]),
            ]),
            RedisValue::Array(vec![
                RedisValue::BulkString(b"properties".to_vec()),
                RedisValue::Array(vec![]),
            ]),
        ]);
        assert_eq!(
            parse_vertex(node).unwrap(),
            GraphValue::Vertex(Vertex {
                id: 12,
                label: "Person".into()
            })
        );
    }

    #[test]
    fn converts_edge_projection_to_native_edge() {
        let edge = RedisValue::Array(vec![
            RedisValue::Int(7),
            RedisValue::BulkString(b"KNOWS".to_vec()),
            RedisValue::Int(2),
            RedisValue::BulkString(b"Person".to_vec()),
            RedisValue::Int(1),
            RedisValue::BulkString(b"Person".to_vec()),
        ]);
        assert_eq!(
            parse_edge(edge).unwrap(),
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
    fn preserves_list_properties_even_when_the_first_value_looks_like_an_element_tag() {
        let value = RedisValue::Array(vec![RedisValue::Int(1), RedisValue::Int(2)]);
        assert_eq!(
            parse_scalar(value).unwrap(),
            GraphValue::List(vec![GraphValue::Long(1), GraphValue::Long(2)])
        );
    }
}
