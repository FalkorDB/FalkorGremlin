# Roadmap

Status on 2026-12-27. The latest published release is 0.2.0. The compatibility
numbers below describe the committed matrix on `main`. Protocol details live in
the [protocol roadmap](protocol-roadmap.md).

## Shipped milestones

| Release | Milestone | What shipped |
| --- | --- | --- |
| [0.1.0](https://github.com/FalkorDB/FalkorGremlin/tree/v0.1.0) | Install and connect | Module and container build recipes, the TinkerPop 3.8 GraphBinary endpoint, TLS for remote access, ACL authentication, common reads, and opt-in writes |
| [0.2.0](https://github.com/FalkorDB/FalkorGremlin/releases/tag/v0.2.0) | Everyday filters | Comparison and combined predicates, `has(key)`, `hasNot()`, `is()`, nested filters, and more forms of `has()`, `hasLabel()`, `values()`, and edge traversal |
| 0.2.0 | Aggregation and projection | `fold()`, numeric reductions, `group()`, `groupCount()`, `project()`, `unfold()`, local collection operations, `coalesce()`, `optional()`, `constant()`, `tail()`, `local()`, and `properties()` with property deletion |
| 0.2.0 | Bounded loops and pattern matching | `repeat()` with `times()`, `until()`, and `emit()` up to 10 loops, `simplePath()`, `cyclicPath()`, and `match()` patterns that follow from one variable |
| 0.2.0 | Operations and protocol options | Graph selection, Valkey Cluster, and `evaluationTimeout`, `batchSize`, `materializeProperties`, and `userAgent` |
| 0.2.0 | Distribution | Published Linux modules and container images for x86-64 and arm64 |

FalkorGremlin compiles each traversal to one parameterized FalkorDB query.
Writes require `allow-writes` and the corresponding ACL permissions. The
`allow-drop-all` option guards recognized traversal forms that can delete every
element or property. [Write behavior](../README.md#opt-in-writes)

The module listens on loopback by default and requires TLS for remote access.
CI tests FalkorDB 6.4.2 on Valkey and Redis, checks the packaged module with the oldest
supported version, 6.4.0, and fuzzes the GraphBinary decoder and compiler. See the [changelog](../CHANGELOG.md) for release details and upgrade notes.

The design discussions record the pre-release review and the tradeoffs behind
aggregation and bounded loops. [#21](https://github.com/FalkorDB/FalkorGremlin/issues/21) ·
[#31](https://github.com/FalkorDB/FalkorGremlin/issues/31) ·
[#32](https://github.com/FalkorDB/FalkorGremlin/issues/32)

## TinkerPop 3.8.3 baseline

| Result | Scenarios |
| --- | ---: |
| Pass | 375 |
| Unsupported | 1,666 |
| Mismatch | 40 |
| Skipped upstream | 14 |
| Harness error | 0 |
| Total | 2,095 |

All forty mismatches reflect FalkorDB's 64-bit integer representation.
The compatibility suite also includes graph algorithms and data types outside the
supported subset. Application smoke tests measure representative driver queries
alongside the upstream scenario count. [Compatibility matrix](compatibility-matrix.md) ·
[Repeat-count diagnostics](repeat-count-diagnostics.md)

## Post-0.2.0 work on main

Production readiness comes first. These results are on `main` after 0.2.0,
listed in roadmap priority order.

1. Added an application read and write workload to both drivers' tests on Valkey and Redis. [#84](https://github.com/FalkorDB/FalkorGremlin/issues/84)
2. Exposed aggregate connection and request outcomes through `INFO`. [#85](https://github.com/FalkorDB/FalkorGremlin/issues/85)
3. Reproduced the two repeat-count timeouts and benchmarked a count-only optimization that preserves edge reuse and both expected counts. [#86](https://github.com/FalkorDB/FalkorGremlin/issues/86)
4. Added property filters after `properties()`. [#87](https://github.com/FalkorDB/FalkorGremlin/issues/87)
5. Added property comparison on labeled elements with `where().by()`. [#88](https://github.com/FalkorDB/FalkorGremlin/issues/88)
6. Fixed the two Grateful Dead repeat-count timeouts by aggregating walk multiplicities with exact integer arithmetic. [#97](https://github.com/FalkorDB/FalkorGremlin/issues/97)

## Later, when users ask

- `inject()` and string, number, date, and list functions.
- `aggregate()`, `cap()`, `sack()`, `tree()`, and other side effects.
- `ReadOnlyStrategy`, `SubgraphStrategy`, and `PartitionStrategy`.
- Slow-query logs.
- The TinkerPop 4 protocol project starts after upstream ships a stable 4.0.0
  release and the 3.8 compatibility suite runs in CI. [Protocol roadmap](protocol-roadmap.md#tinkerpop-4)

## Blocked by FalkorDB

| Feature | Backend requirement |
| --- | --- |
| `tx()`, commit, and rollback | Transactions that span requests. [#34](https://github.com/FalkorDB/FalkorGremlin/issues/34) |
| `list` and `set` cardinality, meta-properties | More than one value per property, and properties on properties |
| Original integer widths | Preserve the width of stored integers |

## Not planned

Lambdas, Gremlin scripts on the 3.8 endpoint, and GraphSON 1 and 2.

## Measuring progress

- The compatibility suite detects regressions against the committed baseline, including a change in
  what causes a mismatch.
  Document the reason for any lost pass or new difference from TinkerGraph.
- Use application smoke tests and upstream scenarios together when prioritizing
  further traversal coverage. [Application workloads](application-workloads.md) records
  what public projects send and what is still rejected.
- Include nested `fold()` list elements in the `max-results` limit. Require an
  explicit bound for `until()`.
