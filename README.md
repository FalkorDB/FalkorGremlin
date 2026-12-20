# FalkorGremlin

FalkorGremlin is a loadable Valkey module that exposes a Gremlin endpoint for
one existing FalkorDB graph. It accepts sessionless TinkerPop 3.8 bytecode over
WebSocket using GraphBinary v1 and compiles supported traversals to
parameterized Cypher. It is read-only by default.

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
loadmodule /path/to/libfalkorgremlin_module.so graph social port 8182 valkey-port 6379 max-connections 64 max-results 10000 query-timeout-ms 5000 allow-writes false
```

The listener is always bound to `127.0.0.1`; `port` changes only its TCP port.
Valkey's normal RESP listener remains available. A Gremlin connection must
authenticate with a Valkey ACL username and password. Reads require permission
to run `GRAPH.RO_QUERY` on the configured graph. The same credentials are used
for the WebSocket SASL PLAIN handshake and the module's authenticated Valkey
connection. Do not expose the listener through a non-loopback proxy: the
endpoint does not provide TLS.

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
| `allow-writes` | `false` | Set to `true` to enable the supported write traversals; caller ACLs still apply |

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
FalkorDB query. Read traversals always use `GRAPH.RO_QUERY`.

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
transactions, other processors, aliases besides `g`, and unlisted steps and
request arguments are unsupported.

### Opt-in writes

Set `allow-writes true` when loading the module. Each write runs as one
`GRAPH.QUERY` under the caller's Valkey credentials, so the caller must have
permission to run that command on the configured graph.

| Traversal | Effect |
| --- | --- |
| `g.addV(label)` | Create one vertex |
| `g.V(id).addE(label).to(__.V(targetId))` | Create one directed edge between the two vertices |
| `g.V(id).property(key, value)` | Set or replace a property on one vertex |
| `g.E(id).property(key, value)` | Set or replace a property on one edge |

Creation can end with `property(key, value)` steps, and updates can set
multiple distinct keys. Labels and property keys must start with an ASCII
letter or underscore and contain only ASCII letters, digits, or underscores.
Values must be strings, booleans, or finite numbers. IDs must be non-negative
integers. These traversals return the affected vertex or edge, or no result if
a required ID does not exist. Bulk writes, deletes, property cardinality
arguments, and additional traversal steps after a write are unsupported.

A timeout, lost connection, or unreadable reply can leave the write outcome
unknown. If the error says the write may have been applied, check the graph
before retrying. The module does not automatically retry writes.

## Tests

Run the unit tests and compile-check the complete workspace:

```sh
cargo fmt --all -- --check
cargo test --workspace
cargo check --workspace
```

The compiler and GraphBinary codec are independent of Valkey. Module unit
tests cover configuration, origin checks, and FalkorDB result conversion.

CI uploads Rust workspace test coverage to Codecov. Add the repository's
Codecov upload token as the `CODECOV_TOKEN` GitHub Actions secret for uploads
from `main` and same-repository pull requests. Public fork pull requests can
upload without the secret.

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

### TinkerPop compatibility suite

[`docs/compatibility-matrix.md`](docs/compatibility-matrix.md) shows the result
of every scenario in the upstream TinkerPop 3.8.1 Gherkin suite when it runs
against FalkorGremlin over bytecode, WebSocket and GraphBinary v1. Each scenario
is classified as `pass`, `unsupported` (FalkorGremlin rejects the traversal with
status 498, or FalkorDB cannot represent the scenario's graph), `mismatch` (the
traversal is accepted but the result is wrong or a runtime error occurs),
`skipped` (upstream cannot run it from Gherkin) or `error` (harness failure).
[`tests/compat/capability-matrix.tsv`](tests/compat/capability-matrix.tsv) is
the committed per-scenario baseline.

```sh
tests/compat/run.sh                    # full suite; fails if any status changed
tests/compat/run.sh --features FILE    # only the feature files listed in FILE
tests/compat/run.sh --update           # regenerate the TSV baseline and the Markdown matrix
```

CI runs the full suite, which takes under a minute after the module build.
A status change fails the run: a former `pass` is reported as `REGRESSED`, and
any other change, including a new pass, must be committed with `--update`. Feature
paths in `FILE` are relative to `org/apache/tinkerpop/gremlin/test/features`, for
example `filter/Has.feature`; `--update` with `--features` replaces only those
features' rows. The runner has the same requirements and port variables as the
integration runner but defaults to ports 17379 (Valkey) and 19182 (Gremlin) so
both runners can run concurrently. It loads the module with `allow-writes true`, and writes the
latest results and Cucumber log to `target/compat/`.
