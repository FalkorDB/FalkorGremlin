# FalkorGremlin

FalkorGremlin is a loadable Valkey module that exposes a read-only Gremlin
endpoint for one existing FalkorDB graph. It accepts sessionless TinkerPop
3.8 bytecode over WebSocket using GraphBinary v1, compiles supported
traversals to parameterized Cypher, and executes each traversal with
`GRAPH.RO_QUERY`.

## Build and load

Build the module with a recent stable Rust toolchain and libclang (for the
Valkey bindings):

```sh
cargo build --release -p falkorgremlin-module
```

Load FalkorDB before FalkorGremlin in Valkey. The `graph` option is required;
the remaining options shown below are defaults:

```text
loadmodule /path/to/falkordb.so
loadmodule /path/to/libfalkorgremlin_module.so graph social port 8182 valkey-port 6379 max-connections 64 max-results 10000 query-timeout-ms 5000
```

The listener is always bound to `127.0.0.1`; `port` changes only its TCP port.
Valkey's normal RESP listener remains available. A Gremlin connection must
authenticate with a Valkey ACL username and password that is allowed to run
`GRAPH.RO_QUERY` on the configured graph. The same credentials are used for
the WebSocket SASL PLAIN handshake and the module's authenticated Valkey
connection. Do not expose the listener through a non-loopback proxy: this
initial release does not provide TLS.

Options are key/value pairs. Unknown options, invalid values, and an absent
`graph` fail module initialization.

| Option | Default | Range / meaning |
| --- | --- | --- |
| `graph` | Required | One existing FalkorDB graph |
| `port` | `8182` | Gremlin WebSocket port |
| `valkey-port` | `6379` | Local Valkey RESP port |
| `max-connections` | `64` | `1`–`1024` simultaneous WebSocket connections |
| `max-results` | `10000` | `1`–`100000` results per traversal |
| `query-timeout-ms` | `5000` | `10`–`60000` per-traversal timeout |

Requests are limited to 1 MiB; larger WebSocket messages are closed without a
GraphBinary error because their request ID is not decoded. Authentication
credentials are limited to 4 KiB, and backend RESP replies are capped at 16 MiB
before the response is materialized by the module. The listener bounds concurrent
connections, applies both a client-side timeout and FalkorDB query timeout,
and stops its connections during module unload.

## Driver connection

Use the standard traversal source `g`, the GraphBinary v1 serializer, and a
Valkey ACL account. No session or transaction should be configured.

Java (TinkerPop 3.8.1):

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

Python (TinkerPop `gremlinpython` 3.8.1):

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

When Valkey runs in a container, the loopback-only listener is reachable only
from the same network namespace. Use host networking for local development or
run the Gremlin client in that namespace.

## Supported traversal subset

The compiler accepts only bytecode requests using the `traversal` processor
and the configured alias `g`. Each supported traversal is compiled into one
read-only FalkorDB query. Unsupported requests fail rather than returning a
partial result.

| Step | Support and restrictions |
| --- | --- |
| `V()` | All vertices, or up to 128 numeric FalkorDB IDs |
| `hasLabel(labels...)` | Vertex traversers; matches any supplied string label |
| `has(key, value)` | Element traversers; one property key and scalar equality (`boolean`, finite number, or string) |
| `out(labels...)`, `in(labels...)` | Vertex traversers; optional relationship labels |
| `outE(labels...)`, `inE(labels...)` | Vertex traversers; optional relationship labels; returns native edge references |
| `inV()`, `outV()` | Edge traversers only |
| `id()` | Vertex or edge traversers; returns numeric IDs |
| `label()` | Vertex or edge traversers; for multi-label vertices returns the first FalkorDB label |
| `values(key)` | One property key; supports strings, signed integers, booleans, finite doubles, and lists of supported values. Absent/null properties are omitted |
| `dedup()` | May appear once after traversal/projection steps and before only `limit()` or `count()` |
| `limit(n)` | One non-negative integer, at most `max-results`; final step or directly before `count()` |
| `count()` | Terminal step; counts traversers, including duplicates unless preceded by `dedup()` |

Multiple FalkorDB labels are all considered by `hasLabel()`, while a returned
Gremlin vertex's single label is the first FalkorDB label. `V()` IDs must be
integer graph IDs. `has()` does not support predicates or collections.
Traversal strategies/source instructions, scripts, lambdas, sessions,
transactions, mutations, other processors, aliases besides `g`, and all other
steps or request arguments are unsupported. Step combinations not listed above
are rejected when their semantics cannot be represented exactly by one Cypher
query.

## Tests

Run the unit tests and compile-check the complete workspace:

```sh
cargo fmt --all -- --check
cargo test --workspace
cargo check --workspace
```

The compiler and GraphBinary codec are independent of Valkey. Module unit
tests cover configuration, origin checks, and FalkorDB result conversion.

Run the Java and Python TinkerPop 3.8.1 integration checks against a temporary
FalkorDB container:

```sh
tests/integration/run.sh
```

The runner requires Docker with host-network support, `redis-cli`, Python 3.10+
with `venv`, a JDK, and Maven. It builds the release module, downloads pinned
Python drivers and Java dependencies, seeds the same graph for both drivers,
compares supported traversals against TinkerGraph, verifies command and
graph-key ACL checks, tests oversized request closure and bounded large-result
rejection/recovery, and checks safe module unload. Set
`FALKORGREMLIN_IMAGE` to choose another FalkorDB image, or
`FALKORGREMLIN_TEST_VALKEY_PORT` and `FALKORGREMLIN_TEST_GREMLIN_PORT` to
override the default test ports.

On a quiet Linux host, run `FALKORGREMLIN_BENCHMARK=1 tests/integration/run.sh`
to record RESP `PING` and Cypher read p95 latency before and during a
continuous Gremlin traversal workload on the same graph.
