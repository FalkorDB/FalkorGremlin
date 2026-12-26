# Roadmap

Status on 2026-12-26, version 0.2.0 (tagged, not published). This page orders the work on
traversals, operations, and releases. [Protocol compatibility](protocol-roadmap.md)
has its own page, and the [compatibility matrix](compatibility-matrix.md) lists
every TinkerPop scenario.

## Where the project stands

FalkorGremlin runs common read traversals and a useful set of writes from the
standard Java and Python 3.8 drivers. Each traversal becomes one FalkorDB query.

| Area | Status |
| --- | --- |
| Reads | Traversal, filters with comparisons and combined predicates, ordering, paging, labels, paths, `union()`, `choose()`, `coalesce()`, `optional()`, `fold()`, `sum()`, `min()`, `max()`, `mean()`, `project()`, `group()`, `groupCount()`, `unfold()`, `repeat()` with `times()`, `until()`, and `emit()`, `match()`, and `local()` work |
| Writes | Create, update, merge, and delete work when `allow-writes` is on, also for single properties. Transactions do not |
| Compatibility | 355 of 2,095 TinkerPop 3.8.3 scenarios pass, 1,688 are rejected, 14 are skipped, and 38 differ |
| Correctness | 36 of the 38 differences come from FalkorDB storing every integer as 64 bits. The other two count so many walks that they reach the query timeout. Unsupported steps are meant to fail with an error, not return a wrong result |
| Operations | Loopback by default, remote access with TLS, several graphs per server, Valkey Cluster, no metrics |
| Releases | 0.2.0 is tagged but not published, so users must build from source. The full test suites run on x86-64 Linux with FalkorDB 6.4.0 on Valkey and Redis |

The pass rate understates everyday use: the suite also covers graph algorithms,
date and string functions, and data types that FalkorDB cannot store. Progress is
better judged by whether common application queries work.

## Priorities

1. Make it possible to install and connect to.
2. Support the queries that applications use most.
3. Extend the protocol, then add specialized steps on request.

"Newly unlocked" is how many more rejected scenarios have all their missing steps
covered when that milestone is done after the earlier ones. It is an **upper bound**,
because some scenarios also need argument forms or data types that stay
unsupported.

| Milestone | Goal | Size | Newly unlocked, at most |
| --- | --- | --- | --- |
| 1. First release (0.1) | Users can install and connect | M | – |
| 2. Everyday filters (0.2) | Common `where` conditions work | S | 309 |
| 3. Aggregation and projection (0.3) | Reports and API responses work | L | 280 |
| 4. Repeat and match (0.4) | Variable-depth traversals work | L | 134 |
| 5. Protocol options | Clients can set timeouts and batch sizes | S | – |

### 1. First release (0.1)

- **Focused AI review.** Done: a review of the query compiler, authentication, and
  writes as a whole (#21).
- **Network access.** Done: an opt-in bind address, which requires TLS for remote
  connections.
- **Packages.** Ready: a manual workflow run on a version tag publishes modules for x86-64 and arm64 Linux
  with checksums, and a container image that includes FalkorDB.
- **Supported versions.** Done: FalkorDB 6.4 and later only. CI tests 6.4.0 on
  Valkey and Redis, with TinkerPop 3.8.3 and a pinned Rust version.
- **Security.** Done: CI fuzzes the GraphBinary decoder, which reads input before
  authentication, and the compiler. The FalkorDB security policy applies.
- **Whole-graph deletes.** Done: `g.V().drop()` is rejected unless `allow-drop-all`
  is on. `property()` directly after `V()` is already rejected.

**Done when** a new user can install a published build, connect from another
host over TLS, and run the README examples.

### 2. Everyday filters (0.2)

- Done: `P.gt`, `gte`, `lt`, `lte`, `between`, `inside`, `outside`, and combined or
  negated predicates.
- Done: `hasNot(key)`, `has(key)`, `has(label, key, value)`, `is()`, `and()`, `or()`,
  and `filter()`.
- Done: remaining forms of existing steps: `values()` without keys, `hasLabel()` with
  predicates, `T` tokens as `has()` keys, and `bothV()`.
- Done: split `compiler.rs` into modules before adding more steps to it.

**Done when** each form matches TinkerGraph in differential tests, including
missing properties and mixed types.

### 3. Aggregation and projection (0.3)

- Done: `fold()`, `sum()`, `min()`, `max()`, and `mean()`.
- Done: `project()`, with traversals inside `by()`.
- Done: `group()` and `groupCount()`.
- Done: `unfold()`, `select(keys)`, `select(values)`, and `Scope.local` for `count()`, `order()`,
  `limit()`, `range()`, and `skip()`.
- Done: `coalesce()`, `optional()`, and `constant()`.
- Done: `tail()`, after `order()`.
- Done: `local()`, with `order()`, range steps, `dedup()`, and `count()` for each traverser.
- Done: `properties()` and property deletion.

The design is agreed in #31. The work is split into #58 to #64, in that order, and #78.

**Done when** the steps still compile to one query, results stay within the
existing limits, and empty input matches Gremlin.

### 4. Repeat and match (0.4)

- Done: `repeat()` with `times()`, `until()`, and `emit()`, up to 10 loops.
- Done: `simplePath()` and `cyclicPath()`.
- Done: `match()`, for patterns that follow from one variable.

The design is agreed in #32. FalkorDB's variable-length paths leave out walks that use
an edge twice, so the inner traversal is compiled once per loop, and a loop without a
limit is rejected. The work is split into #65 to #67.

**Done when** cyclic graphs match TinkerGraph and a runaway traversal ends at the
query timeout.

### 5. Protocol options

Done: `evaluationTimeout`, `userAgent`, `materializeProperties`, and `batchSize`. The
[protocol roadmap](protocol-roadmap.md) has the details.

## Later, when users ask

- `inject()`, and string, number, date, and list functions. `inject()` appears in
  366 rejected scenarios, but 334 of them also need other missing steps.
- `aggregate()`, `cap()`, `sack()`, `tree()`, and other side effects.
- `ReadOnlyStrategy`, `SubgraphStrategy`, and `PartitionStrategy`.
- Metrics and slow-query logs.
- TinkerPop 4, once 4.0.0 is released. The latest version is 4.0.0-beta.4.

## Blocked by FalkorDB

| Feature | What is missing |
| --- | --- |
| `tx()`, commit, and rollback | Transactions that span requests |
| `list` and `set` cardinality, meta-properties | More than one value per property, and properties on properties |
| Original integer widths | Integers are stored only as 64 bits |

## Not planned

Lambdas, Gremlin scripts on the 3.8 endpoint, and GraphSON 1 and 2.

## Decisions

| Question | Decision (2026-12-25) |
| --- | --- |
| Which FalkorDB versions are supported? | 6.4 and later. The module refuses to load with earlier versions |
| Allow connections from other hosts? | Yes, opt-in and with TLS |
| Guard `g.V().drop()`? | Yes, behind a separate module option |
| Is a human review required for merging? | No. AI review and passing CI are enough |
| Do elements of lists that `fold()` makes inside a result count toward `max-results`? | Yes (2026-12-26) |
| How many loops may `repeat()` run? | 10, and `until()` needs a limit (2026-12-26) |

## Measuring progress

- No scenario that passes may regress. CI fails when a result differs from the
  committed baseline, so a baseline update that removes a pass needs a stated reason.
- No new differences from Gremlin without a documented reason.
- Before 0.2, collect a small set of real application queries and track how many
  run. Use it, not the scenario count, to reorder milestones.
