# Repeat-count timeouts

The TinkerPop 3.8.3 compatibility suite has two repeat-count timeouts on the Grateful
Dead graph. Both reproduced with FalkorDB 6.4.0 on Valkey and the harness's
20,000 ms budget. The table combines Cucumber scenario durations with direct query
times measured on the same fixture and timeout. The proposed queries were run
three times each.

| Traversal | Scenario duration | Generated Cypher | Proposed Cypher | TinkerGraph and proposed count |
| --- | ---: | ---: | ---: | ---: |
| `V().repeat(out()).times(8).count()` | 20,536 ms | 20,001.2 ms, timeout | 62.0–79.0 ms | 2,505,037,961,767,380 |
| `V().repeat(out()).times(5).as("a").out("writtenBy").as("b").select("a","b").count()` | 20,016 ms | 20,001.0 ms, timeout | 40.4–46.6 ms | 24,309,134,024 |

To reproduce the baseline, put `map/Count.feature` on its own line in a file and
pass it to `tests/compat/run.sh --features`. The harness loads the fixture from
TinkerGraph and executes each read with `GRAPH.RO_QUERY` and `TIMEOUT 20000`.
The generated queries below were captured from the test server. The expected
counts in the feature also match an independent calculation that walks the
TinkerGraph adjacency list and accumulates the multiplicity at each vertex.

## Generated Cypher

```cypher
CYPHER
MATCH (v0)
MATCH (v0)-[e2]->(v1)
MATCH (v1)-[e4]->(v3)
MATCH (v3)-[e6]->(v5)
MATCH (v5)-[e8]->(v7)
MATCH (v7)-[e10]->(v9)
MATCH (v9)-[e12]->(v11)
MATCH (v11)-[e14]->(v13)
MATCH (v13)-[e16]->(v15)
WITH v0, e2, v1, e4, v3, e6, v5, e8, v7, e10, v9, e12, v11, e14, v13, e16, v15
WITH v15 AS result
RETURN count(result)
```

```cypher
CYPHER p0="writtenBy" p1="a" p2="b"
MATCH (v0)
MATCH (v0)-[e2]->(v1)
MATCH (v1)-[e4]->(v3)
MATCH (v3)-[e6]->(v5)
MATCH (v5)-[e8]->(v7)
MATCH (v7)-[e10]->(v9)
MATCH (v9)-[e12]->(v11)
WHERE type(e12) = $p0
WITH v0, e2, v1, e4, v3, e6, v5, e8, v7, e10, v9, e12, v11
WITH [[$p1, [0, id(v9), coalesce(head(labels(v9)), '')]],
      [$p2, [0, id(v11), coalesce(head(labels(v11)), '')]]] AS result
RETURN count(result)
```

## Measured proposal

For count-only traversals whose later steps depend only on the current vertex,
carry the number of walks reaching each vertex. The first hop has this form.

```cypher
MATCH (v0)
WITH v0, 1 AS ways
MATCH (v0)-[edge]->(v1)
WITH v1, edge, sum(ways) AS ways
WITH v1, sum(ways) AS ways
```

Repeat the three hop clauses with fresh vertex variables. Group by the
relationship before summing into the destination to keep parallel edges
distinct. The measured eight-hop candidate returns
`toInteger(coalesce(sum(ways), 0))` after the eighth hop. For the labeled
traversal, apply five hops, then execute the following clauses. Every surviving
row has both labels present, so counting it needs no materialized selection map.

```cypher
MATCH (v5)-[edge:writtenBy]->()
WITH edge, sum(ways) AS ways
RETURN toInteger(coalesce(sum(ways), 0)) AS count
```

Keep each hop separate so a walk can reuse an edge. A smaller cyclic fixture
produced the same results in FalkorGremlin and TinkerGraph: one walk across
eight hops on a single self-loop and 28 results for a five-hop traversal followed
by a labeled edge and selection.

Before implementing this optimization, establish exact multiplicity arithmetic
for counts above `2^53`. FalkorDB's `sum()` uses doubles and rounding would
change valid 64-bit counts. Also test empty frontiers, parallel edges, and
traversals that rely on deduplication or path history before expanding the rewrite's scope.
