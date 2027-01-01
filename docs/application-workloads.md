# Application workloads

The TinkerPop scenarios show which steps work. This page records what applications
send, to choose what to support next. On 2027-01-01, 42 traversals from 18 public
projects ran against `main` before grouped reductions were added. Labels and property
names were shortened, and some traversals were reduced to the part that matters. They ran on a
graph without matching data, so the check covers acceptance, not results.

| | Accepted |
| --- | ---: |
| Before | 15 of 42 |
| With `sum()`, `mean()`, `min()`, and `max()` for the values of `group()` | 17 of 42 |
| With `valueMap()` and `elementMap()` in `by()` | 20 of 42 |

## Chosen: numeric reductions in groups

| Workload | Traversal | Expected result |
| --- | --- | --- |
| [Money sent from each account](https://github.com/aerospike/aerospike-graph/blob/0af9b87902d9516c4dc5faef3c36a1de6c84fd17/python/transactions/transactions_between_users.py) | `g.V().hasLabel("Account").group().by("accountId").by(outE("Transaction").values("amount").sum())` | One map from account to total. Accounts that sent nothing are left out |
| [Mean risk score by group](https://github.com/its-arnavtech/Project-Argus/blob/2c3a3d9b796ebf81f4804525ca1ff396a798d47e/ml/inference/inference_service.py) | `g.V().hasLabel("Account").has("gnn_risk_score").group().by("is_ring_member").by(values("gnn_risk_score").mean())` | One map from `true` and `false` to a double |

Without these, an application must request `group().by(key).by(values(...).fold())`, which
returns every single value and counts them all toward `max-results`, and then add
them up itself.

This was the smallest change that unblocks a recorded workload. The driver checks compare
it with TinkerGraph, including groups without values, empty results, and mixed number types. They also check
that integer sums are exact and that a sum outside the 64-bit range is an error.

## Chosen next: maps in by()

| Workload | Traversal | Expected result |
| --- | --- | --- |
| [A node with its neighbors](https://github.com/nbtrieu/cpg-fastapi-backend/blob/8ff318cb3b375ad25ea45025fbda378509de30fc/app/gremlin_queries.py) | `g.V().hasLabel(label).has(key, value).project("properties", "connected_nodes").by(valueMap()).by(both().valueMap().fold())` | One map for each node, with its properties and a list of those of its neighbors |
| [Edges by ID](https://github.com/awslabs/unified-kg-rag-on-aws/blob/47ad8dc0b228bd0cde82a90d8e1c460feb81894b/unified_kg_rag/adapters/storage/neptune_indexer.py) | `g.E().has("id", within(ids)).project("props", "label", "source_id").by(valueMap()).by(label()).by(outV().values("id"))` | One map for each edge, with its properties in a nested map |

Without these, an application needs another request for the properties, or must list every
property key. This was the first limit for five of the traversals. Three work now; the other
two need `sum()` in `coalesce()` and a `project()` in `by()`.

## Still rejected

| Blocked by | Traversals | Examples |
| --- | ---: | --- |
| `fold().coalesce(unfold(), addV(...))` | 4 | The older way to add a vertex only if it is missing, in a [knowledge graph indexer](https://github.com/awslabs/unified-kg-rag-on-aws/blob/47ad8dc0b228bd0cde82a90d8e1c460feb81894b/unified_kg_rag/adapters/storage/neptune_indexer.py) and a [package explorer](https://github.com/tweag/nixpkgs-graph-explorer/blob/733f8e616d978244f53dca22c0b05248a68aed10/api/explorer/api/graph.py). `mergeV()` does the same and is supported |
| Steps after `dedup()`, such as `project()` and `group()` | 3 | Users who share a device in a [fraud investigation](https://github.com/Aerospike-langgraph/fraud_investigation/blob/fbc1095a92fa0b23fe4951df1935fbee86127e03/backend/services/graph_service.py) |
| `valueMap(true)` | 2 | Claims in a [fraud detection sample](https://github.com/aws-samples/sample-fraud-detection-on-aws/blob/ca76ff67cc73c449a31ea08d32d2c9edb5379bc9/insurance-fraud/graph-based-detection/auto-insurance-fraud-detection/lambda-functions/fraud-detection/lambda_function.py). `elementMap()` also returns the ID and label |
| `project()` after `fold()` | 2 | A page of results with the total |

The other eleven are blocked by eleven different limits, such as `sum()` inside `coalesce()` for the
totals in a [fraud demo](https://github.com/aerospike-examples/graph-fraud-demo/blob/609243c7b7a262662173531ac1de90be3fc01113/backend/services/graph_service.py). Several traversals have more than
one; the table counts the first that the compiler reports.
