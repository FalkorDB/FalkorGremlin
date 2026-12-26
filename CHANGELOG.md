# Changelog

## Unreleased

- Clients choose the graph with the name of the traversal source. The `graph` option is now
  optional and limits the server to one graph.
- Adds the `P.gt`, `gte`, `lt`, `lte`, `between`, `inside`, and `outside` predicates,
  the combinations `and`, `or`, and `P.not`, and `TextP.notStartingWith`,
  `notEndingWith`, and `notContaining`.
- Adds `has(key)`, `has(label, key, value)`, `hasNot()`, `is()`, `and()`, `or()`, and
  `filter()`.
- Adds `values()` without keys, `hasLabel()` with predicates and on edges, `T.id` and
  `T.label` as `has()` keys, and `bothV()`.
- Accepts the request options `evaluationTimeout`, `batchSize`, `userAgent`, and
  `materializeProperties` with `tokens`.
- Clients that have not logged in no longer use up `max-connections`, and failed logins
  are slowed down for each client address.
- Makes `order()` with a limit of up to 1,000 rows faster on large graphs.

## 0.1.0 (2026-12-26)

The first release. It requires FalkorDB 6.4 or later and supports the TinkerPop 3.8
drivers for Java and Python.

- Runs Gremlin bytecode over WebSocket and GraphBinary v1, and compiles each traversal
  to one parameterized Cypher query.
- Signs in with Valkey ACL users, whose permissions apply to every query.
- Reads: steps between vertices and edges, filters, projections, paths, branches,
  ordering, pagination, and counts. The README lists the supported forms.
- Writes, when `allow-writes` is on: `addV()`, `addE()`, `property()`, `mergeV()`,
  `mergeE()`, and `drop()`. Dropping every element also needs `allow-drop-all`.
- Accepts remote connections with `bind` and TLS.

Known limits:

- One graph per module, and no transactions, scripts, or sessions.
- 1,907 of 2,095 upstream TinkerPop scenarios use unsupported features and are
  rejected with an error. 11 others give different results. See
  `docs/compatibility-matrix.md`.
- Clients that have not logged in can use up connections, so allow only trusted hosts
  (#44).
