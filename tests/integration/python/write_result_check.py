"""Checks that callers can tell a write that was applied but has an incomplete result from others.

Expects RESULTSET_SIZE 2 and writes to be enabled. Sets RESULTSET_SIZE to 0 for a moment.
"""
import os
from contextlib import closing

from gremlin_python.driver.driver_remote_connection import DriverRemoteConnection
from gremlin_python.driver.protocol import GremlinServerError
from gremlin_python.process.anonymous_traversal import traversal
from gremlin_python.process.graph_traversal import __
from gremlin_python.process.traversal import Merge, P, T
from redis import Redis

LABEL = "WriteResultPython"


def applied(write):
    try:
        write.to_list()
    except GremlinServerError as error:
        assert error.status_code == 599, error
        assert "the write was applied" in str(error).lower(), error
        assert "may have been" not in str(error), error
    else:
        raise AssertionError("an incomplete result must be reported")


with closing(DriverRemoteConnection(
    f"ws://127.0.0.1:{os.environ['FALKORGREMLIN_TEST_GREMLIN_PORT']}/gremlin", "g",
    username="default", password="secret",
)) as remote:
    g = traversal().with_remote(remote)
    vertices = g.V().has_label(LABEL)
    edges = g.E().has_label(LABEL)
    try:
        for n in range(4):
            vertex = g.add_v(LABEL).property("n", n).next()
            g.V(vertex.id).add_e(LABEL).to(__.V(vertex.id)).property("n", n).iterate()

        # A result of exactly RESULTSET_SIZE elements is complete.
        for elements in (vertices, edges):
            written = elements.clone().has("n", P.lt(2)).property("fits", True).to_list()
            assert len(written) == 2, written
            assert elements.clone().has("fits", True).count().next() == 2
            assert elements.clone().has("n", 9).property("fits", True).to_list() == []

            applied(elements.clone().property("active", True))
            assert elements.clone().has("active", True).count().next() == 4

            elements.clone().property("quiet", True).iterate()
            assert elements.clone().has("quiet", True).count().next() == 4

        edge = edges.clone().has("n", 1).property("ends", True).next()
        assert edge.label == LABEL and edge.outV.id == edge.inV.id and edge.outV.label == LABEL, edge

        applied(g.merge_v({T.label: LABEL}).option(Merge.on_match, {"merged": True}))
        assert vertices.clone().has("merged", True).count().next() == 4
        assert len(g.merge_v({T.label: LABEL, "n": 1}).to_list()) == 1

        batched = g.with_("batchSize", 1).V().has_label(LABEL)
        assert len(batched.clone().has("n", P.lt(2)).property("fits", True).to_list()) == 2
        applied(batched.clone().property("batched", True))
        assert vertices.clone().has("batched", True).count().next() == 4

        # Then FalkorDB returns no rows, not even for a single element.
        with Redis(port=int(os.environ["FALKORGREMLIN_TEST_VALKEY_PORT"]), password="secret") as redis:
            redis.execute_command("GRAPH.CONFIG", "SET", "RESULTSET_SIZE", 0)
            try:
                applied(vertices.clone().property("hidden", True))
                applied(g.add_v(LABEL).property("n", 4))
                # Without a change, FalkorDB's statistics are empty as well.
                applied(g.merge_v({T.label: LABEL, "n": 1}))
                vertices.clone().property("quiet", False).iterate()
            finally:
                redis.execute_command("GRAPH.CONFIG", "SET", "RESULTSET_SIZE", 2)
        assert vertices.clone().has("hidden", True).count().next() == 4
        assert vertices.clone().has("quiet", False).count().next() == 5
        assert vertices.clone().count().next() == 5
    finally:
        vertices.clone().drop().iterate()
print("Python tells complete write results from incomplete ones")
