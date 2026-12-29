//! Tags for positional Cypher arrays emitted by the compiler and read by the backend.

/// `[VERTEX, id, label]`.
pub const VERTEX: i64 = 0;
/// `[EDGE, id, label, in_id, in_label, out_id, out_label]`.
pub const EDGE: i64 = 1;
/// `[VALUE, value]`. The payload is a plain value, which can itself be a property list.
pub const VALUE: i64 = 2;
/// `[LIST, [object, ...]]`. The children are tagged objects in order.
pub const LIST: i64 = 3;
/// `[SET, [object, ...]]`. The children are tagged objects in a set.
pub const SET: i64 = 4;
