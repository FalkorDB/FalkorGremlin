# Protocol compatibility roadmap

FalkorGremlin implements one protocol: sessionless TinkerPop 3.8 bytecode over
WebSocket with GraphBinary v1. This page records what is supported today, the
decision for each candidate extension, and the tests each one needs before
implementation starts.

## Supported today

| Aspect | Supported | Everything else |
| --- | --- | --- |
| Tested clients | Java driver and `gremlinpython` 3.8.3 | Other 3.x versions and languages may work but are untested. 4.x drivers cannot connect |
| Transport | WebSocket, with TLS for remote access | HTTP requests are not served |
| Serializer | `application/vnd.graphbinary-v1.0` | Unsupported, including `-stringd` variants and all GraphSON versions. A text frame closes the connection |
| Request form | `bytecode` op on the `traversal` processor | `eval` scripts, sessions, and other processors are rejected |
| Authentication | SASL PLAIN with a Valkey ACL user | No other mechanism |
| Request arguments | `gremlin`, `aliases` (only `g`, whose value names the graph), and the options `evaluationTimeout`, `batchSize`, `userAgent`, and `materializeProperties` (`tokens` only), also through `with()` on the traversal source | Other arguments and traversal strategies are rejected |
| Responses | A `407` challenge before the first request on a connection is answered, then one message per request: status `200` with all results, or an error. With `batchSize`, partial `206` messages come before the final `200` | Results are never split unless the request asks for it |

## Decisions

| Candidate | Decision | Order |
| --- | --- | --- |
| 3.8 request options | Done | – |
| 3.8 result batching | Done | – |
| GraphSON 3 on the 3.8 endpoint | Defer until a user needs it | – |
| GraphSON 1 and 2 | Decline | – |
| Gremlin scripts (`eval`) on the 3.8 endpoint | Decline | – |
| TinkerPop 4 | Separate project, once 4.0.0 is released | 1 |

### 3.8 request options

**Scope.** Drivers send per-request options, such as a timeout or a user agent.

- `evaluationTimeout`: may lower `query-timeout-ms` for one request, never raise it.
- `userAgent`: accepted and ignored.
- `materializeProperties`: accept `tokens`, which matches current behavior
  because elements are returned as references. Reject `all`.
- Unknown options stay rejected.

**Tests first.** Java and Python drivers send each option both as a request
argument and through `with()` on the traversal source. A lowered timeout ends a
slow query, a raised one has no effect, and invalid values are rejected.

### 3.8 result batching

**Scope.** Honor `batchSize` by sending `206` messages followed by a final
`200`. `max-results` and the 16 MiB backend reply limit still apply, because the
FalkorDB reply is read in full first. Batching reduces message size, not server
memory use.

**Tests first.** Wire checks for result counts of zero, one, exactly one batch,
and one more than a batch. Both drivers return identical results with and
without batching. Closing the connection mid-stream releases its slot, and an
error never follows a final `200`.

### GraphSON 3 on the 3.8 endpoint

**Reason to defer.** The 3.8 Java and Python drivers already support GraphBinary
v1, so a second serializer doubles the encoding surface without unlocking
traversals. A concrete client that cannot use GraphBinary would reopen this.

**Tests first.** The integration and wire suites run once per serializer, with
the same size, depth, and value-count limits as GraphBinary.

### Declined on the 3.8 endpoint

- **GraphSON 1 and 2** are older formats that GraphSON 3 supersedes.
- **`eval` scripts** need a Gremlin parser. Embedding one makes sense only as
  part of TinkerPop 4, where text is the request language.

**Scope.** No decoder, encoder, or parser is added to the 3.8 endpoint for these.

**Tests to keep.** Wire checks that a GraphSON 1 or 2 message, as a text or a
binary frame, returns no results and closes the connection or fails with an
error; that an `eval` request fails with status `498`; and that the listener
still serves a valid GraphBinary request afterwards. Any of these not covered by
the current suites is added with the first change to the 3.8 endpoint.

### TinkerPop 4

TinkerPop 4 is a different protocol and request language, not a newer 3.8. As of
4.0.0-beta.4:

| | 3.8 | 4.0 |
| --- | --- | --- |
| Transport | WebSocket | HTTP/1.1 `POST` |
| Traversal encoding | `Bytecode` | Gremlin text parsed by the `gremlin-lang` grammar |
| Request body | GraphBinary or GraphSON | JSON by default |
| Response format | GraphBinary v1 or GraphSON | Chosen by the `Accept` header; language drivers use GraphBinary v4 |
| Authentication | SASL | HTTP Basic |
| Transactions | Sessions (protocol feature; FalkorGremlin rejects them) | Explicit transactions over HTTP; sessions are removed |

**Scope.**

- A separate HTTP listener with its own option, off by default. The 3.8 endpoint
  is unchanged.
- A bounded `gremlin-lang` parser that produces the compiler's existing
  instruction list, so both protocols share one compiler and one set of
  traversal semantics.
- A separate GraphBinary v4 codec. It does not extend the v1 codec.
- HTTP Basic credentials map to Valkey ACL users, as SASL PLAIN does today.
- Transactions stay unsupported until FalkorDB can provide isolation, commit,
  and rollback across requests.

**Entry criteria.** 4.0.0 is released and the 3.8 compatibility suite runs in CI.

**Tests first.** The upstream 4.0 Gherkin suite runs with its own baseline. Fuzz
or property tests cover the parser's size and depth limits. A differential check
confirms that equivalent 3.8 and 4.0 requests compile to the same query.

## Rules for every change

1. The 3.8 integration and compatibility suites stay in CI and must pass.
2. A protocol change does not change traversal semantics, or the reverse.
3. The "Supported today" table and the README change in the same pull request as
   the implementation.
4. Unsupported versions, serializers, and options fail with an explicit error.
