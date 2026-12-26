#[derive(Clone, Debug, PartialEq)]
pub struct Vertex {
    pub id: i64,
    pub label: String,
}

/// Gremlin `T` tokens used as `elementMap()` keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Token {
    Id,
    Label,
}

/// Gremlin `Direction` values used as edge `elementMap()` keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    In,
    Out,
}

#[derive(Clone, Debug, PartialEq)]
pub enum GraphValue {
    Null,
    Boolean(bool),
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    String(String),
    List(Vec<GraphValue>),
    /// Producers must supply unique values.
    Set(Vec<GraphValue>),
    /// Ordered map; keys may be strings, tokens, or directions. Producers must supply unique
    /// keys, because drivers materialize results as native maps.
    Map(Vec<(GraphValue, GraphValue)>),
    Token(Token),
    Direction(Direction),
    /// Visited objects, each with its `as()` labels.
    Path(Vec<(Vec<String>, GraphValue)>),
    Vertex(Vertex),
    VertexProperty {
        id: String,
        key: String,
        value: Box<GraphValue>,
    },
    /// A property of an edge.
    Property {
        key: String,
        value: Box<GraphValue>,
    },
    Edge {
        id: i64,
        label: String,
        in_vertex: Vertex,
        out_vertex: Vertex,
    },
}
