[![CI](https://github.com/FalkorDB/FalkorGremlin/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/FalkorDB/FalkorGremlin/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/FalkorDB/FalkorGremlin)](https://github.com/FalkorDB/FalkorGremlin/releases/latest)
[![License: AGPL v3](https://img.shields.io/badge/license-AGPL--v3-blue)](LICENSE)
[![Codecov](https://codecov.io/gh/falkordb/FalkorGremlin/branch/main/graph/badge.svg)](https://codecov.io/gh/falkordb/FalkorGremlin)

# FalkorGremlin

A Valkey and Redis module that adds a Gremlin endpoint to [FalkorDB](https://www.falkordb.com/), so
you can query your graphs with the standard Apache TinkerPop drivers.

## Overview

FalkorGremlin runs inside the database server, next to FalkorDB. It provides:

- **Standard drivers**: Connect with the TinkerPop 3.8 drivers for Java and Python, over WebSocket and GraphBinary v1
- **Gremlin compiled to Cypher**: Each supported traversal becomes one parameterized FalkorDB query
- **Read-only by default**: [Writes](#opt-in-writes) are opt-in, and need permission from the Valkey ACL of the user
- **Your existing users**: Clients log in with their Valkey ACL username and password, and [remote connections](#remote-connections) require TLS
- **One graph or many**: Serve a single graph, or let clients [choose the graph](#choosing-a-graph), also on a [Valkey Cluster](#valkey-cluster)
- **Tested against the TinkerPop suite**: A [subset of Gremlin](#supported-traversal-subset), measured on every pull request with the official TinkerPop 3.8 scenarios. Many steps are not supported yet; the [compatibility matrix](docs/compatibility-matrix.md) shows what passes and what doesn't

Scripts, lambdas, sessions, and transactions are not supported. The [roadmap](docs/roadmap.md) shows what is planned.

## Architecture

The project is a Cargo workspace with two crates:

- **`gremlin-core`**: Decodes GraphBinary requests, compiles traversals to Cypher, and encodes the results
- **`falkorgremlin-module`**: The loadable module, with the WebSocket server, login, limits, metrics, and the connection to Valkey

```text
        TinkerPop driver (Java, Python)
                      │  Gremlin bytecode, GraphBinary v1 over WebSocket
┌─────────────────────▼──────────────────────────────┐
│ Valkey or Redis server                             │
│  ┌──────────────────────────────────────────────┐  │
│  │ FalkorGremlin                                │  │
│  │   login and limits     falkorgremlin-module  │  │
│  │   Gremlin → Cypher     gremlin-core          │  │
│  └───────────────────┬──────────────────────────┘  │
│                      │  GRAPH.RO_QUERY, or         │
│                      │  GRAPH.QUERY for writes     │
│  ┌───────────────────▼──────────────────────────┐  │
│  │ FalkorDB                                     │  │
│  └──────────────────────────────────────────────┘  │
└────────────────────────────────────────────────────┘
```

## Quick start

The image `ghcr.io/falkordb/falkorgremlin` is FalkorDB with the module added, for
x86-64 and arm64. Version `0.3.0` contains FalkorDB 6.4.2. Its tags are versions, such as `0.3.0`, and `latest`. Start it on Linux, add some data, and run an example from
[Driver connection](#driver-connection):

```sh
docker run -d --name falkorgremlin --network host -e BROWSER=0 \
  -e VALKEY_ARGS="--bind 127.0.0.1 --requirepass secret" \
  -e GREMLIN_GRAPH=social ghcr.io/falkordb/falkorgremlin:latest
until docker exec falkorgremlin redis-cli -a secret PING 2>/dev/null | grep -q PONG; do sleep 1; done
docker exec falkorgremlin redis-cli -a secret GRAPH.QUERY social \
  "CREATE (:Person {name: 'Alice'})-[:KNOWS]->(:Person {name: 'Bob'})"
```

`GREMLIN_GRAPH` limits the server to one graph. Without it, clients
[choose the graph](#choosing-a-graph). `GREMLIN_ARGS` adds
[module options](#build-and-load), such as `allow-writes true`. The example keeps
Valkey local too, and turns off the FalkorDB browser, which would accept remote
connections. Choose a strong password if you change that. Host networking is needed
because the module accepts only local connections by default. To publish port
8182 instead, set up [TLS](#remote-connections).

## Build and load

Build the module with libclang (for the Valkey bindings) and the Rust version in
`rust-toolchain.toml`, which `rustup` installs automatically:

```sh
cargo build --release -p falkorgremlin-module
```

Load FalkorDB 6.4 or later before FalkorGremlin in Valkey or Redis. The `graph` option
limits the server to one graph; the other options shown below are defaults:

```text
loadmodule /path/to/falkordb.so
loadmodule /path/to/libfalkorgremlin_module.so graph social port 8182 valkey-port 6379 max-connections 64 max-results 10000 query-timeout-ms 5000 idle-timeout-s 3600 bind 127.0.0.1 allow-writes false allow-drop-all false
```

The listener accepts only local connections by default. See
[Remote connections](#remote-connections) to change that.
Valkey's normal RESP listener remains available. A Gremlin connection must
authenticate with a Valkey ACL username and password. Reads require permission
to run `GRAPH.RO_QUERY` on the graph. The same credentials are used
for the WebSocket SASL PLAIN handshake and the module's authenticated Valkey
connection.

Options are key/value pairs. Unknown options and invalid values fail module
initialization.

| Option | Default | Range / meaning |
| --- | --- | --- |
| `graph` | None | The only graph to serve. Without it, clients [choose the graph](#choosing-a-graph) |
| `port` | `8182` | Gremlin WebSocket port |
| `bind` | `127.0.0.1` | IPv4 or IPv6 address to listen on. Any address other than loopback requires TLS |
| `tls-cert-file` | None | PEM certificate chain, used together with `tls-key-file` |
| `tls-key-file` | None | PEM private key |
| `valkey-port` | `6379` | Local Valkey RESP port. With `valkey-tls-ca-file`, its TLS port |
| `valkey-tls-ca-file` | None | PEM certificates that sign those of the Valkey nodes. Turns on TLS for every connection to Valkey |
| `valkey-tls-cert-file`, `valkey-tls-key-file` | None | PEM client certificate and key for Valkey, needed unless its `tls-auth-clients` is off |
| `cluster-plaintext` | `false` | Set to `true` to send passwords and data to other cluster nodes without TLS |
| `max-connections` | `64` | `1`–`1024` simultaneous connections that have logged in. As many more, and at least 16, can be logging in |
| `max-results` | `10000` | `1`–`100000` results per traversal. FalkorDB's `RESULTSET_SIZE` must be larger; see below |
| `query-timeout-ms` | `5000` | `10`–`60000` per-traversal timeout |
| `idle-timeout-s` | `3600` | `1`–`86400` seconds without a message before an authenticated connection is closed. The Python driver does not reopen closed connections, so keep this above the longest idle time |
| `allow-writes` | `false` | Set to `true` to enable the supported write traversals; caller ACLs still apply |
| `allow-drop-all` | `false` | Set to `true` to let `g.V().drop()` and `g.E().drop()` delete every element, and `g.V().properties().drop()` every property; also needs `allow-writes` |

FalkorDB cuts every result at its `RESULTSET_SIZE` setting without an error, and
its container images set that to 10000. Set it above `max-results` with
`GRAPH.CONFIG SET RESULTSET_SIZE`, or `-1` for no limit. If a read reaches it,
FalkorGremlin returns an error instead of a partial result. A write is complete
even then, and has an [error of its own](#outcomes-of-a-write).

`max-results` limits what a traversal returns, not what FalkorDB reads or collects to get
there. To bound the memory of each query, set FalkorDB's `QUERY_MEM_CAPACITY`.

Requests are limited to 1 MiB; larger WebSocket messages are closed without a
GraphBinary error because their request ID is not decoded. Authentication
credentials are limited to 4 KiB, and backend RESP replies are capped at 16 MiB
before the response is materialized by the module. A connection has 10 seconds to
authenticate and may send up to 64 requests, 1 MiB in total, before that; they
run once it has. The listener bounds concurrent
connections, applies both a client-side timeout and FalkorDB query timeout,
and stops its connections during module unload.

### Supported versions

| Component | Supported | Tested in CI |
| --- | --- | --- |
| FalkorDB | 6.4 and later | 6.4.2 on Valkey and on Redis; 6.4.0 on Valkey with a [smaller check](#tested-versions) |
| TinkerPop drivers | Java and Python 3.8 | 3.8.3 |

The module refuses to load with an earlier FalkorDB version, or without FalkorDB.
FalkorDB 6.0 omits results when a traversal revisits an edge, and version 4 rounds
some doubles and does not preserve control characters in strings.

#### Tested versions

| FalkorDB | Engine | Workflow | Checks |
| --- | --- | --- | --- |
| 6.4.2 | Valkey and Redis | CI | All integration checks and the TinkerPop compatibility suite |
| 6.4.2 | Valkey | Release, x86-64 and arm64 | The Python example in this README, with the container image |
| 6.4.0, the oldest supported | Valkey | Release, x86-64 and arm64 | The packaged module with the Java and Python [application checks](packaging/test-minimum-version.sh): filters, grouping, ordering, paging, loops, batches, and a write |

Pull requests run the Release checks on x86-64 only. Other 6.4 versions, and 6.4.0 on Redis, are not
tested automatically.

## Driver connection

Use the GraphBinary v1 serializer and a Valkey ACL account. No session or transaction should be configured.

Java (TinkerPop 3.8.3):

```java
Cluster cluster = Cluster.build("127.0.0.1")
    .port(8182)
    .credentials("default", "secret")
    .serializer(Serializers.GRAPHBINARY_V1)
    .create();
try (GraphTraversalSource g =
         traversal().withRemote(DriverRemoteConnection.using(cluster))) {
    System.out.println(g.V().count().next());
    System.out.println(g.V().hasLabel("Person").out("KNOWS").values("name").toList());
}
cluster.close();
```

Python (TinkerPop `gremlinpython` 3.8.3):

```python
from gremlin_python.driver.driver_remote_connection import DriverRemoteConnection
from gremlin_python.driver.serializer import GraphBinarySerializersV1
from gremlin_python.process.anonymous_traversal import traversal

remote = DriverRemoteConnection(
    "ws://127.0.0.1:8182/gremlin",
    "g",
    username="default",
    password="secret",
    message_serializer=GraphBinarySerializersV1(),
)
g = traversal().withRemote(remote)
print(g.V().count().next())
print(g.V().hasLabel("Person").out("KNOWS").values("name").toList())
remote.close()
```

### Choosing a graph

The name of the traversal source selects the FalkorDB graph. Drivers send `g` by default:

```text
DriverRemoteConnection.using(cluster, "social")                  Java
DriverRemoteConnection("ws://127.0.0.1:8182/gremlin", "social")  Python
```

- With the `graph` option, only that graph is served, under its own name and as `g`.
- Without it, every graph is served, and the Valkey ACL of the user decides which ones they
  can read or write. Give each user only the keys they need.
- Reading a graph that does not exist is an error. With `allow-writes`, a write creates it,
  even if the write then changes nothing, so a mistyped name can leave an empty graph.

### Remote connections

To accept connections from other hosts, or through a published container port, set
`bind` and a TLS certificate. The module refuses to load if `bind` is not a loopback
address and TLS is not configured, because clients send passwords.

```sh
docker run -p 8182:8182 \
  -v /path/to/certificates:/tls:ro \
  -e VALKEY_ARGS="--requirepass <password>" -e GREMLIN_GRAPH=social \
  -e GREMLIN_ARGS="bind 0.0.0.0 tls-cert-file /tls/server.pem tls-key-file /tls/server.key" \
  ghcr.io/falkordb/falkorgremlin:latest
```

- The key must be readable by the user that runs the server (user ID 999 in this image).
- Certificates are read when the module loads. Load it again after renewing them.
- Connect with `wss://` in Python, or `enableSsl(true)` in Java. For a private
  certificate authority, also pass `ssl_options=ssl.create_default_context(cafile=...)`
  in Python, or `trustStore(...)` in Java.
- Allow only trusted hosts with a firewall. Clients that have not logged in do not count
  toward `max-connections`. When too many are logging in, the address with the most of them
  loses its oldest connection. Each address can check four logins at a time, and a failed
  one takes a second. An IPv6 /64 network counts as one address. An attacker with many
  addresses, or behind the same gateway as other clients, can still get in their way.
- Browser pages from other origins are always rejected.

### Valkey Cluster

Load the module on every node. A client can then connect to any node and use every graph of
the cluster: FalkorGremlin follows `MOVED` and `ASK` redirects to the node that has the graph.

- It logs in to that node with the client's user name and password, so create the same users
  on every node. That node checks the user's permissions. While slots are moving, users also
  need permission to run `ASKING`.
- Connections to nodes on other hosts require TLS, because they send passwords. Set
  `valkey-tls-ca-file`, and `valkey-port` to the TLS port. The certificate of each node must be
  valid for the address that the cluster announces, and for `127.0.0.1`. To use host names, set
  `cluster-announce-hostname` and `cluster-preferred-endpoint-type hostname` in Valkey.
- On a trusted network without TLS, set `cluster-plaintext true` instead.
- Each client keeps at most eight connections open, normally one per node. While a slot moves to
  the node that a client uses, it can have a second one to that node.

See the [protocol compatibility roadmap](docs/protocol-roadmap.md) for supported
clients, serializers, and request forms, and for planned extensions.
The [roadmap](docs/roadmap.md) covers project status, planned traversal steps, and
releases.

### Operational metrics

On the Valkey or Redis management connection, run `INFO falkorgremlin_stats`.
The section exports five aggregate fields for this module instance.

| Field | Meaning |
| --- | --- |
| `falkorgremlin_active_connections` | Authenticated Gremlin connections currently holding a connection slot. The count decreases when a connection closes. |
| `falkorgremlin_completed_requests` | Successful traversal evaluations, including empty results. |
| `falkorgremlin_rejected_requests` | Traversal requests rejected during validation or for an unsupported operation. |
| `falkorgremlin_timed_out_requests` | Traversals that timed out in FalkorGremlin or FalkorDB. |
| `falkorgremlin_backend_failures` | Traversals that failed in the backend or during result encoding. |

Request counters cover requests processed on authenticated connections. Each
traversal contributes one outcome, including when a reply spans several messages
or the connection closes during delivery.
The counters reset when the module is loaded, including after a server restart
or module reload. Each cluster node reports its own totals. The section contains
only counts.

## Supported traversal subset

The compiler accepts only bytecode requests using the `traversal` processor
and the configured alias `g`. Each supported traversal is compiled into one
FalkorDB query. Read traversals always use `GRAPH.RO_QUERY`.

| Step | Support and restrictions |
| --- | --- |
| `V()` | All vertices, or up to 128 integer FalkorDB vertex IDs |
| `E()` | All edges, or up to 128 integer FalkorDB edge IDs |
| `hasLabel(labels...)`, `hasLabel(predicate)` | Element traversers; any of the string labels, or one predicate below over strings. For a vertex with several labels, `neq('A')` matches if none of them is `A`. In `P.and()`, the parts without a negation must hold for the same label, and each other part is tested by itself |
| `has(key, value)` | Element traversers; scalar equality (`boolean`, finite number, or string) |
| `has(key, predicate)` | Element traversers; one of the predicates below |
| `has(key)`, `hasNot(key)` | Element traversers that have, or do not have, the property |
| `has(T.label, ...)`, `has(T.id, ...)` | Same as `hasLabel()` and `hasId()` with one value or predicate |
| `has(label, key, value)`, `has(label, key, predicate)` | Element traversers; `hasLabel(label)` and `has(key, ...)` in one step |
| `is(value)`, `is(predicate)` | Filters the values from `id()`, `label()`, `values()`, or `select().by(key)`; one scalar, as in `has(key, value)`, or one predicate below |
| `hasId(ids...)`, `hasId(predicate)` | Vertex or edge traversers; integer IDs, or any predicate below except `TextP` over integer IDs |
| `out(labels...)`, `in(labels...)`, `both(labels...)` | Vertex traversers; optional relationship labels |
| `outE(labels...)`, `inE(labels...)`, `bothE(labels...)` | Vertex traversers; optional relationship labels; returns native edge references |
| `inV()`, `outV()` | Edge traversers only |
| `bothV()` | Edge traversers only; the out-vertex, then the in-vertex |
| `otherV()` | Edges reached with `outE()`, `inE()`, or `bothE()`; not directly after `E()` |
| `as(labels...)`, `select(labels...)` | Names vertex or edge traversers and returns to them. One label selects the element itself; several return a map |
| `project(keys...)` | Element traversers; returns one map each. Each key takes a `by()`: nothing for the element, a property key, `T.id`, `T.label`, or a traversal. A traversal returns its first result, and may end in `count()` or `fold()`, or in `valueMap()` or `elementMap()`, also before these two. Keys without a value are left out of the map. All lists from `fold()` together count toward `max-results` |
| `group()` | Returns one map. The first `by()` makes the key: nothing for the element, a property key, `T.id`, `T.label`, or a traversal; elements without a key are left out. The second makes the values: the same choices, but a traversal must end in `count()`, `fold()`, `sum()`, `mean()`, `min()`, or `max()`. The last four follow the rules below, and groups without values are left out. After a step that returns values, only `by(count())` for the values is supported. No side-effect key. See [lists and maps](#lists-and-maps) for the steps that can follow. `max-results` limits the number of keys, and separately the number of values in all lists together |
| `groupCount()` | Returns one map with the number of traversers for each key. Takes one `by()` for the key, as in `group()`; none after a step that returns values |
| `path()` | Visited vertices and edges with their labels |
| `where(traversal)`, `filter(traversal)`, `not(traversal)` | Keeps element traversers for which the nested traversal has, or has no, results |
| `and(traversals...)`, `or(traversals...)` | Keeps element traversers for which every, or any, nested traversal has results. The infix form, such as `has('a').or().has('b')`, is rejected |
| `where(P)`, `where(label, P)` | `P.eq(label)` or `P.neq(label)`, comparing elements by identity. One optional `by(propertyKey)` compares that property on both operands. Both elements must have the property. This also works within supported filters, `repeat()`, and `local()`. |
| `union(traversals...)` | Results of every branch for each traverser |
| `choose(condition, then)`, `choose(condition, then, else)` | The condition is a traversal; without `else`, other traversers pass through |
| `repeat(traversal).times(n)`, `times(n).repeat(traversal)` | Runs the steps of the traversal `n` times, from 1 to 10. See [loops](#loops) |
| `until(or(condition, loops().is(n)))` | Before or after `repeat()`, instead of `times()`: a traverser leaves the loop when the condition has a result, or after `n` loops |
| `emit()`, `emit(condition)` | After `repeat()`, returns the traversers of every loop. Before it, also those that enter the loop |
| `match(patterns...)` | Finds all ways to assign vertices and edges to the variables of the patterns, as one map each. See [patterns](#patterns) |
| `simplePath()`, `cyclicPath()` | Keeps traversers that visited no vertex or edge twice, or only those that did |
| `coalesce(traversals...)` | For each traverser, the results of the first traversal that has any |
| `optional(traversal)` | The results of the traversal, or the element itself if there are none |
| `constant(value)` | Replaces each traverser with a string, boolean, or finite number |
| `id()` | Vertex or edge traversers; returns numeric IDs |
| `label()` | Vertex or edge traversers; for multi-label vertices returns the first FalkorDB label |
| `values(keys...)` | The values of these properties, or of all properties without keys; supports strings, signed integers, booleans, finite doubles, and lists of supported values. Absent/null properties are omitted |
| `valueMap(keys...)` | Element traversers; all properties when no key is given. Vertex values are single-element lists; edge values are not |
| `properties()`, `properties(keys...)` | Properties of vertices or edges. `key()` and `value()` return their parts. FalkorDB properties have no IDs, so the ID of a vertex property is made of the vertex ID and the key |
| `hasKey(keys...)`, `hasValue(values...)` | Filters the property traversers from `properties()`, including after property `dedup()`. Pass string keys, scalar values, or one supported predicate. Null literals match no properties. |
| `elementMap(keys...)` | Element traversers; includes `T.id` and `T.label`, plus `Direction.IN`/`Direction.OUT` vertex references for edges |
| `order()`, `order().by(...)` | Orders elements by ID, or values by themselves. `by()` takes a property key, `T.id`, or `T.label` on elements, each with an optional `Order.asc` (default) or `Order.desc`; `by(Order)` keeps the default key. See [ordering](#ordering-and-pagination) |
| `dedup()` | May appear once after traversal/projection steps and before only `order()`, `range()`, `skip()`, `limit()`, `tail()`, `count()`, `fold()`, `sum()`, `min()`, `max()`, or `mean()`. Integers and doubles such as `1` and `1.0` stay distinct, except in a list inside another list property, where FalkorDB treats them as equal |
| `range(low, high)` | Half-open window with `0 <= low <= high`; `high` of `-1` means no upper bound. `high - low` is at most `max-results` |
| `skip(n)` | One non-negative integer; same as `range(n, -1)` |
| `limit(n)` | One non-negative integer, at most `max-results`; same as `range(0, n)` |
| `tail()`, `tail(n)` | The last `n` results, or the last one; at most `max-results`. Requires an earlier `order()`, because the last results are otherwise unspecified |
| `count()` | Terminal step; counts traversers, including duplicates unless preceded by `dedup()` |
| `fold()` | Returns all results as one list, `[]` if there are none. See [lists and maps](#lists-and-maps) for the steps that can follow. Its elements count toward `max-results` |
| `unfold()` | Splits lists and maps; elements and single values stay the same. See [lists and maps](#lists-and-maps) |
| `sum()`, `mean()` | Final step only, after values, also in the values of `group()`. Requires numbers and returns nothing without values. An integer sum outside the 64-bit range is an error |
| `min()`, `max()` | Final step only, after values, also in the values of `group()`. The values must be all numbers, all strings, or all booleans. Return nothing without values |
| `discard()` | Final step only; runs the traversal and returns nothing. Drivers add it for `iterate()` |

Supported predicates:

| Predicate | Meaning |
| --- | --- |
| `P.eq(value)`, `P.neq(value)` | Equality or inequality with one scalar; elements without the property never match |
| `P.within(values...)`, `P.without(values...)` | Membership in up to 128 scalars (as varargs or one collection); `within()` matches nothing, and `without()` matches every element that has the property |
| `P.gt(value)`, `P.gte(value)`, `P.lt(value)`, `P.lte(value)` | Comparison with one number, string, or boolean; a value of another type never matches. Strings compare by code point, as in `order()`, so results can differ from TinkerGraph for characters above U+FFFF |
| `P.between(a, b)`, `P.inside(a, b)`, `P.outside(a, b)` | Ranges; only `between()` includes a bound, the first |
| `p.and(q)`, `p.or(q)`, `P.not(p)` | Combinations; `P.not()` matches every element that has the property and does not match `p`, including values of another type |
| `TextP.startingWith(s)`, `TextP.endingWith(s)`, `TextP.containing(s)` | Case-sensitive string matching with one string argument; also `notStartingWith(s)`, `notEndingWith(s)`, and `notContaining(s)` |

Traversers keep Gremlin multiplicity: parallel edges produce duplicate
traversers, and `both()`/`bothE()` traverse a self-loop once in each direction.
`values(keys...)`, `valueMap()`, and `elementMap()` ignore repeated keys and
omit absent properties. A property key that contains a backtick works only in
`valueMap()`, `elementMap()`, and `values()` with several keys. Multiple FalkorDB labels are all considered by
`hasLabel()`, while a returned Gremlin vertex's single label is the first
FalkorDB label. IDs must be integer graph IDs. Unlike TinkerGraph, which raises
an error, `TextP` predicates skip non-string property values. Predicates reject `NaN`
and infinity. Within one element,
the order of `values(keys...)` results and map entries may differ from
TinkerGraph.

FalkorDB stores every integer as a 64-bit value, so integer properties are
returned as GraphBinary `Long` in `values()`, `valueMap()`, and `elementMap()`.
That includes values written as Java `Integer`, `Short`, or `Byte`. Results are
numerically equal to TinkerGraph's, but a client that compares boxed types
sees, for example, `29L` instead of `29`. FalkorDB does not record the original
width, so FalkorGremlin does not narrow results.

#### Labels, paths, and branches

The whole traversal, including its branches, runs as one FalkorDB query.
Labeled and visited elements stay bound as query variables, conditions are
evaluated once per traverser, and branches are combined without removing
duplicates. The module only converts the returned rows into Gremlin maps and
paths. Steps that would need state across rows in the module are rejected.

- `select()` and `path()` accept `by()` with a property key, `T.id`, or
  `T.label`, applied in rotation. As in Gremlin, a traverser is dropped when a
  `by()` key is missing. Reusing a label selects the latest element.
- Nested traversals may contain `identity()`, `has()`, `hasNot()`, `hasLabel()`, `hasId()`,
  `out()`/`in()`/`both()` and their edge forms, `inV()`/`outV()`/`bothV()`/`otherV()`,
  `id()`, `label()`, `values()`, `is()`, `where()`, `filter()`, `and()`, `or()`,
  `not()`, `union()`, `choose()`, `coalesce()`, `optional()`, `constant()`, and `local()`,
  up to 64 nested steps per request, where each nested traversal also counts as
  one step.
- The branches of one `union()`, `choose()`, or `coalesce()` must all return vertices, all
  return edges, or all return values. So must the traversal in `optional()` and the element itself.
- Rejected with an error: other steps inside a nested traversal, `as()` inside a
  nested traversal, `select()` with `Pop` or an undefined label, `path()` after
  a value projection, `union()`, `choose()`, `coalesce()`, or `optional()`, `choose()` with `option()` or a
  predicate, and nested traversals after `order()` or a range step.

#### Steps for each traverser

`local(traversal)` runs `order()`, range steps, `dedup()`, and `count()` for each traverser on its own.
For example, this finds the two most recent friends of every person:

```groovy
g.V().hasLabel("Person").
  local(__.outE("KNOWS").order().by("since", Order.desc).limit(2)).
  inV().values("name")
```

- Besides these steps, the traversal can use the steps of other nested traversals, and `repeat()`,
  `as()`, `simplePath()`, and `cyclicPath()`. The last three are not available if `local()` is itself
  inside another nested traversal, such as one in `where()`.
- `local()` works on vertices and edges, so it cannot follow a step such as `values()`.
- A later `order()` keeps the order from `local()` for ties. If several traversers are at the same
  element, their tied results can be mixed.
- `count()` must be the last step. `tail()` needs an earlier `order()` in the same `local()`.
- `path()` and labels work after `local()`. After `dedup()` of vertices or edges in it, `path()` and
  `otherV()` are rejected, and of the labels set in the same `local()`, only those of the element that
  `dedup()` compares remain.
- `order()`, `limit()`, and `dedup()` are rejected directly inside `repeat()`, but work in a `local()`
  there, as in `repeat(local(out().order().by("name").limit(1)))`.
- Other reductions, such as `fold()`, and side effects, such as `aggregate()`, are rejected.

#### Loops

`repeat(traversal).times(n)` adds the steps of the traversal `n` times to the query, so results are
the same as if they were written out. Walks can use a vertex or edge more than once;
`simplePath()` leaves these out. It checks the path up to its own position, so put it after the steps
that move on, as in `repeat(out().simplePath())`, or after `repeat()`.

- The traversal can use the steps of other nested traversals, and `as()`, `simplePath()`, and
  `cyclicPath()`. The last three are not available if `repeat()` is itself inside another nested
  traversal, such as one in `where()`.
- Nested `repeat()` steps can run at most 10 loops in total, so `times(2)` inside `times(5)` is the
  limit. The steps of every loop count toward the 64 nested steps.
- The number of walks can grow quickly with every loop. `query-timeout-ms` stops queries that take
  too long.
- `until()` needs a limit, because a query cannot loop until a condition holds. The limit is
  `loops().is(n)` as one part of `or()`, which can also be written as `condition.or().loops().is(n)`,
  or alone. `loops()` is rejected anywhere else.
- With `emit()` or `until()`, the results of every loop are collected in memory for each traverser.
  `as()` inside `repeat()` is then rejected. `as()` directly after it works, but `path()` does not
  after that. `path()` with several `by()` modulators works after more steps only if every loop adds
  a multiple of that many elements.
- `emit()` without `times()` or `until()`, `times(0)`, and named loops are rejected with an error, as are
  `dedup()`, `order()`, `limit()`, and writes inside `repeat()`.
- `simplePath()` and `cyclicPath()` need a known path, like `path()`.

#### Patterns

Each pattern of `match()` is `as(start)`, steps, and usually `as(end)`. For example, this finds
friends of friends who do not know each other:

```groovy
g.V().match(
    __.as("a").out("KNOWS").as("b"),
    __.as("b").out("KNOWS").as("c"),
    __.not(__.as("a").out("KNOWS").as("c")),
    __.where("a", P.neq("c"))).
  select("a", "c").by("name")
```

- The patterns can come in any order, but all must follow from one variable, or from labels of `as()`
  before `match()`. Traversers start at the variable that no pattern ends in or, if there is none, at
  the start of the first pattern.
- The other forms are `and(patterns...)`, `not(pattern)`, `where(pattern)`, and
  `where(variable, P.eq(variable))` or `P.neq`. `or()` is rejected.
- Variables are vertices or edges, so a pattern cannot end in a value such as one from `values()` or
  `count()`. Patterns can use the steps of other nested traversals, and count toward their 64 steps.
- `match()` works only outside nested traversals. `path()`, `simplePath()`, and `cyclicPath()` cannot
  follow it.

#### Lists and maps

`fold()` returns one list, `group()` and `groupCount()` return one map, and `project()` and
`select()` with several labels return one map per traverser.

| Step | Works on |
| --- | --- |
| `unfold()` | All of these. The entries of a map become maps with one entry, which is how TinkerPop sends them. Also splits list properties |
| `select(Column.keys)`, `select(Column.values)` | All maps, for a set of the keys and a list of the values. After `unfold()`, the key or value of each entry |
| `count(Scope.local)`, `limit(Scope.local, n)`, `range(Scope.local, low, high)`, `skip(Scope.local, n)`, `tail(Scope.local, n)` | All of these, and the lists from `select()` |
| `order(Scope.local)` | The one list or map after `fold()`, `group()`, or `groupCount()`. A map needs `by(Column.keys)` or `by(Column.values)`, and these must be single values, not elements or lists |

For example, the ten most common names are
`g.V().groupCount().by("name").order(Scope.local).by(Column.values, Order.desc).limit(Scope.local, 10)`,
and the amount sent from each account is
`g.V().hasLabel("Account").group().by("accountId").by(outE("Transaction").values("amount").sum())`.

- Apart from these, no step can follow `fold()`, `group()`, or `groupCount()`.
- After `fold().unfold()`, traversal continues as before, but without the earlier path and `as()`
  labels. After `unfold()` on a map, or on a list from `select()`, elements can only be returned,
  counted, or folded; single values also support the steps that follow `values()`.
- `Scope.local` on `valueMap()`, `elementMap()`, and `path()` results is unsupported.
- Maps from `valueMap()` or `elementMap()` in `by()` are returned whole: no step can split or compare them, so
  `dedup()` and the keys of `group()` and `groupCount()` do not support them, except before `count()`. `unfold().select(Column.values).unfold()` returns
  each map of a folded list, but `select(Column.values).unfold().unfold()` is rejected.

#### Ordering and pagination

`order()`, `range()`, `skip()`, `limit()`, and `tail()` apply where they appear in the
traversal, so `limit(2).has(...)` and `has(...).limit(2)` differ. Filters,
`inV()`/`outV()`/`bothV()`/`otherV()`, and projections may follow them; `out()`, `in()`,
`both()`, and their edge forms may not. Pagination runs in FalkorDB before the
`max-results` cap applies.

- As in Gremlin, `order().by(key)` drops elements that do not have the property.
- Values of different types sort as booleans, then numbers, then strings, then
  anything else. `Order.desc` reverses that. Integers and doubles compare
  numerically, and strings compare by code point. TinkerGraph compares UTF-16
  units instead, which differs only for characters above U+FFFF. Lists compare
  in FalkorDB's own order, which can differ from Gremlin's when their members
  have different types.
- Elements that tie on every key are returned in ascending ID order, so
  consecutive pages of an unchanged graph neither overlap nor skip elements. A
  later `order()` uses earlier ones to break ties.
- `Order.shuffle`, traversals and lambdas in `by()`, and
  `order()` after `valueMap()` or `elementMap()` are rejected with an error.
  Without `order()`, the elements that a range selects are unspecified.

Other predicates (`P.typeOf()` and `TextP.regex()`), and `valueMap(true)` and
`with()` modulators, are unsupported. Traversal strategies other than the options below, scripts, lambdas,
sessions, transactions, other processors, more than one traversal source, and unlisted
steps and request arguments are unsupported.

Set these options for one request with `g.with(name, value)` in Java, `g.with_(name, value)`
in Python, or the driver's request options:

| Option | Meaning |
| --- | --- |
| `evaluationTimeout` | Milliseconds, at least 1. Lowers `query-timeout-ms` for this request; a higher value has no effect |
| `batchSize` | Largest number of results in one message, at least 1. Without it, all results arrive in one message |
| `materializeProperties` | Only `tokens`, which is how elements are always returned |
| `userAgent` | Accepted and ignored |

### Indexes

FalkorGremlin uses the indexes of FalkorDB when a traversal starts with one label and filters on an
indexed property, such as `g.V().has("Person", "uid", 5)` or
`g.V().hasLabel("Person").has("uid", 5)`. Create the index with Cypher:

```sh
redis-cli GRAPH.QUERY g "CREATE INDEX FOR (p:Person) ON (p.uid)"
```

Without a label, as in `g.V().has("uid", 5)`, or with several labels in one `hasLabel()`, FalkorDB
scans all vertices. The same applies to label names that contain a backtick or control characters,
or are longer than 512 bytes.

### Opt-in writes

Set `allow-writes true` when loading the module. Each write runs as one
`GRAPH.QUERY` under the caller's Valkey credentials, so the caller must have
permission to run that command on the graph.

| Traversal | Effect |
| --- | --- |
| `g.addV(label)` | Create one vertex |
| `g.V(id).addE(label).to(__.V(targetId))` | Create one directed edge between the two vertices |
| `g.V(id).property(key, value)` | Set or replace a property on one vertex |
| `g.E(id).property(key, value)` | Set or replace a property on one edge |
| `g.mergeV(map)` | Match vertices by properties and optional `T.label`, or create one |
| `g.mergeE(map)` | Match edges by `T.label`, `Direction.OUT`, `Direction.IN`, and properties, or create one |
| `<element traversal>.property(key, value)` | Set or replace a property on every selected vertex or edge |
| `<element traversal>.drop()` | Delete every selected vertex or edge; returns no results |
| `<element traversal>.properties(keys...).drop()` | Remove these properties from every selected vertex or edge, or all of them without keys; returns no results. No filter, `dedup()`, or range step can come between `properties()` and `drop()` |

`mergeV()` and `mergeE()` may be followed by `option(Merge.onCreate, map)` and
`option(Merge.onMatch, map)`, which set properties on the created element or on
every match. They return the created element or all matches. Each merge is one
atomic query, so retrying it does not create a second element unless `onMatch` or
another write changed the properties it matches on. `mergeV()` without `T.label`
matches any label and creates a vertex with the `T.label` from `onCreate`, or
`vertex` by default. An empty map matches every vertex. `mergeE()` requires
`T.label` and both directions, as integer vertex IDs; if either vertex does not
exist, nothing is created and no result is returned. Traversals as
arguments, `T.id`, `Merge.outV`/`Merge.inV`, and merges after another step are
unsupported.

`drop()` may end any supported traversal that yields vertices or edges, such as
`g.V().hasLabel("Tmp").drop()` or `g.V(id).outE("KNOWS").drop()`. Deleting a
vertex also deletes its edges. Missing IDs are ignored and duplicate matches are
deleted once. FalkorDB can reuse the ID of a deleted element, so check the graph
before retrying an ID-based drop: after other writes it could delete a new
element. `max-results` does not limit `drop()`.

`g.V().drop()` and `g.E().drop()` are rejected unless the module is loaded with
`allow-drop-all true`. The same applies when the only steps between are
`identity()`, `as()`, `dedup()`, `fold()`, `unfold()`, `order()` without a property key,
`skip(0)`, or `range(0, -1)`, and for `g.V().properties().drop()` and `g.E().properties().drop()`,
which remove every property. It also applies to nested traversals that can return the element itself
whatever it contains, as in `local(limit(1))`, `union(identity(), out())`, and `optional(out())`, even if they
would delete only some elements of your graph. Other traversals that happen to keep every element are not detected. This prevents accidents and is not an access control:
**a filter that matches every element still deletes every element.** `drop()` after `values()` or another projection is unsupported.

Creation can end with `property(key, value)` steps, and updates can set
multiple distinct keys. Labels and property keys must start with an ASCII
letter or underscore and contain only ASCII letters, digits, or underscores.
Values must be strings, booleans, or finite numbers. IDs must be non-negative
integers. `property()` accepts `Cardinality.single`, except when updating an existing edge; `list` and `set` are
rejected because FalkorDB properties hold one value. These traversals return the affected vertex or edge, or no result if
a required ID does not exist. Bulk creates,
and additional traversal steps after a write are unsupported.

Updates need a filter, a traversal, or IDs:
`property()` directly after `V()` or `E()` is rejected, because it would change
the whole graph. `max-results` does not apply to writes, including
`limit()` and `range()` before `drop()` or `property()`, because the change is already made when
results are returned. Use `iterate()` for large writes: it returns no elements, so
neither `RESULTSET_SIZE` nor the 16 MiB limit for replies affects it.

### Outcomes of a write

| The driver reports | The write | What to do |
| --- | --- | --- |
| Success | Was applied. All written elements were returned, except with `iterate()` | Nothing |
| Status 599 | Was applied, but the result is incomplete or could not be returned, for example because it has more elements than `RESULTSET_SIZE` | Do not retry. If you need the elements, read them |
| Status 498 | Was not applied | Correct the request |
| Status 500 that says the write may have been applied | Is unknown: it timed out, or the reply was lost or larger than 16 MiB | Check the graph before you retry |
| Any other status 500 | Was not applied, for example because of missing permissions | Retry once the cause is fixed |
| No status, because the connection to FalkorGremlin failed | Is unknown | Check the graph before you retry |

In Python, the status is `GremlinServerError.status_code`. In Java, it is
`ResponseException.getResponseStatusCode()`, where 599 is
`SERVER_ERROR_SERIALIZATION`; the driver can wrap this exception in another.
With `batchSize`, elements can arrive before the error with status 599.
The module does not automatically retry writes.

Each write request is one FalkorDB query. There are no multi-request
transactions: `tx()`, sessions, commit, and rollback are unsupported.

## Tests

Run the unit tests and compile-check the complete workspace:

```sh
cargo fmt --all -- --check
cargo test --workspace
cargo check --workspace
```

The compiler and GraphBinary codec are independent of Valkey. Module unit
tests cover configuration, origin checks, and FalkorDB result conversion.

The [CI run summary](https://github.com/FalkorDB/FalkorGremlin/actions/workflows/ci.yml)
shows Rust line coverage. For per-file coverage, download the `rust-coverage`
artifact from the run, extract it, and open `coverage/html/index.html`. The
artifact also contains `lcov.info`. Pull requests that run only selected tests
publish `rust-selected-coverage`.

CI also sends LCOV to Codecov. Set the `CODECOV_TOKEN` GitHub Actions secret for
uploads from `main` and same-repository pull requests. Public fork pull requests
can upload without the secret. Uploads for this repository's SHA-256 commits
can stay queued without a report. [Codecov issue #1004](https://github.com/codecov/feedback/issues/1004)

Run the Java and Python TinkerPop 3.8.3 integration checks against a temporary
FalkorDB container:

```sh
tests/integration/run.sh
```

The runner requires Docker with host-network support, `redis-cli`, Python 3.10+
with `venv`, a JDK, and Maven. It builds the release module, downloads pinned
Python drivers and Java dependencies, seeds the same graph for both drivers,
compares supported traversals and predicates against TinkerGraph, verifies command and
graph-key ACL checks, tests oversized request closure and bounded large-result
rejection/recovery, checks routing in a three-node cluster, and checks safe module unload. Set
`FALKORGREMLIN_IMAGE` to choose another FalkorDB image, or
`FALKORGREMLIN_TEST_VALKEY_PORT` and `FALKORGREMLIN_TEST_GREMLIN_PORT` to
override the default test ports.

On a quiet Linux host, `tests/benchmark/run.sh` measures the latency of RESP, Cypher, and Gremlin
requests and the memory of the database under concurrent Gremlin load. It uses a server of its own.
[`docs/benchmark.md`](docs/benchmark.md) has the settings and the current baseline.

### TinkerPop compatibility suite

[`docs/compatibility-matrix.md`](docs/compatibility-matrix.md) shows the result
of every scenario in the upstream TinkerPop 3.8.3 Gherkin suite when it runs
against FalkorGremlin over bytecode, WebSocket and GraphBinary v1. Each scenario
is classified as `pass`, `unsupported` (FalkorGremlin rejects the traversal with
status 498, or FalkorDB cannot represent the scenario's graph), `mismatch` (the
traversal is accepted but the result is wrong or a runtime error occurs),
`skipped` (upstream cannot run it from Gherkin) or `error` (harness failure). Each status has a
category that says what decided it, such as `result` or `server-error` for a mismatch.
[`tests/compat/capability-matrix.tsv`](tests/compat/capability-matrix.tsv) is
the committed per-scenario baseline.

```sh
tests/compat/run.sh                    # full suite; fails if any status or category changed
tests/compat/run.sh --features FILE    # only the feature files listed in FILE
tests/compat/run.sh --update           # regenerate the TSV baseline and the Markdown matrix
```

CI runs the full suite, which takes under a minute after the module build.
A changed status or category fails the run, which shows the old and the new reason: a former `pass`
is reported as `REGRESSED`, and any other change, including a new pass, must be committed with
`--update`. The text of a reason is not compared. Because FalkorDB stores integers with 64 bits,
some upstream assertions cannot pass; `IntegerWidthCheck` verifies the exact values and types of
representative traversals of that kind. Feature
paths in `FILE` are relative to `org/apache/tinkerpop/gremlin/test/features`, for
example `filter/Has.feature`; `--update` with `--features` replaces only those
features' rows. The runner has the same requirements and port variables as the
integration runner but defaults to ports 17379 (Valkey) and 19182 (Gremlin) so
both runners can run concurrently. It loads the module with `allow-writes true allow-drop-all true`, and writes the
latest results and Cucumber log to `target/compat/`.

### Fuzzing

`fuzz/` checks that no request can crash or hang the decoder or compiler, that memory
stays in proportion to the request size, and that quotes in client text never
change the structure of the generated query. CI fuzzes changes to `gremlin-core` for one minute and the main
branch for 20 minutes each week. To run it, install a nightly Rust toolchain,
`cargo-fuzz`, and the packages in `tests/integration/requirements.txt`:

```sh
python3 fuzz/seeds.py fuzz/seeds fuzz/seeds.dict
mkdir -p fuzz/corpus/request
cargo +nightly fuzz run request fuzz/corpus/request fuzz/seeds -- \
  -dict=fuzz/seeds.dict -timeout=5 -max_total_time=60
```

## Releases

Pushing a version tag builds and tests the module and image for x86-64 and arm64 Linux, and
then publishes them: a GitHub release with checksums, and `ghcr.io/falkordb/falkorgremlin`.
The tag must be on `main`. To release a version:

1. Set `version` in `Cargo.toml`, run `cargo check`, and date its section in
   `CHANGELOG.md`.
2. Merge that change once CI passes, then push the tag, for example `v0.3.0`. **This publishes
   the version.** A tag such as `v0.4.0-rc.1` makes a prerelease.

The [releases](https://github.com/FalkorDB/FalkorGremlin/releases) also have the module alone, which
needs glibc 2.34 or later. To build the image yourself, run
`docker build -f packaging/Dockerfile -t falkorgremlin .` and use `falkorgremlin` as the image in the
examples.

## Security

Report vulnerabilities privately, as described in the
[FalkorDB security policy](https://github.com/FalkorDB/.github/blob/main/SECURITY.md).
