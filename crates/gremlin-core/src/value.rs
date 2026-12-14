use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq)]
pub struct Vertex {
    pub id: i64,
    pub label: String,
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
    Map(BTreeMap<String, GraphValue>),
    Vertex(Vertex),
    Edge {
        id: i64,
        label: String,
        in_vertex: Vertex,
        out_vertex: Vertex,
    },
}
