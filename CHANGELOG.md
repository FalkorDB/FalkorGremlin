# Changelog

## 0.3.0 (2027-01-01)

Makes common reads much faster, reports the outcome of writes more exactly, and accepts more
traversals in `by()`.

Before you upgrade:

- A write that was applied but whose result is incomplete, for example because it has more elements
  than `RESULTSET_SIZE`, now ends with status 599. Before, it returned only some of them without
  an error. Do not repeat such a write. Status 500 remains for writes that failed or whose outcome
  is unknown.
- `max-results` now also applies to `limit()`, `range()`, and `tail()` inside nested traversals such
  as `union(local(limit(n)))`. Before, those were checked against the default of 10,000.
- `identity()` with an argument, and `by()` after `select(Column.keys)` or `select(Column.values)`,
  are errors instead of being ignored.
- The container image contains FalkorDB 6.4.2 instead of 6.4.0. The module alone still works with
  6.4.0 and later.

Performance:

- Traversals that start with a label can now use FalkorDB indexes, and edge labels are matched
  natively. Before, every read with a label scanned all vertices.
- `count()` of all vertices or edges, also with one label in `hasLabel()`, uses the counts that
  FalkorDB keeps instead of visiting every element. For edges, several labels work too.
- `groupCount()` and `group().by(key).by(count())` are about twice as fast for values and
  property keys.
- Large replies no longer delay other requests. In the benchmark, the p95 of an indexed read next to
  replies of 10,000 elements fell from 38 ms to 2.3 ms.
- Counts after some `repeat()` traversals with a fixed number of loops no longer time out on graphs
  with very many paths.

Queries:

- The values of `group()` can end in `sum()`, `mean()`, `min()`, or `max()`, as in
  `group().by("team").by(values("score").sum())`. Integer sums are exact.
- Traversals in `by()` can end in `valueMap()` or `elementMap()`, as in
  `project("node", "neighbors").by(elementMap()).by(out().valueMap().fold())`.
- Adds `hasKey()` and `hasValue()` after `properties()`.
- `where(P.eq(label))` and `where(P.neq(label))` can take a `by(propertyKey)` to compare a property
  of two elements.

Server:

- `INFO falkorgremlin_stats` shows the number of active connections and of completed, rejected,
  timed-out, and failed requests.

Known limits:

- No transactions, scripts, or sessions.
- 375 of 2,095 upstream TinkerPop scenarios pass, and 1,666 use unsupported features and are
  rejected with an error. 40 give different results because FalkorDB stores every integer as
  64 bits, and 14 are skipped upstream. See `docs/compatibility-matrix.md`.

## 0.2.0 (2026-12-26)

Adds aggregation, grouping, loops, pattern matching, a choice of graphs, and Valkey Cluster.

Before you upgrade:

- `allow-drop-all` is now needed for more traversals that can delete every element, such as
  `g.V().union(identity(), out()).drop()`, even if they would delete only some elements of
  your graph. The README has the rule.
- The container image is no longer limited to the graph `g` by default. Clients can use every graph
  that their Valkey user can access. Set `GREMLIN_GRAPH=g` to keep the limit. Modules loaded with
  the `graph` option work as before.

Queries:

- Adds the `P.gt`, `gte`, `lt`, `lte`, `between`, `inside`, and `outside` predicates,
  the combinations `and`, `or`, and `P.not`, and `TextP.notStartingWith`,
  `notEndingWith`, and `notContaining`.
- Adds `has(key)`, `has(label, key, value)`, `hasNot()`, `is()`, `and()`, `or()`, and
  `filter()`.
- Adds `values()` without keys, `hasLabel()` with predicates and on edges, `T.id` and
  `T.label` as `has()` keys, and `bothV()`.
- Adds `fold()`, `sum()`, `min()`, `max()`, `mean()`, `group()`, `groupCount()`, and
  `project()`, with traversals in `by()` for `group()`, `groupCount()`, and `project()`.
- Adds `unfold()`, `select(Column.keys)`, `select(Column.values)`, and `Scope.local` for
  `count()`, `order()`, `limit()`, `range()`, `skip()`, and `tail()`.
- Adds `coalesce()`, `optional()`, `constant()`, `local()`, and, after `order()`, `tail()`.
- Adds `repeat()` with `times()`, `emit()`, and `until()`, up to 10 loops, and `simplePath()`
  and `cyclicPath()`.
- Adds `match()`.
- Adds `properties()`, `key()`, and `value()`, and `properties().drop()` to delete properties.
- Makes `order()` with a limit of up to 1,000 rows faster on large graphs.

Server:

- Clients choose the graph with the name of the traversal source. The `graph` option is now
  optional and limits the server to one graph.
- Supports Valkey Cluster. Clients can connect to any node and use every graph in the
  cluster. Connections to other nodes need TLS (`valkey-tls-ca-file`), unless
  `cluster-plaintext` is on.
- Accepts the request options `evaluationTimeout`, `batchSize`, `userAgent`, and
  `materializeProperties` with `tokens`.
- Clients that have not logged in no longer use up `max-connections`, and failed logins
  are slowed down for each client address.

Known limits:

- No transactions, scripts, or sessions.
- 355 of 2,095 upstream TinkerPop scenarios pass, and 1,688 use unsupported features and are
  rejected with an error. 38 give different results: 36 because FalkorDB stores every integer
  as 64 bits, and two because they reach the query timeout. See `docs/compatibility-matrix.md`.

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
