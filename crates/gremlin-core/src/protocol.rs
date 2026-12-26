use crate::{Direction, GraphValue, Token};
use std::collections::BTreeMap;

const VERSION: u8 = 0x81;
const MIME_LENGTH: u8 = 32;
const MIME_TYPE: &[u8; 32] = b"application/vnd.graphbinary-v1.0";
const REQUEST_HEADER_LENGTH: usize = 1 + 32 + 1 + 16;
const MAX_COLLECTION: usize = 16_384;
const MAX_STRING_BYTES: usize = 1_048_576;
const TYPE_INT: u8 = 0x01;
const TYPE_LONG: u8 = 0x02;
const TYPE_STRING: u8 = 0x03;
const TYPE_DOUBLE: u8 = 0x07;
const TYPE_FLOAT: u8 = 0x08;
const TYPE_LIST: u8 = 0x09;
const TYPE_MAP: u8 = 0x0a;
const TYPE_EDGE: u8 = 0x0d;
const TYPE_PROPERTY: u8 = 0x0f;
const TYPE_VERTEX: u8 = 0x11;
const TYPE_VERTEX_PROPERTY: u8 = 0x12;
const TYPE_DIRECTION: u8 = 0x18;
const TYPE_SET: u8 = 0x0b;
const TYPE_PATH: u8 = 0x0e;
const TYPE_CARDINALITY: u8 = 0x16;
const TYPE_COLUMN: u8 = 0x17;
const TYPE_SCOPE: u8 = 0x1f;
const TYPE_ORDER: u8 = 0x1a;
const TYPE_MERGE: u8 = 0x2e;
const TYPE_P: u8 = 0x1e;
const TYPE_T: u8 = 0x20;
const TYPE_TEXT_P: u8 = 0x28;
const TYPE_BYTECODE: u8 = 0x15;
const TYPE_BOOLEAN: u8 = 0x27;
const TYPE_TRAVERSER: u8 = 0x21;
const TYPE_TRAVERSAL_STRATEGY: u8 = 0x29;
const TYPE_NULL: u8 = 0xfe;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Boolean(bool),
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    String(String),
    List(Vec<Value>),
    Map(BTreeMap<String, Value>),
    Bytecode {
        steps: Vec<Instruction>,
        sources: Vec<Instruction>,
    },
    /// A `P` or `TextP` predicate argument.
    Predicate {
        text: bool,
        name: String,
        args: Vec<Value>,
    },
    /// A traversal strategy class with its configuration, as `with()` on the source sends it.
    Strategy {
        class: String,
        configuration: BTreeMap<String, Value>,
    },
    /// A map with at least one non-string key, such as a `mergeV()` argument.
    Entries(Vec<(Value, Value)>),
    /// `T.id` or `T.label`.
    Token(Token),
    Direction(Direction),
    /// `Merge.onCreate` or `Merge.onMatch`.
    Merge(Merge),
    /// `Cardinality.single`, the only cardinality FalkorDB properties have.
    SingleCardinality,
    /// `Order.asc` or `Order.desc`.
    Order(Order),
    Scope(Scope),
    Column(Column),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Global,
    Local,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Column {
    Keys,
    Values,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Merge {
    OnCreate,
    OnMatch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    Asc,
    Desc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Instruction {
    pub operator: String,
    pub args: Vec<Value>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub id: [u8; 16],
    pub op: String,
    pub processor: String,
    pub args: BTreeMap<String, Value>,
}

pub fn decode_request(bytes: &[u8]) -> Result<Request, String> {
    if bytes.len() > MAX_STRING_BYTES {
        return Err("Request exceeds the 1 MiB size limit".into());
    }

    let mut reader = Reader::new(bytes);
    if reader.byte()? != MIME_LENGTH {
        return Err("Unsupported GraphBinary request MIME type".into());
    }
    if reader.take::<32>()? != *MIME_TYPE {
        return Err("Unsupported GraphBinary request MIME type".into());
    }
    if reader.byte()? != VERSION {
        return Err("Unsupported GraphBinary message version".into());
    }
    let id = reader.take()?;
    let op = reader.string_contents()?;
    let processor = reader.string_contents()?;
    let args = reader.map_contents()?;
    if !reader.is_empty() {
        return Err("Unexpected trailing bytes in GraphBinary request".into());
    }

    Ok(Request {
        id,
        op,
        processor,
        args,
    })
}

pub fn request_id(bytes: &[u8]) -> Option<[u8; 16]> {
    if bytes.len() < REQUEST_HEADER_LENGTH
        || bytes.first().copied()? != MIME_LENGTH
        || bytes.get(1..33)? != MIME_TYPE
        || bytes.get(33).copied()? != VERSION
    {
        return None;
    }
    bytes.get(34..50)?.try_into().ok()
}

pub fn encode_authenticate(id: [u8; 16]) -> Vec<u8> {
    encode_response(id, 407, None, None)
}

pub fn encode_error(id: [u8; 16], status: i32, message: &str) -> Vec<u8> {
    let message = message.chars().take(4096).collect::<String>();
    encode_response(id, status, Some(&message), None)
}

pub fn encode_success(id: [u8; 16], values: &[GraphValue]) -> Result<Vec<u8>, String> {
    encode_results(id, 200, values)
}

/// Encodes results as messages of up to `batch_size` values, each when it is needed. All but the last
/// have status `206`.
pub fn encode_batches(
    id: [u8; 16],
    values: &[GraphValue],
    batch_size: usize,
) -> impl Iterator<Item = Result<Vec<u8>, String>> + '_ {
    let size = batch_size.max(1);
    let count = values.len().div_ceil(size).max(1);
    (0..count).map(move |index| {
        let start = index * size;
        let batch = &values[start..values.len().min(start.saturating_add(size))];
        encode_results(id, if index + 1 == count { 200 } else { 206 }, batch)
    })
}

fn encode_results(id: [u8; 16], status: i32, values: &[GraphValue]) -> Result<Vec<u8>, String> {
    let mut out = response_header(id, status, None);
    out.extend_from_slice(&[TYPE_LIST, 0]);
    write_length(values.len(), &mut out)?;
    for value in values {
        out.extend_from_slice(&[TYPE_TRAVERSER, 0]);
        out.extend_from_slice(&1_i64.to_be_bytes());
        write_graph_value(value, &mut out)?;
    }
    Ok(out)
}

fn encode_response(
    id: [u8; 16],
    status: i32,
    message: Option<&str>,
    data: Option<&[GraphValue]>,
) -> Vec<u8> {
    let mut out = response_header(id, status, message);
    if let Some(values) = data {
        out.extend_from_slice(&[TYPE_LIST, 0]);
        let _ = write_length(values.len(), &mut out);
        for value in values {
            out.extend_from_slice(&[TYPE_TRAVERSER, 0]);
            out.extend_from_slice(&1_i64.to_be_bytes());
            let _ = write_graph_value(value, &mut out);
        }
    } else {
        out.extend_from_slice(&[TYPE_NULL, 1]);
    }
    out
}

fn response_header(id: [u8; 16], status: i32, message: Option<&str>) -> Vec<u8> {
    let mut out = vec![VERSION, 0];
    out.extend_from_slice(&id);
    out.extend_from_slice(&status.to_be_bytes());
    match message {
        Some(message) => {
            out.push(0);
            let _ = write_string(message, &mut out, false);
        }
        None => out.push(1),
    }
    out.extend_from_slice(&0_i32.to_be_bytes());
    out.extend_from_slice(&0_i32.to_be_bytes());
    out
}

fn write_graph_value(value: &GraphValue, out: &mut Vec<u8>) -> Result<(), String> {
    match value {
        GraphValue::Null => out.extend_from_slice(&[TYPE_NULL, 1]),
        GraphValue::Boolean(value) => out.extend_from_slice(&[TYPE_BOOLEAN, 0, u8::from(*value)]),
        GraphValue::Int(value) => {
            out.extend_from_slice(&[TYPE_INT, 0]);
            out.extend_from_slice(&value.to_be_bytes());
        }
        GraphValue::Long(value) => {
            out.extend_from_slice(&[TYPE_LONG, 0]);
            out.extend_from_slice(&value.to_be_bytes());
        }
        GraphValue::Float(value) => {
            out.extend_from_slice(&[TYPE_FLOAT, 0]);
            out.extend_from_slice(&value.to_bits().to_be_bytes());
        }
        GraphValue::Double(value) => {
            out.extend_from_slice(&[TYPE_DOUBLE, 0]);
            out.extend_from_slice(&value.to_bits().to_be_bytes());
        }
        GraphValue::String(value) => write_string(value, out, true)?,
        GraphValue::List(values) | GraphValue::Set(values) => {
            let set = matches!(value, GraphValue::Set(_));
            out.extend_from_slice(&[if set { TYPE_SET } else { TYPE_LIST }, 0]);
            write_length(values.len(), out)?;
            for value in values {
                write_graph_value(value, out)?;
            }
        }
        GraphValue::Map(values) => {
            out.extend_from_slice(&[TYPE_MAP, 0]);
            write_length(values.len(), out)?;
            for (key, value) in values {
                write_graph_value(key, out)?;
                write_graph_value(value, out)?;
            }
        }
        GraphValue::Token(token) => {
            out.extend_from_slice(&[TYPE_T, 0]);
            let name = match token {
                Token::Id => "id",
                Token::Label => "label",
            };
            write_string(name, out, true)?;
        }
        GraphValue::Direction(direction) => {
            out.extend_from_slice(&[TYPE_DIRECTION, 0]);
            let name = match direction {
                Direction::In => "IN",
                Direction::Out => "OUT",
            };
            write_string(name, out, true)?;
        }
        GraphValue::Path(steps) => {
            out.extend_from_slice(&[TYPE_PATH, 0, TYPE_LIST, 0]);
            write_length(steps.len(), out)?;
            for (labels, _) in steps {
                out.extend_from_slice(&[TYPE_SET, 0]);
                write_length(labels.len(), out)?;
                for label in labels {
                    write_string(label, out, true)?;
                }
            }
            out.extend_from_slice(&[TYPE_LIST, 0]);
            write_length(steps.len(), out)?;
            for (_, object) in steps {
                write_graph_value(object, out)?;
            }
        }
        GraphValue::VertexProperty { id, key, value } => {
            out.extend_from_slice(&[TYPE_VERTEX_PROPERTY, 0]);
            write_string(id, out, true)?;
            write_string(key, out, false)?;
            write_graph_value(value, out)?;
            // Like TinkerPop, without the vertex. FalkorDB has no properties of properties.
            out.extend_from_slice(&[TYPE_NULL, 1, TYPE_LIST, 0]);
            write_length(0, out)?;
        }
        GraphValue::Property { key, value } => {
            out.extend_from_slice(&[TYPE_PROPERTY, 0]);
            write_string(key, out, false)?;
            write_graph_value(value, out)?;
            out.extend_from_slice(&[TYPE_NULL, 1]);
        }
        GraphValue::Vertex(vertex) => {
            out.extend_from_slice(&[TYPE_VERTEX, 0, TYPE_LONG, 0]);
            out.extend_from_slice(&vertex.id.to_be_bytes());
            write_string(&vertex.label, out, false)?;
            out.extend_from_slice(&[TYPE_NULL, 1]);
        }
        GraphValue::Edge {
            id,
            label,
            in_vertex,
            out_vertex,
        } => {
            out.extend_from_slice(&[TYPE_EDGE, 0, TYPE_LONG, 0]);
            out.extend_from_slice(&id.to_be_bytes());
            write_string(label, out, false)?;
            write_typed_long(in_vertex.id, out);
            write_string(&in_vertex.label, out, false)?;
            write_typed_long(out_vertex.id, out);
            write_string(&out_vertex.label, out, false)?;
            out.extend_from_slice(&[TYPE_NULL, 1, TYPE_NULL, 1]);
        }
    }
    Ok(())
}

fn write_typed_long(value: i64, out: &mut Vec<u8>) {
    out.extend_from_slice(&[TYPE_LONG, 0]);
    out.extend_from_slice(&value.to_be_bytes());
}

fn write_string(value: &str, out: &mut Vec<u8>, typed: bool) -> Result<(), String> {
    if value.len() > MAX_STRING_BYTES {
        return Err("String exceeds the GraphBinary size limit".into());
    }
    if typed {
        out.extend_from_slice(&[TYPE_STRING, 0]);
    }
    write_length(value.len(), out)?;
    out.extend_from_slice(value.as_bytes());
    Ok(())
}

fn write_length(length: usize, out: &mut Vec<u8>) -> Result<(), String> {
    let length = i32::try_from(length).map_err(|_| "Collection is too large".to_owned())?;
    out.extend_from_slice(&length.to_be_bytes());
    Ok(())
}

struct Reader<'a> {
    bytes: &'a [u8],
    offset: usize,
    values_read: usize,
    depth: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            offset: 0,
            values_read: 0,
            depth: 0,
        }
    }

    fn is_empty(&self) -> bool {
        self.offset == self.bytes.len()
    }

    fn byte(&mut self) -> Result<u8, String> {
        let value = self
            .bytes
            .get(self.offset)
            .copied()
            .ok_or("Truncated GraphBinary request")?;
        self.offset += 1;
        Ok(value)
    }

    fn take<const N: usize>(&mut self) -> Result<[u8; N], String> {
        let end = self
            .offset
            .checked_add(N)
            .ok_or("GraphBinary offset overflow")?;
        let bytes = self
            .bytes
            .get(self.offset..end)
            .ok_or("Truncated GraphBinary request")?;
        self.offset = end;
        bytes
            .try_into()
            .map_err(|_| "Truncated GraphBinary request".into())
    }

    /// Reads a declared length. Do not allocate for it up front: it is not backed by input yet, and
    /// nested collections would multiply it.
    fn raw_length(&mut self) -> Result<usize, String> {
        let length = i32::from_be_bytes(self.take()?);
        let length = usize::try_from(length).map_err(|_| "Invalid negative collection length")?;
        if length > MAX_COLLECTION {
            return Err("GraphBinary collection exceeds the size limit".into());
        }
        Ok(length)
    }

    fn string_contents(&mut self) -> Result<String, String> {
        let length = i32::from_be_bytes(self.take()?);
        let length = usize::try_from(length).map_err(|_| "Invalid negative string length")?;
        if length > MAX_STRING_BYTES {
            return Err("GraphBinary string exceeds the size limit".into());
        }
        let end = self
            .offset
            .checked_add(length)
            .ok_or("GraphBinary offset overflow")?;
        let bytes = self
            .bytes
            .get(self.offset..end)
            .ok_or("Truncated GraphBinary string")?;
        self.offset = end;
        String::from_utf8(bytes.to_vec()).map_err(|_| "GraphBinary string is not UTF-8".into())
    }

    fn map_contents(&mut self) -> Result<BTreeMap<String, Value>, String> {
        let length = self.raw_length()?;
        let mut values = BTreeMap::new();
        for _ in 0..length {
            let Value::String(key) = self.value()? else {
                return Err("GraphBinary map keys must be strings".into());
            };
            if values.insert(key, self.value()?).is_some() {
                return Err("Duplicate keys in GraphBinary map".into());
            }
        }
        Ok(values)
    }

    /// Decodes a map argument, whose keys may be enums as well as strings.
    fn map_value(&mut self) -> Result<Value, String> {
        let length = self.raw_length()?;
        let mut entries: Vec<(Value, Value)> = Vec::new();
        let mut strings = BTreeMap::new();
        for _ in 0..length {
            let key = self.value()?;
            let value = self.value()?;
            let duplicate = match key {
                Value::String(key) => strings.insert(key, value).is_some(),
                Value::Token(_) | Value::Direction(_) => {
                    let duplicate = entries.iter().any(|(existing, _)| *existing == key);
                    entries.push((key, value));
                    duplicate
                }
                _ => {
                    return Err(
                        "GraphBinary map keys must be strings, T tokens, or directions".into(),
                    )
                }
            };
            if duplicate {
                return Err("Duplicate keys in GraphBinary map".into());
            }
        }
        if entries.is_empty() {
            return Ok(Value::Map(strings));
        }
        entries.extend(
            strings
                .into_iter()
                .map(|(key, value)| (Value::String(key), value)),
        );
        Ok(Value::Entries(entries))
    }

    fn value(&mut self) -> Result<Value, String> {
        if self.depth >= 64 {
            return Err("GraphBinary nesting exceeds the depth limit".into());
        }
        self.depth += 1;
        let result = self.read_value();
        self.depth -= 1;
        result
    }

    fn read_value(&mut self) -> Result<Value, String> {
        self.values_read += 1;
        if self.values_read > MAX_COLLECTION * 4 {
            return Err("GraphBinary request contains too many values".into());
        }

        let type_code = self.byte()?;
        if type_code == TYPE_NULL {
            if self.byte()? != 1 {
                return Err("Unspecified null must have the null value flag".into());
            }
            return Ok(Value::Null);
        }
        let flag = self.byte()?;
        if flag == 1 {
            return Ok(Value::Null);
        }
        if flag != 0 {
            return Err("Unsupported GraphBinary value flags".into());
        }

        match type_code {
            TYPE_INT => Ok(Value::Int(i32::from_be_bytes(self.take()?))),
            TYPE_LONG => Ok(Value::Long(i64::from_be_bytes(self.take()?))),
            TYPE_STRING => Ok(Value::String(self.string_contents()?)),
            TYPE_BOOLEAN => match self.byte()? {
                0 => Ok(Value::Boolean(false)),
                1 => Ok(Value::Boolean(true)),
                _ => Err("Invalid GraphBinary boolean".into()),
            },
            TYPE_FLOAT => Ok(Value::Float(f32::from_bits(u32::from_be_bytes(
                self.take()?,
            )))),
            TYPE_DOUBLE => Ok(Value::Double(f64::from_bits(u64::from_be_bytes(
                self.take()?,
            )))),
            TYPE_LIST => {
                let length = self.raw_length()?;
                let mut values = Vec::new();
                for _ in 0..length {
                    values.push(self.value()?);
                }
                Ok(Value::List(values))
            }
            TYPE_MAP => self.map_value(),
            TYPE_BYTECODE => self.bytecode(),
            TYPE_TRAVERSAL_STRATEGY => Ok(Value::Strategy {
                class: self.string_contents()?,
                configuration: self.map_contents()?,
            }),
            TYPE_P | TYPE_TEXT_P => {
                let name = self.string_contents()?;
                let length = self.raw_length()?;
                let mut args = Vec::new();
                for _ in 0..length {
                    args.push(self.value()?);
                }
                Ok(Value::Predicate {
                    text: type_code == TYPE_TEXT_P,
                    name,
                    args,
                })
            }
            TYPE_T => match self.enum_name()?.as_str() {
                "id" => Ok(Value::Token(Token::Id)),
                "label" => Ok(Value::Token(Token::Label)),
                name => Err(format!("Unsupported token 'T.{name}'")),
            },
            TYPE_DIRECTION => match self.enum_name()?.as_str() {
                "IN" => Ok(Value::Direction(Direction::In)),
                "OUT" => Ok(Value::Direction(Direction::Out)),
                name => Err(format!("Unsupported direction 'Direction.{name}'")),
            },
            TYPE_MERGE => match self.enum_name()?.as_str() {
                "onCreate" => Ok(Value::Merge(Merge::OnCreate)),
                "onMatch" => Ok(Value::Merge(Merge::OnMatch)),
                name => Err(format!("Unsupported merge option 'Merge.{name}'")),
            },
            TYPE_CARDINALITY => match self.enum_name()?.as_str() {
                "single" => Ok(Value::SingleCardinality),
                name => Err(format!("Unsupported cardinality 'Cardinality.{name}'")),
            },
            TYPE_ORDER => match self.enum_name()?.as_str() {
                "asc" => Ok(Value::Order(Order::Asc)),
                "desc" => Ok(Value::Order(Order::Desc)),
                name => Err(format!("Unsupported comparator 'Order.{name}'")),
            },
            TYPE_SCOPE => match self.enum_name()?.as_str() {
                "global" => Ok(Value::Scope(Scope::Global)),
                "local" => Ok(Value::Scope(Scope::Local)),
                name => Err(format!("Unsupported scope 'Scope.{name}'")),
            },
            TYPE_COLUMN => match self.enum_name()?.as_str() {
                "keys" => Ok(Value::Column(Column::Keys)),
                "values" => Ok(Value::Column(Column::Values)),
                name => Err(format!("Unsupported column 'Column.{name}'")),
            },
            unsupported => Err(format!("Unsupported GraphBinary type 0x{unsupported:02x}")),
        }
    }

    /// Enum payloads are fully-qualified strings, including the type code and value flag.
    fn enum_name(&mut self) -> Result<String, String> {
        match self.value()? {
            Value::String(name) => Ok(name),
            _ => Err("GraphBinary enum name must be a string".into()),
        }
    }

    fn bytecode(&mut self) -> Result<Value, String> {
        let steps = self.instructions()?;
        let sources = self.instructions()?;
        Ok(Value::Bytecode { steps, sources })
    }

    fn instructions(&mut self) -> Result<Vec<Instruction>, String> {
        let length = self.raw_length()?;
        let mut instructions = Vec::new();
        for _ in 0..length {
            let operator = self.string_contents()?;
            let argument_count = self.raw_length()?;
            let mut args = Vec::new();
            for _ in 0..argument_count {
                args.push(self.value()?);
            }
            instructions.push(Instruction { operator, args });
        }
        Ok(instructions)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Direction, Token, Vertex};

    fn string(value: &str, out: &mut Vec<u8>, typed: bool) {
        if typed {
            out.push(TYPE_STRING);
            out.push(0);
        }
        out.extend_from_slice(&(value.len() as i32).to_be_bytes());
        out.extend_from_slice(value.as_bytes());
    }

    fn request_bytes(op: &str, args: &[u8]) -> Vec<u8> {
        let mut bytes = vec![MIME_LENGTH];
        bytes.extend_from_slice(MIME_TYPE);
        bytes.push(VERSION);
        bytes.extend_from_slice(&[1; 16]);
        string(op, &mut bytes, false);
        string("", &mut bytes, false);
        bytes.extend_from_slice(&(if args.is_empty() { 0_i32 } else { 1_i32 }).to_be_bytes());
        if !args.is_empty() {
            string("gremlin", &mut bytes, true);
            bytes.extend_from_slice(args);
        }
        bytes
    }

    #[test]
    fn splits_results_into_batches() {
        let values = [
            GraphValue::Long(1),
            GraphValue::Long(2),
            GraphValue::Long(3),
        ];
        let statuses = |count: usize, size| {
            encode_batches([0; 16], &values[..count], size)
                .map(Result::unwrap)
                .map(|batch| i32::from_be_bytes(batch[18..22].try_into().unwrap()))
                .collect::<Vec<_>>()
        };
        assert_eq!(statuses(0, 2), [200]);
        assert_eq!(statuses(2, 2), [200]);
        assert_eq!(statuses(3, 2), [206, 200]);
        assert_eq!(statuses(3, 1), [206, 206, 200]);
        assert_eq!(statuses(3, usize::MAX), [200]);
        assert_eq!(
            encode_batches([0; 16], &values, 3).collect::<Vec<_>>(),
            [encode_success([0; 16], &values)]
        );
    }

    #[test]
    fn decodes_graphbinary_bytecode() {
        let mut bytecode = vec![TYPE_BYTECODE, 0];
        bytecode.extend_from_slice(&1_i32.to_be_bytes());
        bytecode.extend_from_slice(&1_i32.to_be_bytes());
        bytecode.extend_from_slice(b"V");
        bytecode.extend_from_slice(&0_i32.to_be_bytes());
        bytecode.extend_from_slice(&0_i32.to_be_bytes());

        let request = decode_request(&request_bytes("bytecode", &bytecode)).unwrap();
        assert_eq!(request.id, [1; 16]);
        assert_eq!(request.op, "bytecode");
        assert!(matches!(
            request.args.get("gremlin"),
            Some(Value::Bytecode { steps, sources })
                if steps.len() == 1 && steps[0].operator == "V" && sources.is_empty()
        ));
    }

    #[test]
    fn recovers_request_id_for_driver_readable_malformed_request_errors() {
        let bytes = request_bytes("bytecode", &[]);
        assert_eq!(request_id(&bytes), Some([1; 16]));
        assert_eq!(request_id(&[VERSION, 1, 2]), None);
        assert_eq!(request_id(&[0; 17]), None);
    }

    #[test]
    fn rejects_truncated_and_oversized_messages() {
        assert!(decode_request(&[MIME_LENGTH])
            .unwrap_err()
            .contains("Truncated"));
        let mut bytes = vec![MIME_LENGTH];
        bytes.extend_from_slice(MIME_TYPE);
        bytes.push(VERSION);
        bytes.extend_from_slice(&[0; 16]);
        bytes.extend_from_slice(&8_i32.to_be_bytes());
        bytes.extend_from_slice(b"bytecode");
        bytes.extend_from_slice(&0_i32.to_be_bytes());
        bytes.extend_from_slice(&i32::MAX.to_be_bytes());
        assert!(decode_request(&bytes).unwrap_err().contains("size limit"));
        assert!(decode_request(&vec![0; MAX_STRING_BYTES + 1])
            .unwrap_err()
            .contains("1 MiB"));
    }

    #[test]
    fn rejects_unknown_flags_instead_of_treating_them_as_null() {
        let mut bytes = vec![TYPE_INT, 3];
        bytes.extend_from_slice(&0_i32.to_be_bytes());
        assert!(Reader::new(&bytes)
            .value()
            .unwrap_err()
            .contains("Unsupported GraphBinary value flags"));
    }

    #[test]
    fn response_includes_graphbinary_traversers() {
        let response = encode_success([7; 16], &[GraphValue::Long(9)]).unwrap();
        assert_eq!(response[0], VERSION);
        assert!(response
            .windows(2)
            .any(|window| window == [TYPE_TRAVERSER, 0]));
        assert!(response
            .windows(8)
            .any(|window| window == 9_i64.to_be_bytes()));
    }

    #[test]
    fn response_serializes_reference_vertex_and_edge_values() {
        let vertex = GraphValue::Vertex(Vertex {
            id: 1,
            label: "Person".into(),
        });
        let edge = GraphValue::Edge {
            id: 8,
            label: "KNOWS".into(),
            in_vertex: Vertex {
                id: 2,
                label: "Person".into(),
            },
            out_vertex: Vertex {
                id: 1,
                label: "Person".into(),
            },
        };
        let response = encode_success([0; 16], &[vertex, edge]).unwrap();
        assert!(response.contains(&TYPE_VERTEX));
        assert!(response.contains(&TYPE_EDGE));
    }

    #[test]
    fn decodes_p_and_text_p_arguments() {
        let mut bytes = vec![TYPE_P, 0];
        string("within", &mut bytes, false);
        bytes.extend_from_slice(&1_i32.to_be_bytes());
        bytes.extend_from_slice(&[TYPE_LIST, 0]);
        bytes.extend_from_slice(&2_i32.to_be_bytes());
        bytes.extend_from_slice(&[TYPE_INT, 0]);
        bytes.extend_from_slice(&1_i32.to_be_bytes());
        string("a", &mut bytes, true);
        bytes.extend_from_slice(&[TYPE_TEXT_P, 0]);
        string("containing", &mut bytes, false);
        bytes.extend_from_slice(&1_i32.to_be_bytes());
        string("b", &mut bytes, true);

        let mut reader = Reader::new(&bytes);
        assert_eq!(
            reader.value().unwrap(),
            Value::Predicate {
                text: false,
                name: "within".into(),
                args: vec![Value::List(vec![Value::Int(1), Value::String("a".into())])],
            }
        );
        assert_eq!(
            reader.value().unwrap(),
            Value::Predicate {
                text: true,
                name: "containing".into(),
                args: vec![Value::String("b".into())],
            }
        );
        assert!(reader.is_empty());

        let mut oversized = vec![TYPE_P, 0];
        string("within", &mut oversized, false);
        oversized.extend_from_slice(&(MAX_COLLECTION as i32 + 1).to_be_bytes());
        assert!(Reader::new(&oversized)
            .value()
            .unwrap_err()
            .contains("size limit"));
    }

    #[test]
    fn decodes_maps_with_token_keys() {
        let map = |keys: &[(u8, &str)]| {
            let mut bytes = vec![TYPE_MAP, 0];
            bytes.extend_from_slice(&(keys.len() as i32).to_be_bytes());
            for (type_code, name) in keys {
                if *type_code != TYPE_STRING {
                    bytes.extend_from_slice(&[*type_code, 0]);
                }
                string(name, &mut bytes, true);
                string("v", &mut bytes, true);
            }
            Reader::new(&bytes).value()
        };
        let value = || Value::String("v".into());
        assert_eq!(
            map(&[(TYPE_STRING, "k"), (TYPE_T, "label")]),
            Ok(Value::Entries(vec![
                (Value::Token(Token::Label), value()),
                (Value::String("k".into()), value()),
            ]))
        );
        assert_eq!(
            map(&[(TYPE_STRING, "k")]),
            Ok(Value::Map(BTreeMap::from([("k".into(), value())])))
        );
        assert!(map(&[(TYPE_T, "id"), (TYPE_T, "id")]).is_err());
        assert!(map(&[(TYPE_STRING, "k"), (TYPE_STRING, "k")]).is_err());
        assert!(map(&[(TYPE_ORDER, "asc")]).is_err());
    }

    #[test]
    fn decodes_order_and_token_arguments() {
        let decode = |type_code: u8, name: &str| {
            let mut bytes = vec![type_code, 0];
            string(name, &mut bytes, true);
            let mut reader = Reader::new(&bytes);
            let value = reader.value();
            assert!(reader.is_empty());
            value
        };
        assert_eq!(decode(TYPE_T, "id"), Ok(Value::Token(Token::Id)));
        assert_eq!(decode(TYPE_T, "label"), Ok(Value::Token(Token::Label)));
        assert_eq!(decode(TYPE_ORDER, "asc"), Ok(Value::Order(Order::Asc)));
        assert_eq!(decode(TYPE_ORDER, "desc"), Ok(Value::Order(Order::Desc)));
        assert_eq!(
            decode(TYPE_DIRECTION, "OUT"),
            Ok(Value::Direction(Direction::Out))
        );
        assert_eq!(
            decode(TYPE_MERGE, "onMatch"),
            Ok(Value::Merge(Merge::OnMatch))
        );
        assert_eq!(
            decode(TYPE_CARDINALITY, "single"),
            Ok(Value::SingleCardinality)
        );
        assert_eq!(decode(TYPE_SCOPE, "local"), Ok(Value::Scope(Scope::Local)));
        assert_eq!(
            decode(TYPE_COLUMN, "values"),
            Ok(Value::Column(Column::Values))
        );
        assert!(decode(TYPE_SCOPE, "keys").is_err());
        assert!(decode(TYPE_COLUMN, "local").is_err());
        assert!(decode(TYPE_MERGE, "outV").is_err());
        assert!(decode(TYPE_CARDINALITY, "list").is_err());
        assert!(decode(TYPE_T, "key").unwrap_err().contains("T.key"));
        assert!(decode(TYPE_ORDER, "shuffle")
            .unwrap_err()
            .contains("Order.shuffle"));
        assert!(Reader::new(&[TYPE_ORDER, 0, TYPE_INT, 0, 0, 0, 0, 1])
            .value()
            .is_err());
    }

    #[test]
    fn response_serializes_properties() {
        let value = || Box::new(GraphValue::Boolean(true));
        let write = |value| {
            let mut out = Vec::new();
            write_graph_value(&value, &mut out).unwrap();
            out
        };
        let mut expected = vec![TYPE_VERTEX_PROPERTY, 0];
        string("7:k", &mut expected, true);
        string("k", &mut expected, false);
        expected.extend([TYPE_BOOLEAN, 0, 1, TYPE_NULL, 1, TYPE_LIST, 0, 0, 0, 0, 0]);
        let (id, key) = ("7:k".to_owned(), "k".to_owned());
        assert_eq!(
            write(GraphValue::VertexProperty {
                id,
                key: key.clone(),
                value: value()
            }),
            expected
        );
        let mut expected = vec![TYPE_PROPERTY, 0];
        string("k", &mut expected, false);
        expected.extend([TYPE_BOOLEAN, 0, 1, TYPE_NULL, 1]);
        assert_eq!(
            write(GraphValue::Property {
                key,
                value: value()
            }),
            expected
        );
    }

    #[test]
    fn response_serializes_paths() {
        let mut out = Vec::new();
        let path = GraphValue::Path(vec![
            (vec!["a".into()], GraphValue::Long(1)),
            (vec![], GraphValue::Long(2)),
        ]);
        write_graph_value(&path, &mut out).unwrap();
        let mut expected = vec![
            TYPE_PATH, 0, TYPE_LIST, 0, 0, 0, 0, 2, TYPE_SET, 0, 0, 0, 0, 1,
        ];
        string("a", &mut expected, true);
        expected.extend_from_slice(&[TYPE_SET, 0, 0, 0, 0, 0, TYPE_LIST, 0, 0, 0, 0, 2]);
        for value in [1_i64, 2] {
            expected.extend_from_slice(&[TYPE_LONG, 0]);
            expected.extend_from_slice(&value.to_be_bytes());
        }
        assert_eq!(out, expected);
    }

    #[test]
    fn response_serializes_enum_map_keys() {
        let map = GraphValue::Map(vec![
            (GraphValue::Token(Token::Id), GraphValue::Long(1)),
            (GraphValue::Direction(Direction::In), GraphValue::Null),
            (GraphValue::String("k".into()), GraphValue::Int(2)),
        ]);
        let mut out = Vec::new();
        write_graph_value(&map, &mut out).unwrap();
        let mut expected = vec![TYPE_MAP, 0];
        expected.extend_from_slice(&3_i32.to_be_bytes());
        expected.extend_from_slice(&[TYPE_T, 0]);
        string("id", &mut expected, true);
        expected.extend_from_slice(&[TYPE_LONG, 0]);
        expected.extend_from_slice(&1_i64.to_be_bytes());
        expected.extend_from_slice(&[TYPE_DIRECTION, 0]);
        string("IN", &mut expected, true);
        expected.extend_from_slice(&[TYPE_NULL, 1]);
        string("k", &mut expected, true);
        expected.extend_from_slice(&[TYPE_INT, 0]);
        expected.extend_from_slice(&2_i32.to_be_bytes());
        assert_eq!(out, expected);
    }

    #[test]
    fn authentication_challenge_uses_standard_status_code() {
        let response = encode_authenticate([3; 16]);
        assert!(response.windows(4).any(|window| window == [0, 0, 1, 0x97]));
    }
}
