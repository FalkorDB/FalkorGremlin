import os
from contextlib import closing

from gremlin_python.driver.driver_remote_connection import DriverRemoteConnection
from gremlin_python.process.anonymous_traversal import traversal
from gremlin_python.process.graph_traversal import __
from redis import Redis


graph = "repeat_count"
port = os.environ["FALKORGREMLIN_TEST_GREMLIN_PORT"]
with Redis(port=int(os.environ["FALKORGREMLIN_TEST_VALKEY_PORT"]), password="secret") as redis, closing(
    DriverRemoteConnection(f"ws://127.0.0.1:{port}/gremlin", graph, username="default", password="secret")
) as remote:
    g = traversal().with_remote(remote)
    try:
        redis.execute_command("GRAPH.QUERY", graph, "CREATE (:Hub), (:Odd)")
        assert g.V().repeat(__.out()).times(2).count().next() == 0

        redis.execute_command(
            "GRAPH.QUERY", graph, "MATCH (hub:Hub) UNWIND range(1, 77) AS unused CREATE (hub)-[:walk]->(hub)"
        )
        redis.execute_command(
            "GRAPH.QUERY", graph,
            "MATCH (hub:Hub), (odd:Odd) CREATE (hub)-[:writtenBy]->(hub), (odd)-[:writtenBy]->(odd)",
        )
        # Each walk can repeatedly use the same edge. Adding the isolated self-loop's one
        # walk forces a count that a double would round, near the signed 64-bit limit.
        expected = 78**10 + 1
        assert g.V().repeat(__.out()).times(10).count().next() == expected
        assert (
            g.V().repeat(__.out()).times(5).as_("a").out("writtenBy").as_("b").select("a", "b").count().next()
            == 78**5 + 1
        )
    finally:
        redis.delete(graph)

print("Exact bounded repeat counts passed")
