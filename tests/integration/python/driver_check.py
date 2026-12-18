import os

from gremlin_python.driver.driver_remote_connection import DriverRemoteConnection
from gremlin_python.process.anonymous_traversal import traversal
from gremlin_python.driver.protocol import GremlinServerError

remote = DriverRemoteConnection(
    f"ws://127.0.0.1:{os.getenv('FALKORGREMLIN_TEST_GREMLIN_PORT', '18182')}/gremlin",
    "g",
    username="default",
    password="secret",
)
g = traversal().withRemote(remote)
try:
    count = g.V().count().next()
    names = g.V().hasLabel("Person").out("KNOWS").values("name").toList()
    edge = g.V().has("name", "Alice").outE("KNOWS").next()
    if count != 3 or sorted(names) != ["Alice", "Bob", "Bob", "Carol"]:
        raise AssertionError(f"Unexpected Python results: {count}, {names}")
    if edge.label != "KNOWS":
        raise AssertionError(f"Expected a native KNOWS edge, got {edge}")
    alice = g.V().has("name", "Alice")
    assert alice.next().label == "Person"
    assert g.V().hasLabel("Employee").label().next() == "Person"
    assert g.V().has("name", "Alice").values("active").next() is True
    score = g.V().has("name", "Alice").values("score").next()
    assert type(score) is float and score == 1.0000000000000002
    samples = g.V().has("name", "Alice").values("samples").next()
    assert samples == [1, score] and type(samples[1]) is float
    assert g.V().has("wide", float(2**63)).count().next() == 1
    try:
        g.add_v("DisabledWrite").next()
    except GremlinServerError as error:
        assert error.status_code == 498 and "writes are disabled" in str(error), error
    else:
        raise AssertionError("Gremlin writes must be opt-in")
    assert g.V().count().next() == 3
    print("Python Gremlin 3.8.1 checks passed")
finally:
    remote.close()

for user, denial in (
    ("reader", None),
    ("blocked", "graph.ro_query"),
    ("wronggraph", "permissions to access a key"),
):
    remote = DriverRemoteConnection(
        f"ws://127.0.0.1:{os.getenv('FALKORGREMLIN_TEST_GREMLIN_PORT', '18182')}/gremlin",
        "g",
        username=user,
        password=f"{user}pass",
    )
    try:
        try:
            count = traversal().withRemote(remote).V().count().next()
        except GremlinServerError as error:
            assert denial and error.status_code == 500, error
            assert "noperm" in str(error).lower() and denial in str(error).lower(), error
        else:
            assert denial is None and count == 3, (user, count)
    finally:
        remote.close()
