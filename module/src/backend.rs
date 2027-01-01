use crate::resp::{RespReply, MAX_RESPONSE_BYTES};
use crate::valkey::{BackendConnection, CommandError};
use gremlin_core::result_tag;
use gremlin_core::{
    CompiledQuery, Direction, GraphValue, Output, Reduce, ResultKind, Token, Vertex, FAILURE,
};
use redis::Value as RedisValue;
use serde_json::Value as JsonValue;
use std::time::Duration;
use tokio::time::timeout;

#[derive(Debug)]
pub enum QueryError {
    TimedOut(String),
    Failed(String),
    /// FalkorDB has made all changes of a write, but its result is incomplete or unreadable.
    Applied(String),
}

/// Runs a query. The timeout ends with the reply of FalkorDB: after that the outcome of a write is known,
/// and converting the reply takes little time.
pub async fn query(
    connection: &mut BackendConnection,
    graph: &str,
    compiled: &CompiledQuery,
    timeout_ms: u64,
) -> Result<Vec<GraphValue>, QueryError> {
    let command: &[u8] = if compiled.is_write {
        b"GRAPH.QUERY"
    } else {
        b"GRAPH.RO_QUERY"
    };
    let query_timeout = timeout_ms.to_string();
    let arguments = [
        command,
        graph.as_bytes(),
        compiled.text.as_bytes(),
        b"TIMEOUT",
        query_timeout.as_bytes(),
        b"--compact",
    ];
    let response = connection.command(graph, &arguments);
    let Ok(response) = timeout(Duration::from_millis(timeout_ms), response).await else {
        return Err(QueryError::TimedOut(
            if compiled.is_write {
                "Traversal timed out; the write may have been applied"
            } else {
                "Traversal exceeded its timeout"
            }
            .into(),
        ));
    };
    let (response, large) = match response {
        Ok((RespReply::Value(response), large)) => (response, large),
        // Only reads fail this way, because a write creates the graph.
        Ok((RespReply::Rejected(error), _))
            if error
                .to_string()
                .contains("Invalid graph operation on empty key") =>
        {
            return Err(QueryError::Failed(format!(
                "Graph '{graph}' does not exist"
            )));
        }
        Ok((RespReply::Rejected(error), _)) => {
            if let Some((_, message)) = error.as_str().split_once(FAILURE) {
                return Err(QueryError::Failed(message.to_owned()));
            }
            let message = format!("FalkorDB query failed: Valkey command failed: {error}");
            return Err(match error.as_str() {
                "Query timed out" | "ERR Query timed out" => {
                    QueryError::TimedOut(unknown_outcome(compiled, message))
                }
                _ => QueryError::Failed(message),
            });
        }
        Err(CommandError::NotSent(error)) => return Err(QueryError::Failed(error)),
        Err(CommandError::NoReply(error)) => {
            let message = format!("FalkorDB query failed: {error}");
            return Err(QueryError::Failed(unknown_outcome(compiled, message)));
        }
    };

    let result = parse_query_response(response, compiled).await;
    drop(large);
    result.map_err(|error| result_error(compiled, error))
}

/// An error that does not tell whether FalkorDB has completed the query.
fn unknown_outcome(compiled: &CompiledQuery, mut error: String) -> String {
    if compiled.is_write {
        error.push_str("; the write may have been applied");
    }
    error
}

/// An error in the result of a query that FalkorDB has completed.
pub fn result_error(compiled: &CompiledQuery, error: String) -> QueryError {
    if compiled.is_write {
        QueryError::Applied(format!(
            "The write was applied, but its result could not be returned: {error}"
        ))
    } else {
        QueryError::Failed(error)
    }
}

async fn parse_query_response(
    response: RedisValue,
    compiled: &CompiledQuery,
) -> Result<Vec<GraphValue>, String> {
    let mut outer = match response {
        // Without RETURN the reply holds only statistics; otherwise the rows are discarded.
        RedisValue::Array(values) if compiled.kind == ResultKind::Empty && !values.is_empty() => {
            return Ok(Vec::new());
        }
        RedisValue::Array(values) if values.len() >= 2 => values,
        other => {
            return Err(format!(
                "Unexpected FalkorDB query response: {}",
                redis_value_kind(&other)
            ));
        }
    };
    let rows = outer.remove(1);
    let RedisValue::Array(mut rows) = rows else {
        return Err("FalkorDB returned an invalid result table".into());
    };
    if compiled.has_end_marker && !rows.pop().is_some_and(|row| is_end_marker(&row)) {
        return Err(
            "FalkorDB truncated the result at its RESULTSET_SIZE; raise it above max-results or request fewer results"
                .into(),
        );
    }
    if compiled.has_total {
        check_totals(&mut rows)?;
    }
    // A write is already applied, so rejecting its rows would misreport it as failed.
    if !compiled.is_write && rows.len() > compiled.max_results {
        return Err(format!(
            "Traversal result exceeds the {} result limit",
            compiled.max_results
        ));
    }
    if let ResultKind::Reduce(reduce) = compiled.kind {
        let [RedisValue::Array(columns)] = rows.as_slice() else {
            return Err("FalkorDB returned an invalid number of rows".into());
        };
        let value = reduced(reduce, columns)?.filter(|_| compiled.output == Output::Rows);
        return Ok(value.into_iter().collect());
    }
    let mut values = parse_rows(rows, compiled).await?;
    if compiled.kind == ResultKind::Entry {
        let entries = values
            .into_iter()
            .map(|entry| match entry {
                GraphValue::List(entry) => <[GraphValue; 2]>::try_from(entry)
                    .map(|[key, value]| (key, value))
                    .map_err(|_| "FalkorDB returned an invalid map entry".to_owned()),
                _ => Err("FalkorDB returned an invalid map entry".to_owned()),
            })
            .collect::<Result<Vec<_>, _>>()?;
        if compiled.output == Output::Map {
            return Ok(vec![GraphValue::Map(entries)]);
        }
        // GraphBinary has no type for a single entry, so TinkerPop sends it as a map as well.
        values = entries
            .into_iter()
            .map(|entry| GraphValue::Map(vec![entry]))
            .collect();
    }
    Ok(match compiled.output {
        Output::Rows => values,
        Output::List => vec![GraphValue::List(values)],
        Output::Set => vec![GraphValue::Set(values)],
        Output::Map => return Err("FalkorDB returned an invalid group".into()),
        Output::Nothing => Vec::new(),
    })
}

/// Finishes `sum()`, `min()`, `max()`, or `mean()`. Without values, there is no result.
fn reduced(reduce: Reduce, columns: &[RedisValue]) -> Result<Option<GraphValue>, String> {
    let invalid = || "FalkorDB returned an invalid aggregate".to_owned();
    let [types, count, rest @ ..] = columns else {
        return Err(invalid());
    };
    let (6, RedisValue::Array(types)) = compact(types)? else {
        return Err(invalid());
    };
    let types = types
        .iter()
        .map(compact_string)
        .collect::<Result<Vec<_>, _>>()?;
    let (3, RedisValue::Int(count)) = compact(count)? else {
        return Err(invalid());
    };
    let count = *count;
    if count == 0 {
        return Ok(None);
    }
    let floats = types.iter().any(|name| name == "Float");
    let numbers = types
        .iter()
        .all(|name| name == "Integer" || name == "Float");
    match (reduce, rest) {
        (Reduce::Min | Reduce::Max, [value, json]) => {
            let one_type =
                matches!(types.as_slice(), [name] if name == "String" || name == "Boolean");
            if !numbers && !one_type {
                return Err(
                    "min() and max() require values that are all numbers, all strings, or all booleans"
                        .into(),
                );
            }
            Ok(Some(match exact_value(value, json)? {
                // As in Gremlin, one double makes all numbers doubles.
                GraphValue::Long(value) if floats => GraphValue::Double(value as f64),
                value => value,
            }))
        }
        (Reduce::Sum | Reduce::Mean, [doubles, digits @ ..]) if digits.len() == 3 => {
            if !numbers {
                return Err("sum() and mean() require numbers".into());
            }
            let too_large = || "The sum of the values is too large".to_owned();
            let number = |value| compact_string(value)?.parse::<f64>().map_err(|_| invalid());
            // Doubles add 2^31 digits below 2^22 exactly.
            if count >= 1 << 31 {
                return Err("sum() and mean() have too many values".into());
            }
            let mut whole = 0_i128;
            for digit in digits {
                whole = (whole << 22) + number(digit)? as i128;
            }
            let sum = if floats {
                GraphValue::Double(whole as f64 + number(doubles)?)
            } else {
                GraphValue::Long(i64::try_from(whole).map_err(|_| too_large())?)
            };
            Ok(Some(match (reduce, sum) {
                (Reduce::Mean, GraphValue::Long(sum)) => {
                    GraphValue::Double(sum as f64 / count as f64)
                }
                (Reduce::Mean, GraphValue::Double(sum)) => GraphValue::Double(sum / count as f64),
                (_, sum) => sum,
            }))
        }
        _ => Err(invalid()),
    }
}

/// The estimated size of the values that are converted before other tasks can run.
const BYTES_BETWEEN_YIELDS: usize = 32 * 1024;

async fn parse_rows(
    rows: Vec<RedisValue>,
    compiled: &CompiledQuery,
) -> Result<Vec<GraphValue>, String> {
    let mut values = Vec::with_capacity(rows.len());
    let mut estimated_bytes = 0usize;
    let mut next_yield = BYTES_BETWEEN_YIELDS;
    // Elements of all lists that fold() has made, including the one around all results.
    let mut folded = if matches!(compiled.output, Output::List | Output::Set) {
        rows.len()
    } else {
        0
    };
    for row in rows {
        let RedisValue::Array(columns) = row else {
            return Err("FalkorDB returned a malformed row".into());
        };
        let value = parse_row(&columns, compiled.kind, &mut folded)?;
        if !compiled.is_write && folded > compiled.max_results {
            return Err(format!(
                "Lists in the traversal result exceed the {} result limit",
                compiled.max_results
            ));
        }
        estimated_bytes = estimated_bytes
            .checked_add(16usize.saturating_add(estimate_size(&value)))
            .ok_or("Traversal result is too large")?;
        if estimated_bytes > MAX_RESPONSE_BYTES {
            return Err("Traversal result exceeds the 16 MiB response limit".into());
        }
        values.push(value);
        if estimated_bytes >= next_yield {
            next_yield = estimated_bytes + BYTES_BETWEEN_YIELDS;
            tokio::task::yield_now().await;
        }
    }
    Ok(values)
}

fn parse_row(
    columns: &[RedisValue],
    kind: ResultKind,
    folded: &mut usize,
) -> Result<GraphValue, String> {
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
        (ResultKind::Property, [value, json]) => exact_value(value, json),
        (ResultKind::ValueMap { edge }, [value, json]) => {
            property_map(exact_value(value, json)?, !edge, Vec::new())
        }
        (ResultKind::Properties { edge }, [value, json]) => {
            let GraphValue::List(columns) = exact_value(value, json)? else {
                return Err("FalkorDB returned an invalid property".into());
            };
            let Ok([GraphValue::Long(owner), GraphValue::String(key), value]) =
                <[GraphValue; 3]>::try_from(columns)
            else {
                return Err("FalkorDB returned an invalid property".into());
            };
            let value = Box::new(value);
            Ok(if edge {
                GraphValue::Property { key, value }
            } else {
                // FalkorDB properties have no IDs, but Gremlin compares vertex properties by ID.
                GraphValue::VertexProperty {
                    id: format!("{owner}:{key}"),
                    key,
                    value,
                }
            })
        }
        (ResultKind::ElementMap { edge }, [value, json]) => {
            element_map(exact_value(value, json)?, edge)
        }
        (ResultKind::Select, [value, json]) => pairs(exact_value(value, json)?)?
            .into_iter()
            .filter(|(_, object)| *object != GraphValue::Null)
            .map(|(label, object)| Ok((label, tagged_object(object, folded)?)))
            .collect::<Result<Vec<_>, String>>()
            .map(GraphValue::Map),
        (ResultKind::Entry, [value, json]) => {
            let GraphValue::List(entry) = exact_value(value, json)? else {
                return Err("FalkorDB returned an invalid map entry".into());
            };
            entry
                .into_iter()
                .map(|object| tagged_object(object, folded))
                .collect::<Result<_, _>>()
                .map(GraphValue::List)
        }
        (ResultKind::Object, [value, json]) => tagged_object(exact_value(value, json)?, folded),
        (ResultKind::Path, [value, json]) => pairs(exact_value(value, json)?)?
            .into_iter()
            .map(|(labels, object)| {
                let GraphValue::List(labels) = labels else {
                    return Err("FalkorDB returned invalid path labels".to_owned());
                };
                let labels = labels
                    .into_iter()
                    .map(|label| match label {
                        GraphValue::String(label) => Ok(label),
                        _ => Err("FalkorDB returned invalid path labels".to_owned()),
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                Ok((labels, tagged_object(object, folded)?))
            })
            .collect::<Result<Vec<_>, String>>()
            .map(GraphValue::Path),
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

fn exact_value(value: &RedisValue, json: &RedisValue) -> Result<GraphValue, String> {
    let json = compact_string(json)?;
    let exact = serde_json::from_str(&json)
        .map_err(|error| format!("FalkorDB returned invalid property JSON: {error}"))?;
    parse_scalar(value, Some(&exact))
}

fn pairs(value: GraphValue) -> Result<Vec<(GraphValue, GraphValue)>, String> {
    let invalid = || "FalkorDB returned invalid pairs".to_owned();
    let GraphValue::List(values) = value else {
        return Err(invalid());
    };
    values
        .into_iter()
        .map(|pair| match pair {
            GraphValue::List(pair) => <[GraphValue; 2]>::try_from(pair)
                .map(|[first, second]| (first, second))
                .map_err(|_| invalid()),
            _ => Err(invalid()),
        })
        .collect()
}

/// Converts the compiler's tagged arrays into Gremlin objects.
fn tagged_object(value: GraphValue, folded: &mut usize) -> Result<GraphValue, String> {
    use GraphValue::{List, Long, Set, String as Text};
    let invalid = || "FalkorDB returned an invalid object".to_owned();
    let List(columns) = value else {
        return Err(invalid());
    };
    let mut columns = columns.into_iter();
    let tag = columns.next();
    let vertex = |columns: &mut std::vec::IntoIter<GraphValue>| {
        let (Some(Long(id)), Some(Text(label))) = (columns.next(), columns.next()) else {
            return Err(invalid());
        };
        Ok(Vertex { id, label })
    };
    match (tag, columns.len()) {
        (Some(Long(result_tag::VERTEX)), 2) => vertex(&mut columns).map(GraphValue::Vertex),
        (Some(Long(result_tag::EDGE)), 6) => {
            let Vertex { id, label } = vertex(&mut columns)?;
            Ok(GraphValue::Edge {
                id,
                label,
                in_vertex: vertex(&mut columns)?,
                out_vertex: vertex(&mut columns)?,
            })
        }
        (Some(Long(result_tag::VALUE)), 1) => columns.next().ok_or_else(invalid),
        (Some(Long(tag @ (result_tag::VALUE_MAP | result_tag::ELEMENT_MAP))), 2) => {
            let edge = match columns.next() {
                Some(Long(edge @ (0 | 1))) => edge == 1,
                _ => return Err(invalid()),
            };
            let map = columns.next().ok_or_else(invalid)?;
            if tag == result_tag::VALUE_MAP {
                property_map(map, !edge, Vec::new())
            } else {
                element_map(map, edge)
            }
        }
        (Some(Long(tag @ (result_tag::LIST | result_tag::SET))), 1) => {
            let Some(List(objects)) = columns.next() else {
                return Err(invalid());
            };
            *folded += objects.len();
            objects
                .into_iter()
                .map(|object| tagged_object(object, folded))
                .collect::<Result<_, _>>()
                .map(if tag == result_tag::LIST { List } else { Set })
        }
        _ => Err(invalid()),
    }
}

/// Converts `[[key, value], ...]` property pairs into a Gremlin map appended to `entries`.
fn property_map(
    pairs: GraphValue,
    wrap_values: bool,
    mut entries: Vec<(GraphValue, GraphValue)>,
) -> Result<GraphValue, String> {
    let GraphValue::List(pairs) = pairs else {
        return Err("FalkorDB returned invalid property pairs".into());
    };
    for pair in pairs {
        let GraphValue::List(pair) = pair else {
            return Err("FalkorDB returned an invalid property pair".into());
        };
        let Ok([key @ GraphValue::String(_), value]) = <[GraphValue; 2]>::try_from(pair) else {
            return Err("FalkorDB returned an invalid property pair".into());
        };
        // Gremlin represents vertex properties in valueMap() as lists of values.
        let value = if wrap_values {
            GraphValue::List(vec![value])
        } else {
            value
        };
        entries.push((key, value));
    }
    Ok(GraphValue::Map(entries))
}

fn element_reference(id: GraphValue, label: GraphValue) -> Result<GraphValue, String> {
    match (&id, &label) {
        (GraphValue::Long(_), GraphValue::String(_)) => Ok(GraphValue::Map(vec![
            (GraphValue::Token(Token::Id), id),
            (GraphValue::Token(Token::Label), label),
        ])),
        _ => Err("FalkorDB returned an invalid element id or label".into()),
    }
}

fn element_map(value: GraphValue, edge: bool) -> Result<GraphValue, String> {
    let GraphValue::List(columns) = value else {
        return Err("FalkorDB returned an invalid element map".into());
    };
    let mut columns = columns.into_iter();
    let expected = if edge { 7 } else { 3 };
    if columns.len() != expected {
        return Err("FalkorDB returned an invalid element map".into());
    }
    let mut next = || columns.next().expect("length checked");
    let GraphValue::Map(mut entries) = element_reference(next(), next())? else {
        unreachable!("element references are maps");
    };
    let pairs = next();
    if edge {
        let in_vertex = element_reference(next(), next())?;
        let out_vertex = element_reference(next(), next())?;
        entries.push((GraphValue::Direction(Direction::In), in_vertex));
        entries.push((GraphValue::Direction(Direction::Out), out_vertex));
    }
    property_map(pairs, false, entries)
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

/// Removes the end marker and the last column, and checks that no row is missing.
fn check_totals(rows: &mut Vec<RedisValue>) -> Result<(), String> {
    match rows.last() {
        // Only RESULTSET_SIZE 0 removes the marker of an empty result.
        None => return Err("FalkorDB truncated it at its RESULTSET_SIZE to no elements".into()),
        // Without the marker, the rows can still be complete. Their totals tell.
        Some(row) if is_end_marker(row) => drop(rows.pop()),
        Some(_) => {}
    }
    let returned = rows.len();
    for row in rows.iter_mut() {
        let total = match row {
            RedisValue::Array(columns) => columns.pop(),
            _ => None,
        };
        let Some((3, RedisValue::Int(total))) = total.as_ref().map(compact).transpose()? else {
            return Err("FalkorDB returned an invalid number of results".into());
        };
        if usize::try_from(*total) != Ok(returned) {
            return Err(format!(
                "FalkorDB truncated it at its RESULTSET_SIZE to {returned} of {total} elements"
            ));
        }
    }
    Ok(())
}

fn is_end_marker(row: &RedisValue) -> bool {
    matches!(row, RedisValue::Array(columns) if !columns.is_empty()
        && columns.iter().all(|column| matches!(compact(column), Ok((1, RedisValue::Nil)))))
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
        // The compact Double payload is rounded; use the corresponding JSON number. JSON has null for
        // infinity, which only the payload tells.
        (5, payload) => exact
            .and_then(|exact| match exact {
                JsonValue::Null => match string_value(payload).ok()?.as_str() {
                    "inf" => Some(f64::INFINITY),
                    "-inf" => Some(f64::NEG_INFINITY),
                    _ => None,
                },
                exact => exact.as_f64(),
            })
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
        GraphValue::List(values) | GraphValue::Set(values) => {
            values.iter().fold(8usize, |size, value| {
                size.saturating_add(estimate_size(value))
            })
        }
        GraphValue::Map(values) => values.iter().fold(8usize, |size, (key, value)| {
            size.saturating_add(estimate_size(key))
                .saturating_add(estimate_size(value))
        }),
        GraphValue::Path(steps) => steps.iter().fold(24usize, |size, (labels, object)| {
            labels
                .iter()
                .fold(size.saturating_add(8), |size, label| {
                    size.saturating_add(label.len()).saturating_add(8)
                })
                .saturating_add(estimate_size(object))
        }),
        GraphValue::VertexProperty { id, key, value } => id
            .len()
            .saturating_add(key.len())
            .saturating_add(estimate_size(value))
            .saturating_add(28),
        GraphValue::Property { key, value } => key
            .len()
            .saturating_add(estimate_size(value))
            .saturating_add(8),
        GraphValue::Token(_) | GraphValue::Direction(_) => 16,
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
    use crate::resp::RespDecoder;
    use crate::valkey::tests::any_password;
    use crate::valkey::Valkey;
    use std::future::Future;
    use std::sync::Arc;
    use tokio::io::{AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    fn parse_query_response(
        response: RedisValue,
        compiled: &CompiledQuery,
    ) -> Result<Vec<GraphValue>, String> {
        at_once(super::parse_query_response(response, compiled))
    }

    fn parse_rows(
        rows: Vec<RedisValue>,
        compiled: &CompiledQuery,
    ) -> Result<Vec<GraphValue>, String> {
        at_once(super::parse_rows(rows, compiled))
    }

    fn at_once<T>(conversion: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(conversion)
    }

    #[tokio::test]
    async fn lets_other_tasks_run_while_a_large_reply_is_converted() {
        let rows = |count: i64| {
            let rows = (0..count).map(|n| RedisValue::Array(vec![tagged(3, RedisValue::Int(n))]));
            RedisValue::Array(vec![
                RedisValue::Array(vec![]),
                RedisValue::Array(rows.collect()),
                RedisValue::Array(vec![]),
            ])
        };
        let compiled = CompiledQuery {
            text: String::new(),
            kind: ResultKind::Scalar,
            max_results: 50_000,
            is_write: false,
            drops_all: false,
            has_end_marker: false,
            has_total: false,
            output: Output::Rows,
        };
        for (count, large) in [(1, false), (50_000, true)] {
            let mut conversion =
                std::pin::pin!(super::parse_query_response(rows(count), &compiled));
            let mut polls = 0;
            let values = std::future::poll_fn(|context| {
                polls += 1;
                conversion.as_mut().poll(context)
            })
            .await
            .unwrap();
            assert_eq!(values.len() as i64, count);
            assert_eq!(values.last(), Some(&GraphValue::Long(count - 1)));
            assert_eq!(polls >= 10, large, "{polls}");
        }
    }

    #[tokio::test]
    async fn times_out_without_a_reply() {
        let compiled_query = |is_write| CompiledQuery {
            text: "RETURN 1".into(),
            kind: ResultKind::Scalar,
            max_results: 100_000,
            is_write,
            drops_all: false,
            has_end_marker: false,
            has_total: false,
            output: Output::Rows,
        };
        let count = 50_000;
        let reply = format!(
            "*3\r\n*0\r\n*{count}\r\n{}*0\r\n",
            "*1\r\n*2\r\n:3\r\n:7\r\n".repeat(count)
        );
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            // The first connection gets a reply, the later ones none.
            let mut open = Vec::new();
            for reply in [reply.as_bytes(), b"", b""] {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                for reply in [b"+OK\r\n", reply] {
                    RespDecoder::new(&mut socket, 1024).decode().await.unwrap();
                    socket.write_all(reply).await.unwrap();
                }
                open.push(socket);
            }
            std::future::pending::<()>().await;
        });
        let valkey = Arc::new(Valkey {
            port,
            tls: None,
            cluster_plaintext: false,
        });
        for (is_write, timeout_ms, expected) in [
            (true, 5_000, None),
            (
                true,
                50,
                Some("Traversal timed out; the write may have been applied"),
            ),
            (false, 50, Some("Traversal exceeded its timeout")),
        ] {
            let mut connection =
                BackendConnection::log_in(valkey.clone(), "user".into(), any_password())
                    .await
                    .unwrap();
            let compiled = compiled_query(is_write);
            match query(&mut connection, "test", &compiled, timeout_ms).await {
                Ok(values) => assert_eq!((values.len(), expected), (count, None)),
                Err(QueryError::TimedOut(message)) => assert_eq!(Some(&*message), expected),
                Err(error) => panic!("{error:?}"),
            }
        }
    }

    #[tokio::test]
    async fn distinguishes_lost_write_replies_from_server_rejections() {
        for (is_write, reply, uncertain, applied, reusable) in [
            (true, &b"*3\r\n"[..], true, false, false),
            (true, &b"-NOPERM"[..], true, false, false),
            (true, &b"-NOPERM denied\r\n"[..], false, false, true),
            (true, &b"*2\r\n*0\r\n*1\r\n:0\r\n"[..], false, true, true),
            (false, &b"*2\r\n*0\r\n*1\r\n:0\r\n"[..], false, false, true),
            (false, &b"*3\r\n"[..], false, false, false),
            (false, &b"-ERR Query timed out\r\n"[..], false, false, true),
            (true, &b"-ERR Query timed out\r\n"[..], true, false, true),
        ] {
            let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = tokio::spawn(async move {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                for reply in [b"+OK\r\n", reply] {
                    let command = RespDecoder::new(&mut socket, 1024).decode().await.unwrap();
                    assert!(matches!(command, RespReply::Value(RedisValue::Array(_))));
                    socket.write_all(reply).await.unwrap();
                }
            });
            let valkey = Valkey {
                port,
                tls: None,
                cluster_plaintext: false,
            };
            let mut connection =
                BackendConnection::log_in(Arc::new(valkey), "user".into(), any_password())
                    .await
                    .unwrap();
            let compiled = CompiledQuery {
                text: "RETURN 1".into(),
                kind: ResultKind::Scalar,
                max_results: 1,
                is_write,
                drops_all: false,
                has_end_marker: false,
                has_total: false,
                output: Output::Rows,
            };
            let error = query(&mut connection, "test", &compiled, 1000)
                .await
                .unwrap_err();
            server.await.unwrap();
            assert_eq!(
                matches!(error, QueryError::TimedOut(_)),
                reply == b"-ERR Query timed out\r\n"
            );
            assert_eq!(matches!(error, QueryError::Applied(_)), applied);
            let error = match error {
                QueryError::TimedOut(message)
                | QueryError::Failed(message)
                | QueryError::Applied(message) => message,
            };
            assert_eq!(
                error.contains("the write may have been applied"),
                uncertain,
                "{error}"
            );
            assert_eq!(connection.is_open(), reusable);
            if reply == b"-NOPERM denied\r\n" {
                assert!(error.contains("NOPERM denied"), "{error}");
            }
        }
    }
    use std::io::Cursor;

    #[test]
    fn empty_results_accept_statistics_only_and_discarded_rows() {
        let mut compiled = CompiledQuery {
            text: String::new(),
            kind: ResultKind::Empty,
            max_results: 1,
            is_write: true,
            drops_all: false,
            has_end_marker: false,
            has_total: false,
            output: Output::Rows,
        };
        let statistics = || RedisValue::Array(vec![text("Nodes deleted: 1")]);
        let rows = RedisValue::Array(vec![RedisValue::Int(1); 3]);
        let table = RedisValue::Array(vec![RedisValue::Array(vec![]), rows, statistics()]);
        for reply in [RedisValue::Array(vec![statistics()]), table] {
            assert_eq!(parse_query_response(reply, &compiled).unwrap(), vec![]);
        }
        for reply in [RedisValue::Array(vec![]), RedisValue::Nil] {
            assert!(parse_query_response(reply, &compiled).is_err());
        }
        compiled.kind = ResultKind::Scalar;
        assert!(parse_query_response(RedisValue::Array(vec![statistics()]), &compiled).is_err());
    }

    #[test]
    fn group_limits_keys_and_all_values_separately() {
        // Each entry has the key and a list with that many values.
        let respond = |sizes: &[usize]| {
            let mut rows = Vec::new();
            for (key, size) in sizes.iter().enumerate() {
                let number = |value: usize| {
                    list(vec![
                        tagged(3, RedisValue::Int(2)),
                        tagged(3, RedisValue::Int(value as i64)),
                    ])
                };
                let values = list((0..*size).map(number).collect());
                let object = list(vec![tagged(3, RedisValue::Int(3)), values]);
                let values = (0..*size).map(|value| format!("[2,{value}]"));
                let json = format!("[[2,{key}],[3,[{}]]]", values.collect::<Vec<_>>().join(","));
                rows.push(RedisValue::Array(vec![
                    list(vec![number(key), object]),
                    tagged(2, text(&json)),
                ]));
            }
            let compiled = CompiledQuery {
                text: String::new(),
                kind: ResultKind::Entry,
                max_results: 4,
                is_write: false,
                drops_all: false,
                has_end_marker: false,
                has_total: false,
                output: Output::Map,
            };
            let response = RedisValue::Array(vec![
                RedisValue::Array(vec![]),
                RedisValue::Array(rows),
                RedisValue::Array(vec![]),
            ]);
            parse_query_response(response, &compiled)
        };
        for sizes in [&[4][..], &[2, 2], &[1, 1, 1, 1], &[0, 4, 0, 0]] {
            let values = respond(sizes).unwrap();
            let [GraphValue::Map(entries)] = values.as_slice() else {
                panic!("expected one map");
            };
            assert_eq!(entries.len(), sizes.len());
        }
        for sizes in [&[5][..], &[2, 3], &[2, 1, 2], &[0, 0, 0, 0, 0]] {
            let error = respond(sizes).unwrap_err();
            assert!(error.contains("4 result limit"), "{sizes:?}: {error}");
        }
    }

    #[test]
    fn result_limit_covers_all_folded_lists() {
        let vertex = |id| {
            let id = RedisValue::Int(id);
            list(vec![
                tagged(3, RedisValue::Int(0)),
                tagged(3, id),
                tagged(2, text("A")),
            ])
        };
        let folded = list(vec![vertex(1), vertex(2)]);
        let object = list(vec![tagged(3, RedisValue::Int(3)), folded]);
        let row = || {
            let json = r#"[["a",[3,[[0,1,"A"],[0,2,"A"]]]],["b",null]]"#;
            let missing = list(vec![tagged(2, text("b")), tagged(1, RedisValue::Nil)]);
            let pairs = list(vec![
                list(vec![tagged(2, text("a")), object.clone()]),
                missing,
            ]);
            RedisValue::Array(vec![pairs, tagged(2, text(json))])
        };
        let mut compiled = CompiledQuery {
            text: String::new(),
            kind: ResultKind::Select,
            max_results: 4,
            is_write: false,
            drops_all: false,
            has_end_marker: false,
            has_total: false,
            output: Output::Rows,
        };
        let values = parse_rows(vec![row(), row()], &compiled).unwrap();
        // A key without an object is left out.
        let GraphValue::Map(entries) = &values[0] else {
            panic!("expected a map");
        };
        assert!(matches!(entries.as_slice(), [(_, GraphValue::List(list))] if list.len() == 2));
        compiled.max_results = 3;
        assert!(parse_rows(vec![row(), row()], &compiled)
            .unwrap_err()
            .contains("3 result limit"));
        // A final fold() adds a list of two rows to the four elements.
        compiled.max_results = 5;
        assert!(parse_rows(vec![row(), row()], &compiled).is_ok());
        compiled.output = Output::List;
        assert!(parse_rows(vec![row(), row()], &compiled).is_err());
    }

    #[test]
    fn decodes_nested_tagged_collections_and_counts_their_members() {
        use GraphValue::{Double, List, Long, Set};
        let nested = List(vec![
            Long(result_tag::LIST),
            List(vec![List(vec![
                Long(result_tag::SET),
                List(vec![
                    List(vec![Long(result_tag::VALUE), Long(9_007_199_254_740_993)]),
                    List(vec![Long(result_tag::VALUE), Double(1.5)]),
                ]),
            ])]),
        ]);
        let mut folded = 0;
        assert_eq!(
            tagged_object(nested, &mut folded).unwrap(),
            List(vec![Set(vec![Long(9_007_199_254_740_993), Double(1.5)])])
        );
        assert_eq!(folded, 3);
        use GraphValue::String as Text;
        let pairs = || List(vec![List(vec![Text("k".into()), Long(1)])]);
        for (edge, value) in [(0, List(vec![Long(1)])), (1, Long(1))] {
            let map = List(vec![Long(result_tag::VALUE_MAP), Long(edge), pairs()]);
            assert_eq!(
                tagged_object(map, &mut folded).unwrap(),
                GraphValue::Map(vec![(Text("k".into()), value)])
            );
        }
        let columns = List(vec![Long(7), Text("L".into()), pairs()]);
        let map = List(vec![Long(result_tag::ELEMENT_MAP), Long(0), columns]);
        assert_eq!(
            tagged_object(map, &mut folded).unwrap(),
            GraphValue::Map(vec![
                (GraphValue::Token(Token::Id), Long(7)),
                (GraphValue::Token(Token::Label), Text("L".into())),
                (Text("k".into()), Long(1)),
            ])
        );
        let invalid_edge = List(vec![Long(result_tag::VALUE_MAP), Long(2), pairs()]);
        assert!(tagged_object(invalid_edge, &mut folded).is_err());
        let malformed = List(vec![Long(result_tag::SET), List(vec![Long(1)])]);
        assert_eq!(
            tagged_object(malformed, &mut folded).unwrap_err(),
            "FalkorDB returned an invalid object"
        );
    }

    #[test]
    fn result_limit_does_not_fail_applied_writes() {
        let mut compiled = CompiledQuery {
            text: String::new(),
            kind: ResultKind::Scalar,
            max_results: 1,
            is_write: true,
            drops_all: false,
            has_end_marker: false,
            has_total: false,
            output: Output::Rows,
        };
        let row = || RedisValue::Array(vec![tagged(3, RedisValue::Int(1))]);
        let reply = || {
            RedisValue::Array(vec![
                RedisValue::Array(vec![]),
                RedisValue::Array(vec![row(), row()]),
                RedisValue::Array(vec![]),
            ])
        };
        assert_eq!(parse_query_response(reply(), &compiled).unwrap().len(), 2);
        compiled.is_write = false;
        assert!(parse_query_response(reply(), &compiled)
            .unwrap_err()
            .contains("result limit"));
    }

    #[test]
    fn missing_end_marker_reports_truncation() {
        let compiled = CompiledQuery {
            text: String::new(),
            kind: ResultKind::Scalar,
            max_results: 2,
            is_write: false,
            drops_all: false,
            has_end_marker: true,
            has_total: false,
            output: Output::Rows,
        };
        let row = || RedisValue::Array(vec![tagged(3, RedisValue::Int(1))]);
        let marker = || RedisValue::Array(vec![tagged(1, RedisValue::Nil)]);
        let parse = |rows: Vec<RedisValue>| {
            let reply = vec![
                RedisValue::Array(vec![]),
                RedisValue::Array(rows),
                RedisValue::Array(vec![]),
            ];
            parse_query_response(RedisValue::Array(reply), &compiled)
        };
        assert_eq!(parse(vec![marker()]).unwrap(), vec![]);
        assert_eq!(parse(vec![row(), row(), marker()]).unwrap().len(), 2);
        for truncated in [vec![], vec![row()], vec![row(), row()]] {
            assert!(parse(truncated).unwrap_err().contains("RESULTSET_SIZE"));
        }
        assert!(parse(vec![row(), row(), row(), marker()])
            .unwrap_err()
            .contains("result limit"));
    }

    #[test]
    fn a_write_with_missing_rows_is_reported_and_others_are_not_limited() {
        let compiled = CompiledQuery {
            text: String::new(),
            kind: ResultKind::Scalar,
            max_results: 1,
            is_write: true,
            drops_all: false,
            has_end_marker: false,
            has_total: true,
            output: Output::Rows,
        };
        let parse_rows = |returned: usize, total: RedisValue, marker: bool| {
            let row = RedisValue::Array(vec![tagged(3, RedisValue::Int(7)), total]);
            let mut rows = vec![row; returned];
            if marker {
                rows.push(RedisValue::Array(vec![tagged(1, RedisValue::Nil); 2]));
            }
            let empty = || RedisValue::Array(vec![]);
            let reply = vec![empty(), RedisValue::Array(rows), empty()];
            parse_query_response(RedisValue::Array(reply), &compiled)
        };
        let parse = |returned, total| parse_rows(returned, total, false);
        let total = |total| tagged(3, RedisValue::Int(total));
        assert_eq!(parse_rows(0, total(0), true).unwrap(), vec![]);
        // With RESULTSET_SIZE 0, even the marker is missing.
        let error = parse(0, total(0)).unwrap_err();
        assert!(error.contains("no elements"), "{error}");
        for marker in [true, false] {
            let values = parse_rows(2, total(2), marker).unwrap();
            assert_eq!(values, vec![GraphValue::Long(7); 2]);
        }
        let error = parse(2, total(4)).unwrap_err();
        assert!(error.contains("2 of 4"), "{error}");
        for invalid in [total(-1), tagged(2, text("2")), RedisValue::Nil] {
            assert!(parse(2, invalid).is_err());
        }
    }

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
            parse_row(&edge, ResultKind::Edge, &mut 0).unwrap(),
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
    fn reads_infinity_from_the_compact_value() {
        let null = JsonValue::Null;
        for (payload, expected) in [("inf", f64::INFINITY), ("-inf", f64::NEG_INFINITY)] {
            assert_eq!(
                parse_scalar(&tagged(5, text(payload)), Some(&null)),
                Ok(GraphValue::Double(expected))
            );
        }
        for payload in ["-nan", "nan", "1.5"] {
            assert!(parse_scalar(&tagged(5, text(payload)), Some(&null)).is_err());
        }
        assert!(parse_scalar(&tagged(5, text("inf")), None).is_err());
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
                ResultKind::Property,
                &mut 0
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

    fn list(values: Vec<RedisValue>) -> RedisValue {
        tagged(6, RedisValue::Array(values))
    }

    fn pair(key: &str, value: RedisValue) -> RedisValue {
        list(vec![tagged(2, text(key)), value])
    }

    #[test]
    fn converts_property_maps_to_gremlin_shapes() {
        let pairs = list(vec![
            pair("score", tagged(5, text("1"))),
            pair("tags", list(vec![tagged(3, RedisValue::Int(1))])),
        ]);
        let json = tagged(2, text(r#"[["score",1.0000000000000002],["tags",[1]]]"#));
        let score = (
            GraphValue::String("score".into()),
            GraphValue::Double(1.0000000000000002),
        );
        let tags = GraphValue::List(vec![GraphValue::Long(1)]);
        assert_eq!(
            parse_row(
                &[pairs.clone(), json.clone()],
                ResultKind::ValueMap { edge: false },
                &mut 0
            )
            .unwrap(),
            GraphValue::Map(vec![
                (score.0.clone(), GraphValue::List(vec![score.1.clone()])),
                (
                    GraphValue::String("tags".into()),
                    GraphValue::List(vec![tags.clone()])
                ),
            ])
        );
        assert_eq!(
            parse_row(&[pairs, json], ResultKind::ValueMap { edge: true }, &mut 0).unwrap(),
            GraphValue::Map(vec![
                score.clone(),
                (GraphValue::String("tags".into()), tags),
            ])
        );

        let element = list(vec![
            tagged(3, RedisValue::Int(7)),
            tagged(2, text("KNOWS")),
            list(vec![pair("score", tagged(5, text("1")))]),
            tagged(3, RedisValue::Int(2)),
            tagged(2, text("Person")),
            tagged(3, RedisValue::Int(1)),
            tagged(2, text("Person")),
        ]);
        let json = tagged(
            2,
            text(r#"[7,"KNOWS",[["score",1.0000000000000002]],2,"Person",1,"Person"]"#),
        );
        let reference = |id| {
            GraphValue::Map(vec![
                (GraphValue::Token(Token::Id), GraphValue::Long(id)),
                (
                    GraphValue::Token(Token::Label),
                    GraphValue::String("Person".into()),
                ),
            ])
        };
        assert_eq!(
            parse_row(
                &[element.clone(), json.clone()],
                ResultKind::ElementMap { edge: true },
                &mut 0
            )
            .unwrap(),
            GraphValue::Map(vec![
                (GraphValue::Token(Token::Id), GraphValue::Long(7)),
                (
                    GraphValue::Token(Token::Label),
                    GraphValue::String("KNOWS".into())
                ),
                (GraphValue::Direction(Direction::In), reference(2)),
                (GraphValue::Direction(Direction::Out), reference(1)),
                score,
            ])
        );
        assert!(parse_row(
            &[element, json],
            ResultKind::ElementMap { edge: false },
            &mut 0
        )
        .is_err());
    }

    #[test]
    fn finishes_reductions() {
        let types = |names: &[&str]| list(names.iter().map(|name| tagged(2, text(name))).collect());

        let sum = |reduce, names: &[&str], count, parts: [&str; 4]| {
            let mut columns = vec![types(names), tagged(3, RedisValue::Int(count))];
            columns.extend(parts.iter().map(|part| tagged(2, text(part))));
            reduced(reduce, &columns)
        };
        let integers = ["Integer"];
        assert_eq!(sum(Reduce::Sum, &[], 0, ["0"; 4]), Ok(None));
        assert_eq!(
            sum(Reduce::Sum, &integers, 2, ["0", "-1.0", "2.0", "-3.0"]),
            Ok(Some(GraphValue::Long(-(1 << 44) + (2 << 22) - 3)))
        );
        assert_eq!(
            sum(Reduce::Mean, &integers, 2, ["0", "0.0", "0.0", "3.0"]),
            Ok(Some(GraphValue::Double(1.5)))
        );
        // The integers are 2^53 + 1 and 1, which have an exact sum.
        assert_eq!(
            sum(
                Reduce::Sum,
                &["Float", "Integer"],
                3,
                ["0.0", "512.0", "0.0", "2.0"]
            ),
            Ok(Some(GraphValue::Double(9_007_199_254_740_994.0)))
        );
        for (names, count, parts) in [
            (["Integer"], 2, ["0", "524288.0", "0.0", "0.0"]),
            (["Integer"], 1 << 31, ["0", "0.0", "0.0", "0.0"]),
        ] {
            let error = sum(Reduce::Sum, &names, count, parts).unwrap_err();
            assert!(error.contains("too "), "{error}");
        }
        // As in Gremlin, doubles can add up to infinity.
        for reduce in [Reduce::Sum, Reduce::Mean] {
            assert_eq!(
                sum(reduce, &["Float"], 2, ["inf", "0.0", "0.0", "0.0"]),
                Ok(Some(GraphValue::Double(f64::INFINITY)))
            );
        }
        assert!(sum(Reduce::Sum, &["String"], 1, ["0"; 4])
            .unwrap_err()
            .contains("require numbers"));

        let max = |names: &[&str], value, json| {
            let columns = [
                types(names),
                tagged(3, RedisValue::Int(1)),
                value,
                tagged(2, text(json)),
            ];
            reduced(Reduce::Max, &columns)
        };
        let seven = || tagged(3, RedisValue::Int(7));
        assert_eq!(max(&integers, seven(), "7"), Ok(Some(GraphValue::Long(7))));
        assert_eq!(
            max(&["Integer", "Float"], seven(), "7"),
            Ok(Some(GraphValue::Double(7.0)))
        );
        for names in [
            &["Integer", "String"][..],
            &["Boolean", "Integer"],
            &["List"],
        ] {
            assert!(max(names, seven(), "7").is_err());
        }
    }
}
