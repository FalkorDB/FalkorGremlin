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
fn counts_bounded_outgoing_walks_without_materializing_paths() {
    let prefix = [
        step("V", vec![]),
        step("repeat", vec![nested(vec![step("out", vec![])])]),
        step("times", vec![Value::Int(2)]),
    ];
    let mut steps = prefix.to_vec();
    steps.push(step("count", vec![]));
    let query = compile(&request(steps)).unwrap();
    assert_eq!(query.kind, ResultKind::Scalar);
    assert!(query.text.contains("WITH DISTINCT v1, e1, ways"));
    assert!(query.text.contains("MATCH (v1)-[e2]->(v2)"));
    assert!(query
        .text
        .ends_with("RETURN reduce(total = 0, weight IN weights | total + weight)"));

    let mut labeled = prefix.to_vec();
    labeled.extend([
        step("as", vec![string("a")]),
        step("out", vec![string("writtenBy")]),
        step("as", vec![string("b")]),
        step("select", vec![string("a"), string("b")]),
        step("count", vec![]),
    ]);
    let query = compile(&request(labeled)).unwrap();
    assert!(query.text.starts_with("CYPHER p0=\"writtenBy\" "));
    assert!(query
        .text
        .contains("MATCH (v2)-[e3]->(v3) WHERE type(e3) = $p0"));

    for tail in ["dedup", "simplePath"] {
        let mut steps = prefix.to_vec();
        steps.extend([step(tail, vec![]), step("count", vec![])]);
        assert!(!compile(&request(steps))
            .unwrap()
            .text
            .contains("collect(ways)"));
    }
}

#[test]
fn where_by_requires_a_single_property_key_and_a_label_predicate() {
    let predicate = Value::Predicate {
        text: false,
        name: "eq".into(),
        args: vec![Value::String("a".into())],
    };
    let property = step("by", vec![Value::String("name".into())]);
    let traversal = Value::Bytecode {
        steps: vec![step("out", vec![])],
        sources: vec![],
    };
    for (where_argument, modulators, message) in [
        (predicate.clone(), vec![step("by", vec![])], "property key"),
        (
            predicate,
            vec![property.clone(), property.clone()],
            "only one by()",
        ),
        (traversal, vec![property], "label predicate"),
    ] {
        let mut steps = vec![
            step("V", vec![]),
            step("as", vec![Value::String("a".into())]),
            step("out", vec![]),
            step("where", vec![where_argument]),
        ];
        steps.extend(modulators);
        let error = compile(&request(steps)).unwrap_err();
        assert!(error.0.contains(message), "{error}");
    }
}

#[test]
fn enforces_the_shared_nested_traversal_budget() {
    let vertex = step("V", vec![]);
    let identities = |count| vec![step("identity", vec![]); count];
    for extra in [0, 1] {
        let mut comparison = identities(MAX_NESTED_STEPS - 3 + extra);
        comparison.extend([
            step("where", vec![predicate(false, "eq", vec![string("a")])]),
            step("by", vec![string("name")]),
        ]);
        let local = vec![
            vertex.clone(),
            step(
                "local",
                vec![nested(identities(MAX_NESTED_STEPS - 1 + extra))],
            ),
        ];
        let where_by = vec![
            vertex.clone(),
            step("as", vec![string("a")]),
            step("filter", vec![nested(comparison)]),
        ];
        let projection = vec![
            vertex.clone(),
            step("project", vec![string("a")]),
            step("by", vec![nested(identities(MAX_NESTED_STEPS - 1 + extra))]),
        ];
        let inner_repeat = nested(vec![
            step("repeat", vec![nested(identities(MAX_NESTED_STEPS / 2 - 4))]),
            step("times", vec![Value::Int(1)]),
        ]);
        let mut repeat = vec![
            vertex.clone(),
            step("repeat", vec![inner_repeat]),
            step("times", vec![Value::Int(2)]),
        ];
        if extra == 1 {
            // An empty branch costs one step after both iterations used the entire budget.
            repeat.push(step("where", vec![nested(vec![])]));
        }
        for (name, steps) in [
            ("local", local),
            ("where by", where_by),
            ("project", projection),
            ("repeat", repeat),
        ] {
            let compiled = compile(&request(steps));
            if extra == 0 {
                assert!(compiled.is_ok(), "{name}: {compiled:?}");
            } else {
                let message = compiled.unwrap_err().to_string();
                assert!(
                    message.starts_with("Nested traversals are limited to 64 steps"),
                    "{name}: {message}"
                );
            }
        }
    }
}

#[test]
fn rejects_unsupported_property_filter_arguments_and_mutations() {
    for (operator, arguments) in [
        ("hasKey", vec![]),
        ("hasKey", vec![Value::Int(1)]),
        ("hasValue", vec![Value::List(vec![Value::Int(1)])]),
        (
            "hasValue",
            vec![
                Value::Predicate {
                    text: false,
                    name: "gt".into(),
                    args: vec![Value::Int(1)],
                },
                Value::Int(2),
            ],
        ),
    ] {
        let traversal = request(vec![
            step("V", vec![]),
            step("properties", vec![]),
            step(operator, arguments),
        ]);
        assert!(compile(&traversal).unwrap_err().0.contains(operator));
    }
    let drop = request(vec![
        step("V", vec![]),
        step("properties", vec![]),
        step("hasKey", vec![Value::String("name".into())]),
        step("drop", vec![]),
    ]);
    assert!(compile(&drop)
        .unwrap_err()
        .0
        .contains("directly follow properties()"));
}

#[test]
fn compiles_count_with_quoted_label() {
    let request = request(vec![
        step("V", vec![]),
        step("hasLabel", vec![Value::String("Person' MATCH (x)".into())]),
        step("count", vec![]),
    ]);
    let query = compile(&request).unwrap();
    assert_eq!(
        query.text,
        "CYPHER MATCH (v0:`Person' MATCH (x)`) RETURN count(v0)"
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
    assert!(query.text.contains("-[e2:`KNOWS`]->"));
    assert!(query.text.contains("v1.`name` AS result"));
    assert!(query.text.starts_with("CYPHER p0=\"Ada\" p1=10001 "));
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
    assert!(query.text.contains("MATCH (v0)-[e2:`LIKES`]->(v1)"));
    assert!(query.text.contains("WITH id(v1) AS result"));

    let revisit = compile(&request(vec![
        step("V", vec![]),
        step("out", vec![Value::String("KNOWS".into())]),
        step("in", vec![Value::String("KNOWS".into())]),
    ]))
    .unwrap();
    assert!(revisit
        .text
        .contains("MATCH (v0)-[e2:`KNOWS`]->(v1) MATCH (v3)-[e4:`KNOWS`]->(v1)"));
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
    assert!(count.text.ends_with(
        "UNWIND [0] AS barrier WITH result SKIP $p0 LIMIT $p1 RETURN result } RETURN count(result)"
    ));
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
        "MATCH (v0) WITH v0 CALL { WITH v0 WITH v0 MATCH (v0)-[e2:`K`]->(v1) WITH v0, e2, v1 WITH 1 AS u3 UNWIND [0] AS barrier WITH u3 LIMIT 1 RETURN count(*) AS w4 } WITH v0, w4 WHERE w4 > 0 WITH v0, w4 CALL {"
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

/// Carries the number of written elements, so that a truncated result can be recognized.
const MANY_WRITTEN: &str =
    "WITH collect(result) AS results WITH results, size(results) AS total UNWIND results AS result";
const WRITTEN_ENDS: &str =
    "WITH total, result, startNode(result) AS out_vertex, endNode(result) AS in_vertex";

fn returned(columns: &[&str], total: &str) -> String {
    return_with_end_marker(&[columns, &[total]].concat())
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
        format!("CYPHER p0=\"a\\\"b\" p1=1 p2=true MERGE (result:`Person` {{`name`: $p0}}) ON CREATE SET result.`created` = $p1 ON MATCH SET result.`seen` = $p2 {MANY_WRITTEN}{}", returned(VERTEX_COLUMNS, "total"))
    );
    assert!(vertex.has_total);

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
        format!("CYPHER p0=1 p1=2 MATCH (out_vertex), (in_vertex) WHERE id(out_vertex) = $p0 AND id(in_vertex) = $p1 MERGE (out_vertex)-[result:`KNOWS`]->(in_vertex) {MANY_WRITTEN} {WRITTEN_ENDS}{}", returned(EDGE_COLUMNS, "total"))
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
            "MERGE (result {`k`: $p0}) ON CREATE SET result:`vertex` WITH collect",
        ),
        (
            Value::Null,
            Value::Entries(vec![label("P"), pair("k", Value::Int(1))]),
            "MERGE (result) ON CREATE SET result:`P`, result.`k` = $p0 WITH collect",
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
        "WITH e2 AS result, v1 AS in_vertex, v0 AS out_vertex SET result.`a` = $p1, result.`b` = $p2 {MANY_WRITTEN} {WRITTEN_ENDS}{}", returned(EDGE_COLUMNS, "total")
    )), "{}", query.text);
    assert!(query.has_total);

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
            vec![step("unfold", vec![])],
            vec![step("properties", vec![])],
            vec![
                step("fold", vec![]),
                step("skip", vec![Value::Scope(Scope::Local), Value::Int(0)]),
                step("unfold", vec![]),
            ],
        ] {
            assert!(drops_all([vec![source()], steps].concat()));
        }
        for steps in [
            vec![step("order", vec![]), step("by", vec![string("k")])],
            vec![step("properties", vec![string("k")])],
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
    let repeat = || {
        let steps = vec![step("out", vec![])];
        let sources = vec![];
        step("repeat", vec![Value::Bytecode { steps, sources }])
    };
    let (emit, times) = (
        || step("emit", vec![]),
        || step("times", vec![Value::Int(2)]),
    );
    let from_all = |steps| drops_all([vec![step("V", vec![])], steps].concat());
    assert!(from_all(vec![emit(), repeat(), times()]));
    assert!(from_all(vec![times(), emit(), repeat()]));
    assert!(!from_all(vec![repeat(), emit(), times()]));
    assert!(!from_all(vec![repeat(), times()]));
    let nested = |steps| Value::Bytecode {
        steps,
        sources: vec![],
    };
    let identity = || nested(vec![step("identity", vec![])]);
    let out = || nested(vec![step("out", vec![])]);
    let same = || step("repeat", vec![identity()]);
    for modulators in [vec![times()], vec![emit(), times()], vec![times(), emit()]] {
        assert!(from_all([vec![same()], modulators].concat()));
    }
    let has = || nested(vec![step("has", vec![string("a")])]);
    assert!(from_all(vec![same(), step("emit", vec![has()]), times()]));
    let twice = nested(vec![same(), times()]);
    assert!(from_all(vec![
        step("repeat", vec![twice]),
        step("times", vec![Value::Int(1)])
    ]));
    assert!(from_all(vec![step("union", vec![out(), identity()])]));
    assert!(!from_all(vec![step("union", vec![out(), has()])]));
    let local = |steps| step("local", vec![nested(steps)]);
    let limit = |count| step("limit", vec![Value::Int(count)]);
    assert!(from_all(vec![local(vec![])]));
    let none = || nested(vec![step("out", vec![string("NONE")])]);
    let optional = step("optional", vec![none()]);
    assert!(from_all(vec![optional.clone()]));
    assert!(from_all(vec![local(vec![optional])]));
    assert!(from_all(vec![step(
        "coalesce",
        vec![none(), nested(vec![])]
    )]));
    assert!(!from_all(vec![step("coalesce", vec![none(), none()])]));
    assert!(from_all(vec![local(vec![limit(1)])]));
    assert!(!from_all(vec![local(vec![limit(0)])]));
    let range = |low, high| step("range", vec![Value::Int(low), Value::Int(high)]);
    assert!(from_all(vec![local(vec![range(0, 1)])]));
    assert!(from_all(vec![local(vec![range(0, -1)])]));
    assert!(!from_all(vec![local(vec![range(0, 0)])]));
    assert!(!from_all(vec![local(vec![range(1, 2)])]));
    let twice = step("union", vec![nested(vec![]), nested(vec![])]);
    let skip = step("skip", vec![Value::Int(1)]);
    assert!(from_all(vec![local(vec![twice.clone(), range(1, 2)])]));
    assert!(from_all(vec![local(vec![twice.clone(), range(1, -1)])]));
    assert!(from_all(vec![local(vec![twice.clone(), skip.clone()])]));
    assert!(from_all(vec![local(vec![
        local(vec![twice.clone()]),
        skip.clone()
    ])]));
    assert!(!from_all(vec![local(vec![twice.clone(), range(1, 1)])]));
    assert!(!from_all(vec![local(vec![skip.clone()])]));
    assert!(!from_all(vec![twice, skip]));
    assert!(!from_all(vec![range(0, 1)]));
    let scoped = vec![Value::Scope(Scope::Global), Value::Int(0), Value::Int(1)];
    assert!(from_all(vec![local(vec![step("range", scoped)])]));
    let count = || vec![step("out", vec![]), step("count", vec![])];
    assert!(from_all(vec![step(
        "where",
        vec![nested(vec![local(count())])]
    )]));
    let positive = vec![local(count()), step("is", vec![Value::Int(1)])];
    assert!(!from_all(vec![step("where", vec![nested(positive)])]));
    assert!(!from_all(vec![local(vec![step("out", vec![]), limit(1)])]));
    // Each modulator belongs to one repeat().
    assert!(!from_all(vec![same(), emit(), times(), repeat(), times()]));
    let limited = |condition| {
        let limit = vec![step("loops", vec![]), step("is", vec![Value::Int(1)])];
        step(
            "until",
            vec![nested(vec![step("or", vec![condition, nested(limit)])])],
        )
    };
    let label = || nested(vec![step("label", vec![])]);
    let properties = || nested(vec![step("properties", vec![])]);
    let constant = || nested(vec![step("constant", vec![Value::Int(1)])]);
    for condition in [identity(), label(), constant()] {
        let emit = step("emit", vec![condition.clone()]);
        assert!(from_all(vec![emit.clone(), repeat(), times()]));
        assert!(!from_all(vec![repeat(), emit, times()]));
        assert!(from_all(vec![limited(condition.clone()), repeat()]));
        assert!(!from_all(vec![repeat(), limited(condition.clone())]));
        assert!(from_all(vec![step("or", vec![has(), condition.clone()])]));
        assert!(!from_all(vec![step("and", vec![has(), condition])]));
    }
    assert!(!from_all(vec![
        step("emit", vec![has()]),
        repeat(),
        times()
    ]));
    assert!(!from_all(vec![limited(has()), repeat()]));
    // An element can have no properties.
    assert!(compile(&request(vec![
        step("V", vec![]),
        step("where", vec![properties()])
    ]))
    .is_err());
    for operator in ["coalesce", "where", "filter"] {
        assert!(from_all(vec![step(operator, vec![identity()])]));
        assert!(!from_all(vec![step(operator, vec![has()])]));
    }
    // Elements without the property are their own result.
    assert!(from_all(vec![step("optional", vec![has()])]));
    assert!(!from_all(vec![
        emit(),
        repeat(),
        times(),
        repeat(),
        times()
    ]));
    assert!(from_all(vec![
        emit(),
        repeat(),
        times(),
        emit(),
        repeat(),
        times()
    ]));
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
        assert!(!discarded.has_total);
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
    let unsupported = request(vec![step("V", vec![]), step("inject", vec![])]);
    assert_eq!(
        compile(&unsupported).unwrap_err().0,
        "Unsupported traversal step 'inject'"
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
        Value::Map(BTreeMap::from([("g".into(), Value::Int(1))])),
    );
    assert!(compile(&invalid_alias)
        .unwrap_err()
        .0
        .contains("name of a graph"));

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
    assert!(query
        .text
        .contains("ELSE typeOf(result) END AS result_type WITH result RETURN count(result)"));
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
        vec![step("V", vec![]), step("bothV", vec![])],
        vec![step("E", vec![]), step("hasLabel", vec![Value::Int(1)])],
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
        "MATCH (v0)-[e2:`LIKES`]-(v1) UNWIND CASE WHEN id(startNode(e2)) = id(endNode(e2)) THEN [0, 1] ELSE [0] END AS d3 WITH v0, e2, v1 WHERE e2.`weight` = $p0 WITH v0, e2, v1, endNode(e2) AS v4 WITH v4 AS result"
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
fn compiles_comparison_and_combined_predicates() {
    let one = || predicate(false, "gt", vec![Value::Int(1)]);
    let text = |name| predicate(true, name, vec![string("a")]);
    for (filter, expected) in [
        (one(), "v0.`age` > $p0 WITH"),
        (
            predicate(false, "between", vec![Value::Int(1), Value::Int(2)]),
            "(v0.`age` >= $p0 AND v0.`age` < $p1) WITH",
        ),
        (
            predicate(false, "outside", vec![Value::Int(1), Value::Int(2)]),
            "(v0.`age` < $p0 OR v0.`age` > $p1) WITH",
        ),
        (
            predicate(false, "or", vec![one(), text("notContaining")]),
            "(v0.`age` > $p0 OR NOT (v0.`age` CONTAINS $p1)) WITH",
        ),
        (
            predicate(false, "not", vec![one()]),
            "(v0.`age` IS NOT NULL AND NOT coalesce(v0.`age` > $p0, false)) WITH",
        ),
    ] {
        let steps = vec![step("V", vec![]), step("has", vec![string("age"), filter])];
        let query = compile(&request(steps)).unwrap();
        assert!(
            query.text.contains(&format!("WHERE {expected}")),
            "{}",
            query.text
        );
    }
}

#[test]
fn rejects_unsupported_predicate_arguments() {
    let too_many = Value::List((0..129).map(Value::Int).collect());
    for (args, error) in [
        (
            vec![
                string("age"),
                predicate(false, "typeOf", vec![Value::Int(1)]),
            ],
            "Unsupported predicate",
        ),
        (
            vec![string("age"), predicate(false, "gt", vec![Value::Null])],
            "non-null",
        ),
        (
            vec![
                string("age"),
                predicate(false, "between", vec![Value::Int(1)]),
            ],
            "two values",
        ),
        (
            vec![string("age"), predicate(false, "not", vec![Value::Int(1)])],
            "requires predicates",
        ),
        (
            vec![
                string("age"),
                predicate(false, "neq", vec![Value::Double(f64::NAN)]),
            ],
            "non-null",
        ),
        (
            vec![
                string("age"),
                predicate(false, "without", vec![Value::Float(f32::INFINITY)]),
            ],
            "non-null",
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
            "between 1 and 128",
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
        vec![predicate(
            false,
            "not",
            vec![predicate(true, "notContaining", vec![string("1")])],
        )],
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

#[test]
fn compiles_filter_steps() {
    let nested = |steps| Value::Bytecode {
        steps,
        sources: Vec::new(),
    };
    let has_age = || nested(vec![step("has", vec![string("age")])]);
    let above = || vec![predicate(false, "gt", vec![Value::Int(1)])];
    for (steps, expected) in [
        (
            vec![step("has", vec![string("age")])],
            "WHERE v0.`age` IS NOT NULL",
        ),
        (
            vec![step("hasNot", vec![string("age")])],
            "WHERE v0.`age` IS NULL",
        ),
        (
            vec![step(
                "has",
                vec![string("Person"), string("age"), Value::Int(7)],
            )],
            "MATCH (v0:`Person`) WHERE v0.`age` = $p0 WITH",
        ),
        (
            vec![step("values", vec![string("age")]), step("is", above())],
            "WITH v0.`age` AS result WHERE result IS NOT NULL WITH result WHERE result > $p0",
        ),
        (
            vec![step(
                "filter",
                vec![nested(vec![
                    step("values", vec![string("age")]),
                    step("is", above()),
                ])],
            )],
            "WITH v0.`age` AS result WHERE result IS NOT NULL WITH result WHERE result > $p0 WITH result AS",
        ),
        (vec![step("or", vec![has_age(), has_age()])], " > 0 OR "),
    ] {
        let mut traversal = vec![step("V", vec![])];
        traversal.extend(steps);
        let query = compile(&request(traversal)).unwrap();
        assert!(query.text.contains(expected), "{}", query.text);
    }
}

#[test]
fn rejects_unsupported_filter_steps() {
    for (steps, error) in [
        (vec![step("and", vec![])], "infix"),
        (
            vec![step("or", vec![string("age")])],
            "anonymous traversals",
        ),
        (vec![step("filter", vec![])], "one traversal"),
        (vec![step("hasNot", vec![])], "one property key"),
        (vec![step("has", vec![Value::Int(1)])], "must be strings"),
        (vec![step("is", vec![Value::Int(1)])], "single value"),
        (
            vec![step("id", vec![]), step("is", vec![Value::Null])],
            "scalar equality",
        ),
        (
            vec![step(
                "hasLabel",
                vec![predicate(false, "gt", vec![Value::Int(1)])],
            )],
            "non-null",
        ),
        (
            vec![step("has", vec![Value::Token(Token::Id), string("1")])],
            "has(T.id)",
        ),
        (
            vec![step("hasLabel", vec![predicate(false, "and", vec![])])],
            "number of predicates",
        ),
        (
            vec![step(
                "hasLabel",
                vec![predicate(
                    false,
                    "not",
                    vec![predicate(false, "eq", vec![string("a")]); 2],
                )],
            )],
            "number of predicates",
        ),
        (
            vec![step(
                "hasLabel",
                vec![predicate(false, "or", vec![string("a")])],
            )],
            "requires predicates",
        ),
    ] {
        let mut traversal = vec![step("V", vec![])];
        traversal.extend(steps);
        let message = compile(&request(traversal)).unwrap_err().0;
        assert!(message.contains(error), "{message}");
    }
}

#[test]
fn compiles_label_predicates_tokens_and_both_vertices() {
    let person = || vec![string("Person")];
    for (steps, expected) in [
        (
            vec![step("hasLabel", vec![predicate(false, "neq", person())])],
            "WHERE NOT any(label IN labels(v0) WHERE label = $p0) WITH",
        ),
        (
            vec![step(
                "hasLabel",
                vec![predicate(
                    false,
                    "not",
                    vec![predicate(true, "notContaining", person())],
                )],
            )],
            "WHERE any(label IN labels(v0) WHERE label CONTAINS $p0) WITH",
        ),
        (
            vec![step(
                "hasLabel",
                vec![predicate(
                    false,
                    "and",
                    vec![
                        predicate(false, "gt", vec![string("F")]),
                        predicate(false, "neq", person()),
                        predicate(false, "lt", vec![string("P")]),
                    ],
                )],
            )],
            "WHERE (any(label IN labels(v0) WHERE (label > $p0 AND label < $p1)) AND NOT any(label IN labels(v0) WHERE label = $p2)) WITH",
        ),
        (
            // The Java driver sends not(a and b) this way.
            vec![step(
                "hasLabel",
                vec![predicate(
                    false,
                    "or",
                    vec![
                        predicate(false, "not", vec![predicate(false, "gt", vec![string("F")])]),
                        predicate(false, "not", vec![predicate(false, "lt", vec![string("P")])]),
                    ],
                )],
            )],
            "WHERE NOT any(label IN labels(v0) WHERE (label > $p0 AND label < $p1)) WITH",
        ),
        (
            vec![step(
                "has",
                vec![Value::Token(Token::Label), string("Person")],
            )],
            "MATCH (v0:`Person`) WITH",
        ),
        (
            vec![step("has", vec![Value::Token(Token::Id), Value::Int(7)])],
            "WHERE id(v0) = $p0 WITH",
        ),
        (
            vec![step("outE", vec![]), step("bothV", vec![])],
            "UNWIND [0, 1] AS d3 WITH v0, e2, v1, d3, CASE d3 WHEN 0 THEN v0 ELSE v1 END AS v4 ",
        ),
        (
            vec![step("values", vec![])],
            "UNWIND [property_key IN keys(v0) | v0[property_key]] AS result",
        ),
    ] {
        let mut traversal = vec![step("V", vec![])];
        traversal.extend(steps);
        let query = compile(&request(traversal)).unwrap();
        assert!(query.text.contains(expected), "{}", query.text);
    }
}

#[test]
fn sorts_only_the_first_rows_for_small_limits() {
    let sorted = "ORDER BY id(v0)";
    let barrier = "WITH v0 UNWIND [0] AS barrier WITH v0 ";
    for (window, expected) in [
        (
            step("limit", vec![Value::Long(1000)]),
            format!("{barrier}{sorted} LIMIT $p0 WITH v0 "),
        ),
        (
            step("range", vec![Value::Long(990), Value::Long(1000)]),
            format!("{barrier}{sorted} SKIP $p0 LIMIT $p1 WITH v0 "),
        ),
        (
            step("limit", vec![Value::Long(1001)]),
            format!("WITH v0 {sorted} WITH v0 {barrier}LIMIT $p0 WITH v0 "),
        ),
        (
            step("skip", vec![Value::Long(1)]),
            format!("WITH v0 {sorted} WITH v0 {barrier}SKIP $p0 WITH v0 "),
        ),
        (
            step("identity", vec![]),
            format!("MATCH (v0) WITH v0 {sorted} WITH v0 WITH v0 AS result"),
        ),
    ] {
        let query = compile(&request(vec![
            step("V", vec![]),
            step("order", vec![]),
            window,
        ]))
        .unwrap();
        assert!(query.text.contains(&expected), "{}", query.text);
    }

    let count = compile(&request(vec![
        step("V", vec![]),
        step("order", vec![]),
        step("count", vec![]),
    ]))
    .unwrap();
    assert!(!count.text.contains("ORDER BY"), "{}", count.text);
}

#[test]
fn deeply_nested_label_predicates_compile_quickly() {
    // Each level must not double the work.
    let mut nested = predicate(false, "eq", vec![string("A")]);
    for level in 0..50 {
        let joint = if level % 2 == 0 { "and" } else { "or" };
        let other = predicate(false, "eq", vec![string("B")]);
        nested = predicate(false, joint, vec![nested, other]);
    }
    let query = compile(&request(vec![
        step("V", vec![]),
        step("hasLabel", vec![nested]),
    ]));
    assert!(query.is_ok(), "{query:?}");
}

#[test]
fn compiles_fold_and_reductions() {
    let values = |last: Instruction| {
        let name = Value::String("age".into());
        vec![step("V", vec![]), step("values", vec![name]), last]
    };
    let fold = compile(&request(vec![step("V", vec![]), step("fold", vec![])])).unwrap();
    assert!(fold.output == Output::List && fold.has_end_marker);
    assert_eq!(fold.kind, ResultKind::Vertex);
    // The limit applies to the elements of the list.
    assert!(fold.text.contains("LIMIT $p0") && fold.text.starts_with("CYPHER p0=10001 "));

    for (name, reduce, column) in [
        ("sum", Reduce::Sum, "sum(whole % 4194304)"),
        ("mean", Reduce::Mean, "sum(whole / 17592186044416)"),
        ("min", Reduce::Min, "min(result), toJSON(min(result))"),
        ("max", Reduce::Max, "max(result), toJSON(max(result))"),
    ] {
        let query = compile(&request(values(step(name, vec![])))).unwrap();
        assert_eq!(query.kind, ResultKind::Reduce(reduce));
        assert!(
            !query.has_end_marker && query.text.contains(column),
            "{}",
            query.text
        );

        let discarded = [values(step(name, vec![])), vec![step("discard", vec![])]].concat();
        let discarded = compile(&request(discarded)).unwrap();
        assert_eq!(discarded.kind, ResultKind::Reduce(reduce));
        assert_eq!(discarded.output, Output::Nothing);
        let with_scope = values(step(name, vec![Value::Long(1)]));
        assert!(compile(&request(with_scope)).is_err());
        assert!(compile(&request(vec![step("V", vec![]), step(name, vec![])])).is_err());
        let followed = [values(step(name, vec![])), vec![step("count", vec![])]].concat();
        assert!(compile(&request(followed)).is_err());
    }
    let discarded = vec![
        step("V", vec![]),
        step("fold", vec![]),
        step("discard", vec![]),
    ];
    let discarded = compile(&request(discarded)).unwrap();
    assert_eq!(
        (discarded.kind, discarded.output),
        (ResultKind::Empty, Output::Nothing)
    );
}

#[test]
fn compiles_maps_in_by() {
    let by = |steps| {
        let nested = Value::Bytecode {
            steps,
            sources: vec![],
        };
        step("by", vec![nested])
    };
    let map = |operator: &str| step(operator, vec![]);
    let compiled = |start: &str, last: Vec<Instruction>| {
        compile(&request([vec![step(start, vec![])], last].concat()))
    };
    let project = || step("project", vec![string("a")]);
    for (start, operator, tag) in [
        ("V", "valueMap", "[5, 0, "),
        ("E", "valueMap", "[5, 1, "),
        ("V", "elementMap", "[6, 0, "),
        ("E", "elementMap", "[6, 1, "),
    ] {
        for end in [vec![], vec![step("fold", vec![])]] {
            let steps = [vec![map(operator)], end].concat();
            let query = compiled(start, vec![project(), by(steps)]).unwrap();
            assert_eq!(query.kind, ResultKind::Select);
            assert!(query.text.contains(tag), "{}", query.text);
        }
    }
    let values = || step("select", vec![Value::Column(Column::Values)]);
    let unfold = || step("unfold", vec![]);
    let maps = || vec![project(), by(vec![map("valueMap")])];
    let keys = || step("select", vec![Value::Column(Column::Keys)]);
    let count_maps = || by(vec![map("valueMap"), step("count", vec![])]);
    for steps in [
        [maps(), vec![values(), unfold()]].concat(),
        // No maps are left here.
        [maps(), vec![keys(), unfold(), step("dedup", vec![])]].concat(),
        vec![project(), count_maps(), step("dedup", vec![])],
        vec![step("groupCount", vec![]), count_maps()],
    ] {
        compiled("V", steps.clone()).unwrap_or_else(|error| panic!("{steps:?}: {error}"));
    }
    for steps in [
        [maps(), vec![values(), unfold(), unfold()]].concat(),
        [maps(), vec![step("dedup", vec![])]].concat(),
        vec![step("group", vec![]), by(vec![map("valueMap")])],
        vec![
            step("groupCount", vec![]),
            by(vec![map("elementMap"), step("fold", vec![])]),
        ],
        vec![project(), by(vec![map("valueMap"), step("out", vec![])])],
        vec![project(), by(vec![step("id", vec![]), map("valueMap")])],
        vec![
            project(),
            by(vec![step("valueMap", vec![Value::Boolean(true)])]),
        ],
    ] {
        assert!(compiled("V", steps.clone()).is_err(), "{steps:?}");
    }
}

#[test]
fn compiles_project_with_nested_traversals() {
    let nested = |steps| Value::Bytecode {
        steps,
        sources: vec![],
    };
    let by = |value: Value| step("by", vec![value]);
    let project = |keys: &[&str]| step("project", keys.iter().map(|key| string(key)).collect());
    let query = compile(&request(vec![
        step("V", vec![]),
        step("order", vec![]),
        step("limit", vec![Value::Long(5)]),
        project(&["name", "friends", "first"]),
        by(string("name")),
        by(nested(vec![step("out", vec![]), step("count", vec![])])),
        by(nested(vec![step("out", vec![])])),
    ]))
    .unwrap();
    assert_eq!(query.kind, ResultKind::Select);
    for part in [
        "CASE WHEN v0.`name` IS NOT NULL THEN [2, v0.`name`] END",
        "RETURN count(object) AS ",
        "LIMIT 1 RETURN collect(object) AS ",
        // The subqueries come after the limit, and the order is restored after them.
        "ORDER BY id(v0) WITH v0",
    ] {
        assert!(query.text.contains(part), "{part}: {}", query.text);
    }

    let fold = nested(vec![step("out", vec![]), step("fold", vec![])]);
    let lists = vec![
        step("V", vec![]),
        project(&["a"]),
        by(fold),
        step("dedup", vec![]),
    ];
    let query = compile(&request(lists.clone())).unwrap();
    // The lists are cut only after dedup() has compared them.
    let (compared, returned) = query.text.split_once("DISTINCT result").unwrap();
    assert!(!compared.contains("LIMIT") && returned.contains("[3, entry[1][1][0..$p1]]"));
    assert!(
        query.text.starts_with("CYPHER p0=\"a\" p1=10001 "),
        "{}",
        query.text
    );
    let count = compile(&request([lists, vec![step("count", vec![])]].concat())).unwrap();
    assert!(!count.text.contains("[0..$p"));

    for steps in [
        vec![project(&[])],
        vec![project(&["a", "a"])],
        vec![step("project", vec![Value::Long(1)])],
        vec![project(&["a"]), by(string("x")), by(string("y"))],
        vec![project(&["a"]), by(nested(vec![step("order", vec![])]))],
        vec![step("id", vec![]), project(&["a"])],
    ] {
        let steps = [vec![step("V", vec![])], steps].concat();
        assert!(compile(&request(steps.clone())).is_err(), "{steps:?}");
    }
}

#[test]
fn compiles_group_and_group_count() {
    let nested = |steps| Value::Bytecode {
        steps,
        sources: vec![],
    };
    let by = |value: Value| step("by", vec![value]);
    let label = || by(Value::Token(Token::Label));
    let on_vertices =
        |steps: Vec<Instruction>| compile(&request([vec![step("V", vec![])], steps].concat()));
    let count = || nested(vec![step("count", vec![])]);
    let out = |last| nested(vec![step("out", vec![]), step(last, vec![])]);
    for (steps, part) in [
        (
            vec![step("groupCount", vec![]), label()],
            "WITH [[2, key], [2, total]] AS result",
        ),
        (
            vec![step("group", vec![]), label(), by(count())],
            "WITH [[2, key], [2, total]] AS result",
        ),
        (
            vec![step("group", vec![]), label(), by(out("count"))],
            "toInteger(sum(value[1]))",
        ),
        (
            vec![step("group", vec![]), label(), by(out("fold"))],
            "WHEN 0 THEN [null] ELSE result[1][1] END",
        ),
        (
            vec![step("group", vec![])],
            "[result[1][0], result[1][1][0..$p0]]",
        ),
        (
            vec![step("group", vec![]), by(string("k"))],
            "WHERE v0.`k` IS NOT NULL",
        ),
        (vec![step("group", vec![]), by(out("count"))], "IS NOT NULL"),
        (
            vec![step("id", vec![]), step("groupCount", vec![])],
            "WITH [[2, key], [2, total]] AS result",
        ),
    ] {
        let query = on_vertices(steps).unwrap();
        assert_eq!((query.kind, query.output), (ResultKind::Entry, Output::Map));
        // The type keeps keys such as 1 and 1.0 apart.
        assert!(
            query
                .text
                .contains("ELSE typeOf(result[0][1]) END END AS key_type")
                || query.text.contains("ELSE typeOf(result) END AS key_type")
        );
        assert!(
            query.has_end_marker && query.text.contains(part),
            "{part}: {}",
            query.text
        );
    }

    for steps in [
        vec![step("group", vec![string("x")])],
        vec![step("group", vec![]), label(), label(), label()],
        vec![step("groupCount", vec![]), label(), label()],
        vec![
            step("group", vec![]),
            label(),
            by(nested(vec![step("out", vec![])])),
        ],
        // Elements and lists cannot be reduced.
        vec![step("group", vec![]), label(), by(out("sum"))],
        vec![
            step("group", vec![]),
            label(),
            by(nested(vec![step("sum", vec![])])),
        ],
        vec![
            step("group", vec![]),
            label(),
            by(nested(vec![
                step("values", vec![string("k")]),
                step("sum", vec![Value::Scope(Scope::Local)]),
            ])),
        ],
        vec![step("id", vec![]), step("group", vec![]), label()],
        vec![step("valueMap", vec![]), step("groupCount", vec![])],
        vec![step("dedup", vec![]), step("group", vec![])],
        vec![step("groupCount", vec![]), step("count", vec![])],
    ] {
        assert!(on_vertices(steps.clone()).is_err(), "{steps:?}");
    }
}

#[test]
fn reduces_the_values_of_groups() {
    let compiled = |before: Vec<Instruction>, reducer: &str, after: Vec<Instruction>| {
        let values = [before, vec![step(reducer, vec![])]].concat();
        let steps = [
            vec![
                step("V", vec![]),
                step("group", vec![]),
                step("by", vec![string("team")]),
                step(
                    "by",
                    vec![Value::Bytecode {
                        steps: values,
                        sources: vec![],
                    }],
                ),
            ],
            after,
        ]
        .concat();
        compile(&request(steps)).unwrap()
    };
    let values = || step("values", vec![string("age")]);
    for (reducer, part) in [
        (
            "sum",
            "sum(CASE WHEN typeOf(value[1]) = 'Integer' THEN value[1] END % 4194304)",
        ),
        ("mean", ") / total] END AS object"),
        ("min", "min(value[1]) AS value WHERE total > 0"),
        ("max", "max(value[1]) AS value WHERE total > 0"),
    ] {
        let property = compiled(vec![values()], reducer, vec![]);
        assert_eq!(
            (property.kind, property.output),
            (ResultKind::Entry, Output::Map)
        );
        assert!(property.text.contains(part), "{}", property.text);
        // A property needs no subquery for each element.
        assert!(!property.text.contains("CALL {"), "{}", property.text);
        // A value that cannot be computed fails the query, whatever follows.
        assert!(
            property.text.contains(&format!("THEN '{FAILURE}")),
            "{}",
            property.text
        );

        let traversal = compiled(vec![step("out", vec![]), values()], reducer, vec![]);
        assert!(traversal.text.contains("CALL {") && traversal.text.contains(part));

        // iterate() still runs the reduction, because it can fail.
        let discarded = compiled(vec![values()], reducer, vec![step("discard", vec![])]);
        assert!(discarded.text.contains(part), "{}", discarded.text);
        assert_eq!(discarded.output, Output::Nothing);
    }
}

#[test]
fn rejects_repeated_scopes() {
    let one = || Value::Int(1);
    for (operator, args) in [
        ("count", vec![]),
        ("order", vec![]),
        ("limit", vec![one()]),
        ("range", vec![one(), one()]),
        ("skip", vec![one()]),
        ("tail", vec![one()]),
    ] {
        for first in [Scope::Global, Scope::Local] {
            for second in [Scope::Global, Scope::Local] {
                // Many are enough to overflow the stack with a call for each.
                for count in [1, 200_000] {
                    let mut scopes = vec![Value::Scope(second); count];
                    scopes.insert(0, Value::Scope(first));
                    scopes.extend(args.clone());
                    for before in [vec![], vec![step("fold", vec![])]] {
                        let steps = [
                            vec![step("V", vec![])],
                            before,
                            vec![step(operator, scopes.clone())],
                        ]
                        .concat();
                        assert!(compile(&request(steps)).is_err(), "{operator}");
                    }
                }
            }
        }
    }
}

#[test]
fn compiles_steps_on_collections() {
    let local = |operator, args: Vec<Value>| {
        step(operator, [vec![Value::Scope(Scope::Local)], args].concat())
    };
    let column = |column| step("select", vec![Value::Column(column)]);
    let by = |args: Vec<Value>| step("by", args);
    let fold = || step("fold", vec![]);
    let unfold = || step("unfold", vec![]);
    let names = || step("values", vec![string("name")]);
    let counts = || vec![step("groupCount", vec![]), by(vec![string("name")])];
    let groups = || vec![step("group", vec![]), by(vec![string("name")])];
    let traversal = |steps: Vec<Instruction>| [vec![step("V", vec![])], steps].concat();
    let text = |steps| compile(&request(traversal(steps))).unwrap().text;

    // A local step on the only list is the global step on its elements.
    for (on_list, on_elements) in [
        (vec![fold(), unfold()], vec![]),
        (
            vec![names(), fold(), unfold(), fold()],
            vec![names(), fold()],
        ),
        (
            vec![fold(), local("count", vec![])],
            // identity() keeps this off the shorter query for counting all elements.
            vec![step("identity", vec![]), step("count", vec![])],
        ),
        (
            vec![
                names(),
                fold(),
                local("order", vec![]),
                by(vec![Value::Order(Order::Desc)]),
            ],
            vec![
                names(),
                step("order", vec![]),
                by(vec![Value::Order(Order::Desc)]),
                fold(),
            ],
        ),
        (
            vec![fold(), local("limit", vec![Value::Int(2)])],
            vec![step("limit", vec![Value::Int(2)])],
        ),
        (
            vec![step(
                "limit",
                vec![Value::Scope(Scope::Global), Value::Int(2)],
            )],
            vec![step("limit", vec![Value::Int(2)])],
        ),
    ] {
        assert_eq!(text(on_list), text(on_elements));
    }

    for (steps, kind, output) in [
        (
            [counts(), vec![unfold()]].concat(),
            ResultKind::Entry,
            Output::Rows,
        ),
        (
            [counts(), vec![local("count", vec![])]].concat(),
            ResultKind::Scalar,
            Output::Rows,
        ),
        (
            [counts(), vec![column(Column::Keys)]].concat(),
            ResultKind::Property,
            Output::Set,
        ),
        (
            [counts(), vec![column(Column::Values)]].concat(),
            ResultKind::Property,
            Output::List,
        ),
        (
            [groups(), vec![column(Column::Values)]].concat(),
            ResultKind::Object,
            Output::List,
        ),
        (
            [groups(), vec![unfold(), column(Column::Values)]].concat(),
            ResultKind::Object,
            Output::Rows,
        ),
        (
            [counts(), vec![column(Column::Keys), local("order", vec![])]].concat(),
            ResultKind::Property,
            Output::List,
        ),
    ] {
        let query = compile(&request(traversal(steps.clone()))).unwrap();
        assert_eq!((query.kind, query.output), (kind, output), "{steps:?}");
    }

    // Earlier orders break ties in later ones.
    let order = |column| vec![local("order", vec![]), by(vec![Value::Column(column)])];
    let ordered = text([counts(), order(Column::Keys), order(Column::Values)].concat());
    let last = ordered.rsplit("ORDER BY ").next().unwrap();
    assert!(last.find("result[1][1]").unwrap() < last.find("result[0][1]").unwrap());

    // Lists from group() are cut only on return, so that later steps see all elements.
    let cut = "[0..$p";
    let elements = [groups(), vec![column(Column::Values), unfold(), unfold()]].concat();
    assert!(text(groups()).contains(cut));
    assert!(!text([elements, vec![step("count", vec![])]].concat()).contains(cut));

    for steps in [
        vec![local("count", vec![])],
        vec![unfold(), local("order", vec![])],
        vec![step("valueMap", vec![]), unfold()],
        vec![names(), column(Column::Keys)],
        vec![fold(), step("count", vec![])],
        vec![fold(), column(Column::Keys)],
        vec![step("count", vec![]), unfold()],
        vec![
            step("as", vec![string("a")]),
            fold(),
            unfold(),
            step("select", vec![string("a")]),
        ],
        vec![fold(), unfold(), step("path", vec![])],
        [counts(), vec![local("order", vec![])]].concat(),
        [
            groups(),
            vec![
                local("order", vec![]),
                by(vec![Value::Column(Column::Values)]),
            ],
        ]
        .concat(),
        [groups(), vec![unfold(), step("dedup", vec![])]].concat(),
        [groups(), vec![unfold(), unfold()]].concat(),
    ] {
        assert!(
            compile(&request(traversal(steps.clone()))).is_err(),
            "{steps:?}"
        );
    }
}

#[test]
fn compiles_coalesce_optional_and_constant() {
    let nested = |steps| Value::Bytecode {
        steps,
        sources: vec![],
    };
    let out = || nested(vec![step("out", vec![])]);
    let name = || nested(vec![step("values", vec![string("name")])]);
    let constant = || step("constant", vec![string("none")]);
    let on_vertices =
        |steps: Vec<Instruction>| compile(&request([vec![step("V", vec![])], steps].concat()));

    // Each traversal runs only if the earlier ones have no results.
    let query = on_vertices(vec![step(
        "coalesce",
        vec![
            name(),
            nested(vec![step("id", vec![])]),
            nested(vec![constant()]),
        ],
    )])
    .unwrap();
    assert_eq!(query.kind, ResultKind::Property);
    for guard in [
        "WHERE size(w2) = 0",
        "WHERE size(w2) = 0 AND size(w3) = 0",
        "UNWIND w2 + w3 + w4 AS row",
    ] {
        assert!(query.text.contains(guard), "{guard}: {}", query.text);
    }
    let optional = on_vertices(vec![step("optional", vec![out()])]).unwrap();
    let coalesce = on_vertices(vec![step("coalesce", vec![out(), nested(vec![])])]).unwrap();
    assert_eq!(optional, coalesce);
    assert_eq!(optional.kind, ResultKind::Vertex);

    // Nesting does not multiply the query.
    let mut chain = out();
    for _ in 0..14 {
        chain = nested(vec![step("out", vec![]), step("optional", vec![chain])]);
    }
    let query = on_vertices(vec![step("optional", vec![chain])]).unwrap();
    assert_eq!(query.text.matches("collect(").count(), 30);

    let query = on_vertices(vec![step("values", vec![string("name")]), constant()]).unwrap();
    assert!(query
        .text
        .contains("WHERE result IS NOT NULL WITH $p0 AS result"));

    for steps in [
        vec![step("coalesce", vec![])],
        vec![step("coalesce", vec![out(), name()])],
        vec![step("coalesce", vec![string("name")])],
        vec![step("optional", vec![])],
        vec![step("optional", vec![name()])],
        vec![step("optional", vec![out(), out()])],
        vec![step("order", vec![]), step("optional", vec![out()])],
        vec![step("optional", vec![out()]), step("path", vec![])],
        vec![step("constant", vec![])],
        vec![step("constant", vec![Value::Null])],
        vec![constant(), step("drop", vec![])],
    ] {
        assert!(on_vertices(steps.clone()).is_err(), "{steps:?}");
    }
}

#[test]
fn compiles_properties() {
    let properties =
        |keys: &[&str]| step("properties", keys.iter().map(|key| string(key)).collect());
    let drop = || step("drop", vec![]);
    let on = |source: &str, steps: Vec<Instruction>| {
        compile(&request([vec![step(source, vec![])], steps].concat()))
    };
    let query = on("V", vec![properties(&["a", "b"])]).unwrap();
    assert_eq!(query.kind, ResultKind::Properties { edge: false });
    assert!(query
        .text
        .contains("[key IN [$p0, $p1] WHERE v0[key] IS NOT NULL | [id(v0), key, v0[key]]]"));
    let query = on("E", vec![properties(&[])]).unwrap();
    assert_eq!(query.kind, ResultKind::Properties { edge: true });
    let query = on("V", vec![properties(&[]), step("key", vec![])]).unwrap();
    assert_eq!(query.kind, ResultKind::Property);

    assert!(on("V", vec![properties(&["a`b"])]).is_ok());

    let query = on("V", vec![properties(&["a", "b"]), drop()]).unwrap();
    assert!(query.is_write && query.kind == ResultKind::Empty);
    assert!(
        query.text.ends_with(" SET v0.`a` = NULL, v0.`b` = NULL"),
        "{}",
        query.text
    );
    let has = step("has", vec![string("a")]);
    let query = on("V", vec![has, properties(&[]), drop()]).unwrap();
    assert!(query.text.ends_with(" SET v0 = {}"), "{}", query.text);

    for steps in [
        vec![properties(&["a`b"]), drop()],
        vec![step("properties", vec![Value::Int(1)])],
        vec![properties(&[]), step("limit", vec![Value::Int(1)]), drop()],
        vec![properties(&[]), step("value", vec![]), drop()],
        vec![properties(&[]), step("properties", vec![])],
        vec![properties(&[]), step("order", vec![])],
        vec![step("values", vec![]), step("key", vec![])],
        vec![step("key", vec![])],
    ] {
        assert!(on("V", steps.clone()).is_err(), "{steps:?}");
    }
}

#[test]
fn compiles_tail_after_order() {
    let tail = |args: Vec<Value>| step("tail", args);
    let order = || step("order", vec![]);
    let names = || step("values", vec![string("name")]);
    let on_vertices =
        |steps: Vec<Instruction>| compile(&request([vec![step("V", vec![])], steps].concat()));
    // The first rows in reverse order, and then the original order.
    let text = on_vertices(vec![order(), tail(vec![Value::Int(2)])])
        .unwrap()
        .text;
    assert!(
        text.contains("ORDER BY id(v0) DESC LIMIT $p0 WITH v0 WITH v0 ORDER BY id(v0) WITH v0"),
        "{text}"
    );
    // Steps in between keep the order, but do not leave anything to sort by.
    let text = on_vertices(vec![order(), names(), tail(vec![])])
        .unwrap()
        .text;
    assert!(
        text.contains("collect([result]) AS rows UNWIND rows[$p0..] AS row WITH row[0] AS result"),
        "{text}"
    );
    assert!(text.starts_with("CYPHER p0=-1 "), "{text}");
    let limited = vec![order(), step("limit", vec![Value::Int(3)]), tail(vec![])];
    assert!(on_vertices(limited).unwrap().text.contains("rows[$p1..]"));
    let local = tail(vec![Value::Scope(Scope::Local)]);
    assert!(on_vertices(vec![step("fold", vec![]), local]).is_ok());
    let none = on_vertices(vec![order(), tail(vec![Value::Int(0)])])
        .unwrap()
        .text;
    assert!(
        none.contains("LIMIT $p") && !none.contains("collect("),
        "{none}"
    );

    for steps in [
        vec![tail(vec![])],
        vec![names(), tail(vec![Value::Int(1)])],
        vec![order(), tail(vec![Value::Int(-1)])],
        vec![order(), tail(vec![Value::Int(10_001)])],
        vec![order(), tail(vec![string("x")])],
        vec![step("limit", vec![Value::Int(2)]), tail(vec![])],
        vec![step("skip", vec![Value::Int(2)]), names(), tail(vec![])],
        vec![step("fold", vec![]), tail(vec![])],
        vec![
            order(),
            step("groupCount", vec![]),
            step("unfold", vec![]),
            tail(vec![]),
        ],
        vec![tail(vec![Value::Scope(Scope::Local)])],
    ] {
        assert!(on_vertices(steps.clone()).is_err(), "{steps:?}");
    }
}

#[test]
fn compiles_repeat_and_path_filters() {
    let nested = |steps| Value::Bytecode {
        steps,
        sources: vec![],
    };
    let out = || step("out", vec![]);
    let times = |count| step("times", vec![Value::Int(count)]);
    let repeat = |steps| step("repeat", vec![nested(steps)]);
    let simple = || step("simplePath", vec![]);
    let cyclic = || step("cyclicPath", vec![]);
    let on_vertices =
        |steps: Vec<Instruction>| compile(&request([vec![step("V", vec![])], steps].concat()));
    let text = |steps| on_vertices(steps).unwrap().text;

    // A loop is the same as writing its steps several times.
    let labeled = || vec![out(), step("as", vec![string("a")])];
    for (looped, written) in [
        (
            vec![repeat(vec![out()]), times(3)],
            vec![out(), out(), out()],
        ),
        (
            vec![times(2), repeat(vec![out()]), out()],
            vec![out(), out(), out()],
        ),
        (
            vec![repeat(vec![repeat(vec![out()]), times(2)]), times(2)],
            vec![out(), out(), out(), out()],
        ),
        (
            vec![repeat(labeled()), times(2), step("path", vec![])],
            [labeled(), labeled(), vec![step("path", vec![])]].concat(),
        ),
        (vec![repeat(vec![]), times(2)], vec![]),
    ] {
        assert_eq!(text(looped), text(written));
    }
    let where_ = |steps| step("where", vec![nested(steps)]);
    assert_eq!(
        text(vec![where_(vec![repeat(vec![out()]), times(2)])])
            .matches("MATCH")
            .count(),
        3
    );

    // Each loop compares only the elements that earlier ones have not compared.
    let query = text(vec![repeat(vec![out(), simple()]), times(3)]);
    assert_eq!(query.matches(" <> ").count(), 6);
    let query = text(vec![out(), out(), cyclic()]);
    assert!(
        query.contains("(id(v0) = id(v1) OR id(v0) = id(v3) OR id(v1) = id(v3))"),
        "{query}"
    );
    assert!(text(vec![cyclic()]).contains("WHERE false"));
    assert!(!text(vec![simple()]).contains("WHERE"));

    let union = || step("union", vec![nested(vec![out()])]);
    for steps in [
        vec![repeat(vec![out()])],
        vec![times(2)],
        vec![repeat(vec![out()]), times(0)],
        vec![repeat(vec![out()]), times(11)],
        vec![repeat(vec![repeat(vec![out()]), times(4)]), times(3)],
        vec![
            repeat(vec![where_(vec![repeat(vec![out()]), times(4)])]),
            times(3),
        ],
        vec![
            repeat(vec![out(), out(), out(), out(), out(), out()]),
            times(10),
        ],
        vec![
            step("repeat", vec![string("a"), nested(vec![out()])]),
            times(2),
        ],
        vec![repeat(vec![step("order", vec![])]), times(1)],
        vec![repeat(vec![step("limit", vec![Value::Int(1)])]), times(1)],
        vec![repeat(vec![step("dedup", vec![])]), times(1)],
        vec![repeat(vec![step("drop", vec![])]), times(1)],
        vec![repeat(vec![step("id", vec![])]), times(2)],
        vec![step("order", vec![]), repeat(vec![out()]), times(2)],
        vec![union(), simple()],
        vec![repeat(vec![union(), simple()]), times(1)],
        vec![where_(vec![out(), simple()])],
        vec![where_(vec![
            repeat(vec![step("as", vec![string("a")])]),
            times(1),
        ])],
        vec![step("id", vec![]), cyclic()],
        vec![step("simplePath", vec![string("a")])],
    ] {
        assert!(on_vertices(steps.clone()).is_err(), "{steps:?}");
    }
}

#[test]
fn compiles_emit_and_until() {
    let nested = |steps| Value::Bytecode {
        steps,
        sources: vec![],
    };
    let out = || step("out", vec![]);
    let has = || step("has", vec![string("name"), string("x")]);
    let times = |count| step("times", vec![Value::Int(count)]);
    let repeat = |steps| step("repeat", vec![nested(steps)]);
    let emit = || step("emit", vec![]);
    let limit = |count| vec![step("loops", vec![]), step("is", vec![Value::Int(count)])];
    let until = |steps| step("until", vec![nested(steps)]);
    let or = |terms: Vec<Vec<Instruction>>| step("or", terms.into_iter().map(nested).collect());
    let path = || step("path", vec![]);
    let by = |key| step("by", vec![string(key)]);
    let on_vertices =
        |steps: Vec<Instruction>| compile(&request([vec![step("V", vec![])], steps].concat()));
    let text = |steps| on_vertices(steps).unwrap().text;

    // Only a limit is the same as times().
    assert_eq!(
        text(vec![repeat(vec![out()]), until(limit(3))]),
        text(vec![repeat(vec![out()]), times(3)])
    );
    // Both forms of or() are the same.
    let infix = [vec![has(), step("or", vec![])], limit(3)].concat();
    assert_eq!(
        text(vec![repeat(vec![out()]), until(infix)]),
        text(vec![
            repeat(vec![out()]),
            until(vec![or(vec![vec![has()], limit(3)])])
        ])
    );
    for steps in [
        vec![times(1), repeat(vec![step("outE", vec![])]), emit()],
        vec![
            repeat(vec![out()]),
            step("emit", vec![nested(vec![has()])]),
            times(1),
        ],
    ] {
        assert!(on_vertices(steps.clone()).is_ok(), "{steps:?}");
    }
    // Checking a condition does not count its steps twice.
    let long = step("emit", vec![nested(vec![has(); 31])]);
    assert!(on_vertices(vec![times(1), repeat(vec![out()]), long.clone()]).is_ok());
    assert!(on_vertices(vec![long, repeat(vec![out()]), times(1)]).is_ok());
    let unsupported = or(vec![vec![step("order", vec![])], limit(1)]);
    let steps = vec![emit(), repeat(vec![out()]), until(vec![unsupported])];
    assert!(on_vertices(steps).is_err());
    // Every loop is compiled once, and starts from the results of the one before.
    let query = text(vec![repeat(vec![out()]), emit(), times(4)]);
    assert_eq!(query.matches("]->(").count(), 4);
    assert_eq!(query.matches("collect(").count(), 4);
    let query = text(vec![emit(), repeat(vec![out()]), times(4)]);
    assert_eq!(query.matches("collect(").count(), 5);

    for steps in [
        vec![repeat(vec![out()]), emit(), times(2), path(), by("name")],
        vec![
            repeat(vec![step("outE", vec![]), step("inV", vec![])]),
            emit(),
            times(2),
            out(),
            path(),
            by("a"),
            by("b"),
        ],
        vec![
            repeat(vec![out()]),
            emit(),
            times(2),
            path(),
            by("a"),
            by("b"),
        ],
        vec![
            repeat(vec![out()]),
            times(2),
            emit(),
            repeat(vec![out()]),
            times(2),
        ],
        vec![step(
            "where",
            vec![nested(vec![emit(), repeat(vec![out()]), times(2)])],
        )],
        vec![
            repeat(vec![repeat(vec![out()]), emit(), times(2)]),
            emit(),
            times(2),
            step("simplePath", vec![]),
            path(),
        ],
    ] {
        assert!(on_vertices(steps.clone()).is_ok(), "{steps:?}");
    }
    let label = || step("as", vec![string("a")]);
    for steps in [
        vec![repeat(vec![out()]), emit()],
        vec![emit()],
        vec![until(limit(2))],
        vec![until(limit(2)), times(2), repeat(vec![out()])],
        vec![repeat(vec![out()]), until(vec![has()])],
        vec![repeat(vec![out()]), until(vec![has()]), times(2)],
        vec![
            repeat(vec![out()]),
            until(vec![or(vec![vec![has()], vec![has()]])]),
        ],
        vec![
            repeat(vec![out()]),
            until(vec![or(vec![limit(2), limit(3)])]),
        ],
        vec![
            repeat(vec![out()]),
            until(vec![or(vec![limit(2), vec![or(vec![limit(3)])]])]),
        ],
        vec![repeat(vec![out()]), until(limit(0))],
        vec![repeat(vec![out()]), until(limit(11))],
        vec![repeat(vec![out()]), until(vec![])],
        vec![repeat(vec![out()]), step("until", vec![])],
        vec![repeat(vec![out()]), step("until", vec![string("a")])],
        vec![
            repeat(vec![out()]),
            step("emit", vec![string("a")]),
            times(2),
        ],
        vec![
            repeat(vec![out()]),
            step("emit", vec![nested(limit(1))]),
            times(2),
        ],
        vec![emit(), repeat(vec![out()]), emit(), times(2)],
        vec![
            repeat(vec![out()]),
            step("emit", vec![nested(limit(1))]),
            times(1),
        ],
        vec![
            repeat(vec![out()]),
            until(vec![or(vec![vec![step("order", vec![])], limit(1)])]),
        ],
        vec![repeat(vec![out(), label()]), emit(), times(2)],
        vec![repeat(vec![out()]), emit(), times(2), label(), path()],
        vec![
            repeat(vec![out()]),
            emit(),
            times(2),
            out(),
            path(),
            by("a"),
            by("b"),
        ],
        vec![emit(), repeat(vec![step("outE", vec![])]), times(1)],
        vec![repeat(vec![step("id", vec![])]), emit(), times(1)],
        vec![step("order", vec![]), repeat(vec![out()]), emit(), times(2)],
    ] {
        assert!(on_vertices(steps.clone()).is_err(), "{steps:?}");
    }
}

#[test]
fn compiles_match() {
    let nested = |steps| Value::Bytecode {
        steps,
        sources: vec![],
    };
    let label = |name: &str| step("as", vec![string(name)]);
    let out = || step("out", vec![]);
    let pattern = |start: &str, end: &str| nested(vec![label(start), out(), label(end)]);
    let match_ = |patterns| step("match", patterns);
    let select = |labels: &[&str]| step("select", labels.iter().map(|name| string(name)).collect());
    let on_vertices =
        |steps: Vec<Instruction>| compile(&request([vec![step("V", vec![])], steps].concat()));
    let text = |steps| on_vertices(steps).unwrap().text;

    // Patterns can come in any order, and a known variable at the end is a filter.
    let query = on_vertices(vec![match_(vec![pattern("b", "c"), pattern("a", "b")])]).unwrap();
    assert_eq!(query.kind, ResultKind::Select);
    assert!(
        query.text.contains("(v0)-[e2]->(v1) MATCH (v1)-[e4]->(v3)"),
        "{}",
        query.text
    );
    let query = text(vec![
        match_(vec![pattern("a", "b"), pattern("b", "a")]),
        select(&["a"]),
    ]);
    assert!(query.contains("WHERE id(v3) = id(v0)"), "{query}");
    // Only the selected variables are part of the result.
    assert_eq!(
        text(vec![match_(vec![pattern("a", "b")]), select(&["a", "b"])]),
        text(vec![label("a"), out(), label("b"), select(&["a", "b"])])
    );

    // A vertex and an edge are never equal.
    for (name, result) in [("eq", "WHERE false"), ("neq", "WHERE true")] {
        let args = vec![string("a")];
        let compare = Value::Predicate {
            text: false,
            name: name.into(),
            args,
        };
        let steps = vec![
            label("a"),
            step("outE", vec![]),
            step("where", vec![compare]),
        ];
        assert!(text(steps).contains(result));
    }
    let not = |pattern| nested(vec![step("not", vec![pattern])]);
    // The map is built only at the end, so that later steps can still use the variables.
    let limit = || step("limit", vec![Value::Int(1)]);
    let one = || match_(vec![pattern("a", "b")]);
    for steps in [
        vec![one(), limit(), select(&["b"])],
        vec![
            one(),
            step("identity", vec![]),
            limit(),
            select(&["a", "b"]),
        ],
    ] {
        assert!(on_vertices(steps.clone()).is_ok(), "{steps:?}");
    }
    assert_eq!(
        on_vertices(vec![one(), limit()]).unwrap().kind,
        ResultKind::Select
    );
    // A pattern waits for the variables that it compares with.
    let is_b = Value::Predicate {
        text: false,
        name: "eq".into(),
        args: vec![string("b")],
    };
    let is_b = || step("where", vec![is_b.clone()]);
    let waits = nested(vec![label("a"), out(), is_b(), label("c")]);
    let inner = nested(vec![out(), is_b()]);
    let nested_waits = nested(vec![label("a"), step("where", vec![inner])]);
    for first in [
        waits.clone(),
        not(waits.clone()),
        nested_waits.clone(),
        not(nested_waits),
    ] {
        let steps = vec![match_(vec![first, pattern("a", "b"), pattern("a", "c")])];
        assert!(on_vertices(steps.clone()).is_ok(), "{steps:?}");
    }
    let itself = nested(vec![label("a"), out(), is_b(), label("b")]);
    assert!(on_vertices(vec![match_(vec![itself])]).is_err());
    // Comparisons count toward the limit of nested steps too.
    let equal = Value::Predicate {
        text: false,
        name: "eq".into(),
        args: vec![string("b")],
    };
    let equal = nested(vec![step("where", vec![string("a"), equal])]);
    let many = |count| nested(vec![step("and", vec![equal.clone(); count])]);
    assert!(on_vertices(vec![match_(vec![pattern("a", "b"), many(5)])]).is_ok());
    let steps = vec![match_(vec![pattern("a", "b"), many(30), many(30)])];
    assert!(on_vertices(steps).is_err());

    let neq = Value::Predicate {
        text: false,
        name: "neq".into(),
        args: vec![string("c")],
    };
    let compare = || nested(vec![step("where", vec![string("a"), neq.clone()])]);
    let chain = || vec![pattern("a", "b"), pattern("b", "c")];
    for steps in [
        vec![match_(
            [chain(), vec![compare(), not(pattern("a", "c"))]].concat(),
        )],
        vec![
            match_(vec![nested(vec![step("and", chain())])]),
            step("count", vec![]),
        ],
        vec![
            label("a"),
            out(),
            label("b"),
            match_(vec![pattern("a", "c"), pattern("b", "c")]),
        ],
        vec![
            match_(chain()),
            step("where", vec![string("a"), neq.clone()]),
            select(&["b"]),
            out(),
        ],
        vec![match_(chain()), step("limit", vec![Value::Int(1)])],
        vec![match_(vec![nested(vec![label("a"), out()])])],
    ] {
        assert!(on_vertices(steps.clone()).is_ok(), "{steps:?}");
    }
    for steps in [
        vec![match_(vec![])],
        vec![match_(vec![string("a")])],
        vec![match_(vec![nested(vec![out(), label("a")])])],
        vec![match_(vec![nested(vec![label("a")])])],
        vec![match_(vec![nested(vec![label("a"), label("b")])])],
        vec![match_(vec![nested(vec![
            step("as", vec![string("a"), string("b")]),
            out(),
        ])])],
        vec![match_(vec![nested(vec![
            label("a"),
            out(),
            step("as", vec![string("b"), string("c")]),
        ])])],
        vec![match_(vec![nested(vec![
            label("a"),
            out(),
            label("b"),
            out(),
            label("c"),
        ])])],
        vec![match_(vec![nested(vec![
            label("a"),
            step("id", vec![]),
            label("b"),
        ])])],
        vec![match_(vec![nested(vec![
            label("a"),
            step("simplePath", vec![]),
        ])])],
        // Not all follow from one variable.
        vec![match_(vec![pattern("a", "c"), pattern("b", "c")])],
        vec![match_(vec![
            pattern("a", "b"),
            pattern("c", "d"),
            pattern("d", "c"),
        ])],
        vec![match_(vec![pattern("a", "b"), compare()])],
        vec![match_(vec![pattern("a", "b"), not(pattern("a", "d"))])],
        vec![match_(vec![not(pattern("a", "b"))])],
        vec![match_(vec![compare()])],
        vec![match_(vec![nested(vec![step("or", chain())])])],
        // The result is a map.
        vec![match_(chain()), out()],
        vec![match_(chain()), step("drop", vec![])],
        vec![
            match_(chain()),
            step("property", vec![string("a"), Value::Int(1)]),
        ],
        vec![match_(chain()), match_(chain())],
        vec![match_(chain()), select(&["b"]), step("path", vec![])],
        vec![match_(chain()), select(&["x"])],
        vec![step("id", vec![]), match_(chain())],
        vec![step("order", vec![]), match_(chain())],
        vec![step("where", vec![nested(vec![match_(chain())])])],
    ] {
        assert!(on_vertices(steps.clone()).is_err(), "{steps:?}");
    }
}

#[test]
fn compiles_local() {
    let nested = |steps| Value::Bytecode {
        steps,
        sources: vec![],
    };
    let local = |steps| step("local", vec![nested(steps)]);
    let bare = |name: &str| step(name, vec![]);
    let limit = || step("limit", vec![Value::Int(1)]);
    let label = || step("as", vec![string("a")]);
    let on_vertices =
        |steps: Vec<Instruction>| compile(&request([vec![bare("V")], steps].concat()));
    for (steps, kind) in [
        (vec![local(vec![bare("out"), limit()])], ResultKind::Vertex),
        (
            vec![local(vec![bare("bothE"), limit()]), bare("otherV")],
            ResultKind::Vertex,
        ),
        (
            vec![local(vec![bare("bothE"), bare("dedup")])],
            ResultKind::Edge,
        ),
        (
            vec![local(vec![bare("out"), bare("count")])],
            ResultKind::Property,
        ),
        (
            vec![local(vec![bare("out"), limit(), label()]), bare("path")],
            ResultKind::Path,
        ),
        (
            vec![local(vec![bare("out"), bare("order"), bare("tail")])],
            ResultKind::Vertex,
        ),
    ] {
        assert_eq!(on_vertices(steps.clone()).unwrap().kind, kind, "{steps:?}");
    }
    for steps in [
        vec![bare("local")],
        vec![local(vec![step(
            "limit",
            vec![Value::Scope(Scope::Local), Value::Int(1)],
        )])],
        vec![step("local", vec![string("a")])],
        vec![step("local", vec![nested(vec![]), nested(vec![])])],
        vec![local(vec![bare("out"), bare("tail")])],
        vec![local(vec![bare("count"), limit()])],
        vec![local(vec![step("count", vec![Value::Scope(Scope::Local)])])],
        vec![local(vec![bare("fold")])],
        vec![local(vec![bare("drop")])],
        vec![local(vec![step("aggregate", vec![string("x")])])],
        vec![local(vec![bare("bothE"), bare("dedup")]), bare("otherV")],
        vec![local(vec![bare("out"), bare("dedup")]), bare("path")],
        vec![
            local(vec![bare("out"), label(), bare("out"), bare("dedup")]),
            step("select", vec![string("a")]),
        ],
        vec![local(vec![
            bare("order"),
            step("by", vec![string("a")]),
            step("by", vec![Value::Int(1)]),
        ])],
        vec![local(vec![bare("out"); 65])],
        vec![bare("order"), local(vec![limit()])],
        vec![bare("id"), local(vec![limit()])],
        vec![step("where", vec![nested(vec![local(vec![label()])])])],
        vec![step("where", vec![nested(vec![limit()])])],
    ] {
        assert!(on_vertices(steps.clone()).is_err(), "{steps:?}");
    }
}

#[test]
fn local_after_conditions_with_loops() {
    let nested = |steps| Value::Bytecode {
        steps,
        sources: vec![],
    };
    let filter = || step("where", vec![nested(vec![step("identity", vec![])])]);
    let mut looped = vec![
        step("repeat", vec![nested(vec![step("out", vec![])])]),
        step("emit", vec![]),
        step("times", vec![Value::Int(1)]),
    ];
    for dedup in [false, true] {
        if dedup {
            looped.push(step("dedup", vec![]));
        }
        for filters in 0..4 {
            let mut steps = vec![step("V", vec![])];
            steps.extend((0..filters).map(|_| filter()));
            steps.push(step("local", vec![nested(looped.clone())]));
            if !dedup {
                steps.push(step("path", vec![]));
            }
            assert!(compile(&request(steps)).is_ok(), "{filters} {dedup}");
        }
    }
}

#[test]
fn local_dedup_drops_sort_keys_out_of_scope() {
    let nested = |steps| Value::Bytecode {
        steps,
        sources: vec![],
    };
    let bare = |name: &str| step(name, vec![]);
    for (first, moves, sorted) in [("outE", true, false), ("out", false, true)] {
        let mut steps = vec![bare(first), bare("order")];
        if moves {
            steps.push(bare("inV"));
        }
        steps.push(bare("dedup"));
        let query = compile(&request(vec![
            bare("V"),
            step("local", vec![nested(steps)]),
            step("project", vec![string("v")]),
            step("by", vec![nested(vec![bare("id")])]),
        ]))
        .unwrap();
        let after_local = query.text.split("DISTINCT").last().unwrap();
        assert_eq!(after_local.contains("ORDER BY"), sorted, "{}", query.text);
    }
}

fn text(steps: Vec<Instruction>) -> String {
    compile(&request(steps)).unwrap().text
}

#[test]
fn matches_a_vertex_label_natively_so_an_index_can_be_used() {
    let query = text(vec![
        step("V", vec![]),
        step("has", vec![string("Person"), string("uid"), Value::Int(5)]),
        step("count", vec![]),
    ]);
    assert_eq!(
        query,
        "CYPHER p0=5 MATCH (v0:`Person`) WHERE v0.`uid` = $p0 WITH v0 AS result RETURN count(result)"
    );
}

#[test]
fn matches_edge_labels_natively_and_projects_every_edge() {
    let query = text(vec![
        step("V", vec![]),
        step("out", vec![string("knows")]),
        step("in", vec![string("a"), string("b"), string("a")]),
        step("count", vec![]),
    ]);
    assert!(query.contains("(v0)-[e2:`knows`]->(v1)"), "{query}");
    assert!(query.contains("(v3)-[e4:`a`|`b`]->(v1)"), "{query}");
    // Without this, FalkorDB merges parallel edges.
    assert!(query.contains("WITH v0, e2, v1, e4, v3 "), "{query}");
}

#[test]
fn matches_labels_natively_only_in_the_open_match() {
    let edges = text(vec![
        step("E", vec![]),
        step("hasLabel", vec![string("knows")]),
        step("inV", vec![]),
        step("hasLabel", vec![string("Person")]),
    ]);
    assert!(
        edges.contains("MATCH (v0)-[e1:`knows`]->(v2:`Person`) WITH"),
        "{edges}"
    );
    // both() closes its MATCH, and a second label needs a test of its own.
    let both = text(vec![
        step("V", vec![]),
        step("hasLabel", vec![string("A")]),
        step("hasLabel", vec![string("B")]),
        step("both", vec![]),
        step("hasLabel", vec![string("C")]),
    ]);
    assert!(
        both.contains("MATCH (v0:`A`) MATCH (v0)-[e2]-(v1) WHERE ($p0 IN labels(v0))"),
        "{both}"
    );
    assert!(both.contains("WHERE ($p1 IN labels(v1))"), "{both}");
    let either = text(vec![
        step("V", vec![]),
        step("hasLabel", vec![string("A"), string("B")]),
    ]);
    assert!(
        either.contains("MATCH (v0) WHERE ($p0 IN labels(v0) OR $p1 IN labels(v0))"),
        "{either}"
    );
}

#[test]
fn keeps_labels_that_cannot_be_quoted_as_parameters() {
    for label in ["", "a`) DETACH DELETE (b", "a\nb", "a\0b", &"é".repeat(257)] {
        let vertices = text(vec![
            step("V", vec![]),
            step("hasLabel", vec![string(label)]),
        ]);
        assert!(
            vertices.contains("MATCH (v0) WHERE ($p0 IN labels(v0))"),
            "{vertices}"
        );
        let edges = text(vec![
            step("V", vec![]),
            step("out", vec![string("knows"), string(label)]),
        ]);
        assert!(
            edges.contains("-[e2]->(v1) WHERE type(e2) IN [$p0, $p1]"),
            "{edges}"
        );
    }
    // Text that looks like a pattern stays inside the quotes.
    let tricky = text(vec![
        step("V", vec![]),
        step("out", vec![string("x]->(v1)")]),
        step("hasLabel", vec![string("P")]),
    ]);
    assert!(
        tricky.contains("(v0)-[e2:`x]->(v1)`]->(v1:`P`) "),
        "{tricky}"
    );
}

#[test]
fn a_loop_does_not_reuse_label_positions_of_the_loop_before() {
    // A label position from the loop before would only be used if the lengths happen to match.
    for length in 1..=200 {
        let edge = "R".repeat(length);
        let query = text(vec![
            step("V", vec![]),
            step(
                "repeat",
                vec![nested(vec![
                    step("hasLabel", vec![string("Mark")]),
                    step("out", vec![string(&edge)]),
                ])],
            ),
            step("emit", vec![]),
            step("times", vec![Value::Int(3)]),
        ]);
        for (index, _) in query.match_indices(":`Mark`") {
            let variable = query[..index].rsplit('(').next().unwrap();
            assert!(
                query[..index].ends_with(&format!("MATCH ({variable}"))
                    || query[..index].ends_with(&format!("]->({variable}")),
                "{length}: {query}"
            );
        }
        assert_eq!(query.matches("IN labels(").count(), 3, "{length}: {query}");
    }
}

#[test]
fn counts_all_elements_with_the_query_that_falkordb_answers_from_its_statistics() {
    let count = || step("count", vec![]);
    let label = |names: &[&str]| step("hasLabel", names.iter().map(|name| string(name)).collect());
    for (steps, expected) in [
        (vec![step("V", vec![])], "MATCH (v0) RETURN count(v0)"),
        (
            vec![step("V", vec![]), label(&["P"])],
            "MATCH (v0:`P`) RETURN count(v0)",
        ),
        (
            vec![step("E", vec![])],
            "MATCH (v0)-[e1]->(v2) RETURN count(e1)",
        ),
        (
            vec![step("E", vec![]), label(&["K"])],
            "MATCH (v0)-[e1:`K`]->(v2) RETURN count(e1)",
        ),
        (
            vec![step("E", vec![]), label(&["K", "L", "K"])],
            "MATCH (v0)-[e1:`K`|`L`]->(v2) RETURN count(e1)",
        ),
        (
            vec![
                step("E", vec![]),
                step("has", vec![Value::Token(Token::Label), string("K")]),
            ],
            "MATCH (v0)-[e1:`K`]->(v2) RETURN count(e1)",
        ),
    ] {
        let mut steps = steps;
        steps.push(count());
        let query = compile(&request(steps)).unwrap();
        assert_eq!(query.text, format!("CYPHER {expected}"));
        assert_eq!(query.kind, ResultKind::Scalar);
        assert!(!query.has_end_marker && !query.is_write);
    }
    // Everything else still counts the traversers.
    for steps in [
        vec![step("V", vec![Value::Int(1)])],
        vec![step("V", vec![]), label(&["A", "B"])],
        vec![step("V", vec![]), label(&["a`b"])],
        vec![step("V", vec![]), step("has", vec![string("age")])],
        vec![step("V", vec![]), label(&["A"]), label(&["B"])],
        vec![step("V", vec![]), step("dedup", vec![])],
        vec![step("V", vec![]), step("limit", vec![Value::Int(1)])],
    ] {
        let mut steps = steps;
        steps.push(count());
        let query = text(steps);
        assert!(query.contains("RETURN count(result)"), "{query}");
    }
}

#[test]
fn counts_groups_by_plain_values() {
    let by = |args| step("by", args);
    let counted = " WITH result AS key, CASE typeOf(result) WHEN 'List' THEN [item IN result | typeOf(item)] ELSE typeOf(result) END AS key_type WITH key, key_type, count(*) AS total WITH [[2, key], [2, total]] AS result ";
    for (steps, projection) in [
        (
            vec![step("groupCount", vec![]), by(vec![string("age")])],
            "WHERE v0.`age` IS NOT NULL WITH v0.`age` AS result",
        ),
        (
            vec![
                step("group", vec![]),
                by(vec![Value::Token(Token::Label)]),
                by(vec![nested(vec![step("count", vec![])])]),
            ],
            "WITH coalesce(head(labels(v0)), '') AS result",
        ),
        (
            vec![
                step("values", vec![string("age")]),
                step("groupCount", vec![]),
            ],
            "WITH v0.`age` AS result WHERE result IS NOT NULL",
        ),
    ] {
        let mut traversal = vec![step("V", vec![])];
        traversal.extend(steps);
        let query = text(traversal);
        assert!(query.contains(&format!("{projection}{counted}")), "{query}");
    }
}

#[test]
fn nested_traversals_use_the_result_limit_of_the_request() {
    let local = |limit| {
        step(
            "local",
            vec![nested(vec![
                step("out", vec![]),
                step("limit", vec![Value::Int(limit)]),
            ])],
        )
    };
    let union = |inner| step("union", vec![nested(vec![inner])]);
    let coalesce = |inner| step("coalesce", vec![nested(vec![inner])]);
    let compiles = |steps: Vec<Instruction>, max| {
        let steps = [vec![step("V", vec![])], steps].concat();
        compile_with_result_limit(&request(steps), max).is_ok()
    };
    for wrap in [|inner| inner, union, coalesce] {
        assert!(compiles(vec![wrap(local(1))], 1));
        assert!(!compiles(vec![wrap(local(2))], 1));
        assert!(compiles(vec![wrap(local(15_000))], 20_000));
        assert!(!compiles(vec![wrap(local(20_001))], 20_000));
        // Writes are exempt from the limit.
        assert!(compiles(vec![wrap(local(2)), step("drop", vec![])], 1));
    }
}

#[test]
fn rejects_arguments_that_a_step_would_ignore() {
    let v = || step("V", vec![]);
    let out_e = || vec![v(), step("outE", vec![])];
    let values = || vec![v(), step("values", vec![string("k")])];
    let counts = || vec![v(), step("groupCount", vec![])];
    let mut ignored = Vec::new();
    for (before, operator) in [
        (vec![v()], "identity"),
        (vec![v()], "id"),
        (vec![v()], "label"),
        (vec![v()], "count"),
        (vec![v()], "fold"),
        (vec![v()], "path"),
        (vec![v()], "simplePath"),
        (vec![v()], "cyclicPath"),
        (vec![v()], "order"),
        (vec![v()], "dedup"),
        (vec![v()], "drop"),
        (vec![v()], "group"),
        (vec![v()], "groupCount"),
        (vec![v()], "discard"),
        (out_e(), "inV"),
        (out_e(), "outV"),
        (out_e(), "bothV"),
        (out_e(), "otherV"),
        (values(), "sum"),
        (values(), "min"),
        (values(), "max"),
        (values(), "mean"),
        (counts(), "unfold"),
        (vec![v(), step("properties", vec![])], "key"),
        (vec![v(), step("properties", vec![])], "value"),
    ] {
        let with = |args| {
            compile(&request(
                [before.clone(), vec![step(operator, args)]].concat(),
            ))
        };
        assert!(with(vec![]).is_ok(), "{operator}: {:?}", with(vec![]).err());
        if with(vec![Value::Int(7)]).is_ok() {
            ignored.push(operator);
        }
    }
    assert!(ignored.is_empty(), "{ignored:?}");

    let by = || step("by", vec![string("name")]);
    let keys = || step("select", vec![Value::Column(Column::Keys)]);
    for steps in [
        [counts(), vec![keys(), by()]].concat(),
        [counts(), vec![step("unfold", vec![]), keys(), by()]].concat(),
        vec![
            v(),
            step("where", vec![nested(vec![step("out", vec![])])]),
            by(),
        ],
        vec![
            v(),
            step(
                "union",
                vec![nested(vec![step("identity", vec![Value::Int(7)])])],
            ),
        ],
        vec![
            v(),
            step(
                "match",
                vec![nested(vec![
                    step("as", vec![string("a")]),
                    step("out", vec![]),
                    step("identity", vec![Value::Int(7)]),
                    step("as", vec![string("b")]),
                ])],
            ),
        ],
    ] {
        let name = format!("{steps:?}");
        assert!(compile(&request(steps)).is_err(), "{name}");
    }
}

#[test]
fn an_explicit_global_scope_compiles_like_none() {
    let count = |args| step("count", args);
    let traversals = |args: Vec<Value>| {
        let out = nested(vec![step("out", vec![])]);
        [
            vec![
                step("V", vec![]),
                step("repeat", vec![out]),
                step("times", vec![Value::Int(2)]),
                count(args.clone()),
            ],
            vec![step("E", vec![]), count(args.clone())],
            vec![
                step("V", vec![]),
                step("group", vec![]),
                step("by", vec![string("k")]),
                step("by", vec![nested(vec![count(args.clone())])]),
            ],
            vec![
                step("V", vec![]),
                step("group", vec![]),
                step("by", vec![string("k")]),
                step(
                    "by",
                    vec![nested(vec![step("out", vec![]), count(args.clone())])],
                ),
            ],
            vec![
                step("V", vec![]),
                step("project", vec![string("n")]),
                step(
                    "by",
                    vec![nested(vec![step("out", vec![]), count(args.clone())])],
                ),
            ],
            vec![
                step("V", vec![]),
                step(
                    "local",
                    vec![nested(vec![step("out", vec![]), count(args.clone())])],
                ),
            ],
            vec![
                step("V", vec![]),
                step(
                    "match",
                    vec![nested(vec![
                        step("as", vec![string("a")]),
                        step("out", vec![]),
                        step("as", vec![string("b")]),
                    ])],
                ),
                count(args),
            ],
        ]
    };
    for (plain, global) in traversals(vec![])
        .into_iter()
        .zip(traversals(vec![Value::Scope(Scope::Global)]))
    {
        assert_eq!(text(global), text(plain));
    }
}
