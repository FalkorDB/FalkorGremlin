import os
from contextlib import closing, contextmanager

from gremlin_python.driver.driver_remote_connection import DriverRemoteConnection
from gremlin_python.driver.protocol import GremlinServerError
from gremlin_python.process.anonymous_traversal import traversal
from gremlin_python.process.graph_traversal import __
from gremlin_python.process.traversal import Order
from redis import Redis


@contextmanager
def gremlin(user):
    port = os.environ["FALKORGREMLIN_TEST_GREMLIN_PORT"]
    with closing(DriverRemoteConnection(
        f"ws://127.0.0.1:{port}/gremlin", "g", username=user, password=f"{user}pass"
    )) as remote:
        yield traversal().with_remote(remote)


with Redis(port=int(os.environ["FALKORGREMLIN_TEST_VALKEY_PORT"]), password="secret") as redis:
    with gremlin("writer") as g:
        alice = g.V().has("name", "Alice").next()
        vertex = g.add_v("WriterTest").property("name", "Before").next()
        updated_vertex = g.V(vertex.id).property("name", 'After "update"').next()
        assert updated_vertex.id == vertex.id
        edge = g.V(alice.id).add_e("WRITER_TEST").to(__.V(vertex.id)).property("weight", 1).next()
        assert edge.outV.id == alice.id and edge.inV.id == vertex.id and edge.label == "WRITER_TEST"
        assert g.E(edge.id).property("weight", 2).next().id == edge.id
        assert g.V(vertex.id).values("name").next() == 'After "update"'
        edge_reply = redis.execute_command(
            "GRAPH.RO_QUERY", "social",
            "MATCH (:Person {name:'Alice'})-[r:WRITER_TEST]->(:WriterTest) RETURN r.weight",
        )
        assert edge_reply[1] == [[2]], edge_reply
        weights = g.V().has("name", "Alice").out_e("WRITER_TEST").values("weight").to_list()
        assert weights == [2], weights

        g.add_v("IterateTest").iterate()
        assert g.V().has_label("IterateTest").count().next() == 1
        g.V().has_label("IterateTest").drop().iterate()

        # drop() removes exactly the selected elements; missing and duplicate IDs are harmless.
        def count(pattern):
            return redis.execute_command("GRAPH.RO_QUERY", "social", f"MATCH {pattern} RETURN count(*)")[1][0][0]

        redis.execute_command(
            "GRAPH.QUERY", "social",
            "UNWIND range(1, 5) AS i CREATE (a:DropTest {i:i})-[:DROP_TEST {i:i}]->(:DropTarget {i:i}), (a)-[:DROP_LOOP]->(a)",
        )
        total = count("(v)")
        assert g.V().has_label("DropTest").out_e("DROP_TEST").has("i", 1).drop().to_list() == []
        assert count("()-[:DROP_TEST]->()") == 4 and count("(v)") == total
        g.V().has_label("DropTest").order().by("i", Order.desc).limit(2).drop().iterate()
        assert g.V().has_label("DropTest").order().by("i").values("i").to_list() == [1, 2, 3]
        assert count("()-[:DROP_TEST]->()") == 2 and count("()-[:DROP_LOOP]->()") == 3
        g.V().has_label("DropTest").both_e("DROP_LOOP").drop().iterate()
        assert count("()-[:DROP_LOOP]->()") == 0
        g.V().has_label("DropTest").out("DROP_TEST").drop().iterate()
        assert g.V().has_label("DropTarget").order().by("i").values("i").to_list() == [1, 4, 5]
        target = g.V().has_label("DropTarget").next()
        for _ in range(2):
            g.V(target.id, target.id).drop().iterate()
            assert count("(:DropTarget)") == 2
        g.V().has_label("DropTest").drop().iterate()
        g.V().has_label("DropTarget").drop().iterate()
        assert count("(v)") == total - 10

    for user in ("reader", "wrongwriter"):
        with gremlin(user) as g:
            if user == "reader":
                assert g.V(vertex.id).values("name").next() == 'After "update"'
            try:
                g.add_v("DeniedWrite").next()
            except GremlinServerError as error:
                assert error.status_code == 500 and "noperm" in str(error).lower(), error
            else:
                raise AssertionError(f"{user} unexpectedly wrote to the configured graph")
            try:
                g.V(vertex.id).drop().iterate()
            except GremlinServerError as error:
                assert error.status_code == 500 and "noperm" in str(error).lower(), error
            else:
                raise AssertionError(f"{user} unexpectedly dropped a vertex")

    reply = redis.execute_command(
        "GRAPH.RO_QUERY", "social", "MATCH (v:DeniedWrite) RETURN count(v)"
    )
    assert reply[1] == [[0]], reply
    reply = redis.execute_command(
        "GRAPH.RO_QUERY", "social", "MATCH (v:WriterTest) RETURN count(v)"
    )
    assert reply[1] == [[1]], reply
    print("Gremlin vertex and edge writes, persisted updates, and write ACLs passed")
