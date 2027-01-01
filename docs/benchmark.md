# Load benchmark

Measures what concurrent Gremlin traversals do to the latency of other traffic and to the memory of the
database process. Compare runs only if they come from the same machine and use the same settings.

## Run it

On a quiet Linux host with Docker, a Rust toolchain, and Python 3.10 or later with `venv`:

```sh
tests/benchmark/run.sh
```

It builds the release module and starts a pinned FalkorDB on ports of its own, with a graph of its own, so
it does not affect other tests. The container is removed even when the run fails. After the build, a run
takes about a minute. `FALKORGREMLIN_BENCHMARK=1 tests/integration/run.sh` runs it after the integration checks.

| Variable | Default | Meaning |
| --- | --- | --- |
| `FALKORGREMLIN_IMAGE` | FalkorDB 6.4.2 on Valkey, by digest | The FalkorDB image |
| `FALKORGREMLIN_BENCHMARK_CLIENTS` | `8` | Concurrent Gremlin clients, each a process |
| `FALKORGREMLIN_BENCHMARK_IDLE_S`, `FALKORGREMLIN_BENCHMARK_LOADED_S` | `10`, `30` | Seconds of each phase |
| `FALKORGREMLIN_BENCHMARK_TIMEOUT_MS` | `5000` | `query-timeout-ms` of the module |
| `FALKORGREMLIN_BENCHMARK_OUTPUT` | None | Also writes the results to this JSON file |
| `FALKORGREMLIN_BENCHMARK_VALKEY_PORT`, `FALKORGREMLIN_BENCHMARK_GREMLIN_PORT` | `15379`, `17182` | Ports |

## Workload

The graph has 20,000 `Person` vertices with an index on `uid`, and 100,000 random `KNOWS` edges, which are
the same in every run. One client sends `PING` and an indexed Cypher read at a steady pace, first while the
Gremlin clients are quiet and then while each of them sends the next random traversal as soon as it has the
last reply:

| Traversal | Share | Work |
| --- | ---: | --- |
| `indexed_read` | 60% | One property of the vertex with a given `uid` |
| `bounded_walk` | 25% | Distinct vertices three steps away from a given one, counted |
| `grouped_count` | 10% | `groupCount()` of all vertices by a property with 50 values |
| `batched_reply` | 5% | `elementMap()` of 10,000 vertices in batches of 500 |

Latency is measured in the client, from the request to the last result, and includes the work of the
Python driver. Only successful requests count towards it. Requests that timed out or failed are
counted next to it, because a lower latency means little if more requests time out. Memory is the
resident set size that Linux reports for the database process: just before the load, and the peak
during it.

## Baseline

Measured on 2027-01-01, after version 0.2.0 and with the change for [#143](https://github.com/FalkorDB/FalkorGremlin/issues/143), on a laptop with 20 logical x86-64
CPUs. Each value is the median of three runs with the default settings.

| Other traffic | Without load, p95 | p99 | Under load, p95 | p99 |
| --- | ---: | ---: | ---: | ---: |
| RESP `PING` | 0.31 ms | 0.70 ms | 0.32 ms | 0.85 ms |
| Cypher indexed read | 0.65 ms | 0.99 ms | 0.57 ms | 1.19 ms |

| Gremlin load | Successful | Timed out | Failed | p95 | p99 |
| --- | ---: | ---: | ---: | ---: | ---: |
| `indexed_read` | 5,533 | 0 | 0 | 2.3 ms | 3.3 ms |
| `bounded_walk` | 2,515 | 0 | 0 | 2.7 ms | 3.8 ms |
| `grouped_count` | 949 | 0 | 0 | 28.8 ms | 30.3 ms |
| `batched_reply` | 485 | 0 | 0 | 683.2 ms | 771.9 ms |

Database memory: 108 MiB before the load, 550 MiB at its peak.

- **Other traffic is barely affected.** The load raises the p99 of a Cypher read by about 0.2 ms.
- **Large replies barely delay other Gremlin requests.** Reading and converting one takes tens of
  milliseconds on one of the module's two worker threads, but it pauses regularly for other requests.
  Before [#143](https://github.com/FalkorDB/FalkorGremlin/issues/143), it did not, and the p95 of
  `indexed_read` was 38.0 ms, its p99 85.4 ms, and about 30% fewer requests completed.
- **Large replies cause the memory peak.** Without them, memory stayed below 190 MiB. Most of the peak is
  memory that the allocator has not returned yet; the data in use peaked at about 130 MiB. At most two large
  replies are read and converted at the same time.
