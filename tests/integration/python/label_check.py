"""Checks labels that FalkorDB matches natively: indexes, parallel edges, and unusual names."""

import os

import redis
from gremlin_python.driver.driver_remote_connection import DriverRemoteConnection
from gremlin_python.process.anonymous_traversal import traversal
from gremlin_python.process.graph_traversal import __
from gremlin_python.process.traversal import T

valkey = redis.Redis(
    port=int(os.environ["FALKORGREMLIN_TEST_VALKEY_PORT"]), password="secret", decode_responses=True
)


def cypher(query):
    return valkey.execute_command("GRAPH.QUERY", "social", query)


# A name of 512 bytes is the longest that FalkorDB accepts as an identifier.
QUOTED = ["Lab el", "it's", 'dou"ble', "back\\slash", "new", "é\u200b", "x]->(v1)", "$p0", "A|B", "l" * 512]
# These names cannot be written in a pattern, so they never match anything here.
OTHER = ["", "a`) DETACH DELETE (b", "a\nb", "l" * 513, "é" * 300]

connection = DriverRemoteConnection(
    f"ws://127.0.0.1:{os.environ['FALKORGREMLIN_TEST_GREMLIN_PORT']}/gremlin",
    "social",
    username="default",
    password="secret",
)
g = traversal().with_remote(connection)
before = g.V().count().next()
try:
    cypher("CREATE INDEX FOR (n:LabelCheck) ON (n.uid)")
    cypher("UNWIND range(1, 2000) AS i CREATE (:LabelCheck {uid: i, labelCheck: true})")
    # 1 -> 2 has three parallel edges, 2 -> 3 has two, and 3 -> 3 is a self-loop.
    cypher(
        "MATCH (a:LabelCheck {uid: 1}), (b:LabelCheck {uid: 2}), (c:LabelCheck {uid: 3}) "
        "CREATE (a)-[:LC]->(b), (a)-[:LC]->(b), (a)-[:LC2]->(b), (b)-[:LC]->(c), (b)-[:LC]->(c), (c)-[:LC]->(c)"
    )

    start = g.V().has("LabelCheck", "uid", 1)
    assert start.clone().values("uid").to_list() == [1]
    assert start.clone().out("LC").count().next() == 2
    assert start.clone().out("LC", "LC2", "LC").count().next() == 3
    assert start.clone().out("LC").out("LC").count().next() == 4
    assert start.clone().out("LC").out("LC").out("LC").count().next() == 4
    assert start.clone().out("LC").out("LC").dedup().count().next() == 1
    assert start.clone().out("LC").in_("LC").count().next() == 4
    assert start.clone().out("LC").has_label("LabelCheck").values("uid").to_list() == [2, 2]
    assert start.clone().out_e().has_label("LC").in_v().has_label("LabelCheck").count().next() == 2
    assert start.clone().repeat(__.out("LC")).times(2).count().next() == 4
    # Each loop starts a new query text, where label positions of the loop before are wrong.
    for length in range(1, 60):
        loop = __.has_label("LabelCheck").out("LC", "R" * length)
        walks = start.clone().repeat(loop).emit().times(3).count().next()
        assert walks == 2 + 4 + 4, (length, walks)
    assert start.clone().union(__.out("LC"), __.out("LC2")).count().next() == 3
    assert g.V().has("LabelCheck", "uid", 3).both("LC").count().next() == 4
    assert g.E().has_label("LC").count().next() == 5
    assert g.E().has_label("LC", "LC2", "LC").count().next() == 6
    assert g.V().has_label("LabelCheck").count().next() == 2000
    assert g.V().count().next() == before + 2000
    assert g.V().has_label("Nope").count().next() == g.E().has_label("Nope").count().next() == 0
    assert g.V().has_label("LabelCheck").has_label("Nope").count().next() == 0
    assert g.V().has_label("LabelCheck").out("Nope").count().next() == 0

    # Equal numbers of different types are different keys, also inside lists, which
    # the driver returns as tuples.
    cypher("UNWIND [1, 1.0, 1, 'a'] AS k CREATE (:GroupCheck {labelCheck: true, k: k})")
    cypher("CREATE (:GroupCheck {labelCheck: true, k: [1]}), (:GroupCheck {labelCheck: true, k: [1.0]}), (:GroupCheck {labelCheck: true})")
    keyed = g.V().has_label("GroupCheck").has("k")
    expected = [("1", 2), ("1.0", 1), ("'a'", 1), ("(1.0,)", 1), ("(1,)", 1)]
    for groups in (
        keyed.clone().group_count().by("k"),
        keyed.clone().values("k").group_count(),
        keyed.clone().group().by("k").by(__.count()),
    ):
        entries = groups.unfold().to_list()
        found = sorted((repr(key), count) for entry in entries for key, count in entry.items())
        assert found == sorted(expected), found
    assert g.V().has_label("GroupCheck").group_count().by(T.label).next() == {"GroupCheck": 7}

    # The update changes the property whose index finds the vertices.
    g.V().has("LabelCheck", "uid", 2000).property("uid", 2001).iterate()
    assert g.V().has("LabelCheck", "uid", 2000).count().next() == 0
    assert g.V().has("LabelCheck", "uid", 2001).count().next() == 1

    for index, name in enumerate(QUOTED):
        cypher(f"CREATE (:`{name}` {{labelCheck: true, i: {index}}})-[:`{name}`]->(:LabelCheck {{labelCheck: true, i: {index}}})")
    for index, name in enumerate(QUOTED):
        assert g.V().has_label(name).values("i").to_list() == [index], name
        assert g.V().has_label(name).out(name).values("i").to_list() == [index], name
        assert g.E().has_label(name).count().next() == 1, name
    for name in OTHER:
        assert g.V().has_label(name).count().next() == 0, name
        assert g.V().has("LabelCheck", "uid", 1).out("LC", name).count().next() == 2, name

    # The query that the module sent must be able to use the index.
    with valkey.monitor() as monitor:
        g.V().has("LabelCheck", "uid", 5).out("LC").values("uid").to_list()
        for command in monitor.listen():
            text = command["command"]
            if text.startswith("GRAPH.RO_QUERY"):
                break
    sent = text.split(" ", 2)[2].rsplit(" TIMEOUT ", 1)[0].removesuffix(" --compact")
    plan = valkey.execute_command("GRAPH.EXPLAIN", "social", sent)
    assert any("Node By Index Scan" in line for line in plan), (sent, plan)
finally:
    cypher("MATCH (n {labelCheck: true}) DETACH DELETE n")
    cypher("DROP INDEX ON :LabelCheck(uid)")
    connection.close()
assert int(cypher("MATCH (n) RETURN count(n)")[1][0][0]) == before
print("Native labels passed")
