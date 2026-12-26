"""Checks graph selection by traversal source name.

multi_graph_check.py one   a server with the option "graph social"
multi_graph_check.py any   a server without the graph option, with writes allowed
"""
import os
import sys
from contextlib import closing

from gremlin_python.driver.driver_remote_connection import DriverRemoteConnection
from gremlin_python.driver.protocol import GremlinServerError
from gremlin_python.process.anonymous_traversal import traversal
from redis import Redis

URL = f"ws://127.0.0.1:{os.environ['FALKORGREMLIN_TEST_GREMLIN_PORT']}/gremlin"


def on(graph, run, username="default", password="secret"):
    with closing(DriverRemoteConnection(URL, graph, username=username, password=password)) as remote:
        return run(traversal().with_remote(remote))


def fails(graph, run, code, text, **login):
    try:
        on(graph, run, **login)
    except GremlinServerError as error:
        assert error.status_code == code and text in str(error), error
    else:
        raise AssertionError(f"expected {text!r} for the graph {graph!r}")


def count(g):
    return g.V().count().next()


def names(g):
    return sorted(g.V().values("name").to_list())


def one():
    assert on("g", names) == on("social", names) == ["Alice", "Bob", "Carol"]
    fails("fraud", count, 498, "only serves the graph 'social'")


def any_graph():
    with Redis(port=int(os.environ["FALKORGREMLIN_TEST_VALKEY_PORT"]), password="secret") as redis:
        assert "Alice" in on("social", names)
        for graph in ("g", "fraud", "two words"):
            assert not redis.exists(graph)
            fails(graph, count, 500, f"Graph '{graph}' does not exist")
            # A failed read must not create the graph, but a write does.
            assert not redis.exists(graph)
            on(graph, lambda g: g.add_v("Tmp").property("name", graph).iterate())
            assert on(graph, names) == [graph]
        assert redis.execute_command("GRAPH.RO_QUERY", "fraud", "MATCH (n:Tmp) RETURN n.name")[1] == [[b"fraud"]]
        redis.set("text", "not a graph")
        fails("text", count, 500, "wrong Redis type")
        fails("text", lambda g: g.add_v("Tmp").iterate(), 500, "wrong Redis type")
        fails("", count, 498, "Graph names must have")
        fails("a\nb", count, 498, "Graph names must have")

        # Users reach only the graphs that their ACL allows, whether or not those exist.
        writer = {"username": "writer", "password": "writerpass"}
        assert "Alice" in on("social", names, **writer)
        for graph in ("fraud", "missing"):
            fails(graph, count, 500, "NOPERM", **writer)
            fails(graph, lambda g: g.add_v("Tmp").iterate(), 500, "NOPERM", **writer)
        assert not redis.exists("missing") and on("fraud", names) == ["fraud"]
        redis.delete("g", "fraud", "two words", "text")


if __name__ == "__main__":
    one() if sys.argv[1] == "one" else any_graph()
    print(f"Graph selection passed with {sys.argv[1]} graph")
