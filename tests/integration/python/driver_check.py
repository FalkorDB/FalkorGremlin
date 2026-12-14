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
    print("Python Gremlin 3.8.1 checks passed")
finally:
    remote.close()

blocked = DriverRemoteConnection(
    f"ws://127.0.0.1:{os.getenv('FALKORGREMLIN_TEST_GREMLIN_PORT', '18182')}/gremlin",
    "g",
    username="blocked",
    password="blockedpass",
)
try:
    try:
        traversal().withRemote(blocked).V().count().next()
    except GremlinServerError:
        pass
    else:
        raise AssertionError("A Valkey user without GRAPH.RO_QUERY permission succeeded")
finally:
    blocked.close()
