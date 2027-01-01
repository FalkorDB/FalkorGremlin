import os

from gremlin_python.driver.driver_remote_connection import DriverRemoteConnection
from gremlin_python.process.anonymous_traversal import traversal
from gremlin_python.process.graph_traversal import __
from gremlin_python.process.traversal import Direction, P, T, TextP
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
    alice_id = g.V().has("name", "Alice").id_().next()
    assert g.V().hasId(P.within([alice_id])).values("name").toList() == ["Alice"]
    assert sorted(g.V().has("name", P.without(["Alice"])).values("name").toList()) == ["Bob", "Carol"]
    assert g.V().has("name", TextP.startingWith("Ca")).values("name").toList() == ["Carol"]
    # Alice has two labels, which TinkerGraph cannot represent. Negations are exact opposites.
    for predicate, expected in [
        (P.eq("Employee"), ["Alice"]), (P.neq("Employee"), ["Bob", "Carol"]),
        (P.without(["Employee"]), ["Bob", "Carol"]), (P.neq("Person"), []),
        (P.not_(P.neq("Employee")), ["Alice"]), (TextP.not_starting_with("Emp"), ["Bob", "Carol"]),
        # One label must satisfy a whole range, and its negation is still the opposite.
        (P.gt("F").and_(P.lt("P")), []), (P.inside("F", "P"), []),
        (P.not_(P.gt("F").and_(P.lt("P"))), ["Alice", "Bob", "Carol"]),
        (P.not_(P.gt("F")).or_(P.not_(P.lt("P"))), ["Alice", "Bob", "Carol"]),
        (P.gt("F").and_(P.neq("Employee")), ["Bob", "Carol"]),
        (P.not_(P.gt("F").and_(P.neq("Employee"))), ["Alice"]),
        (P.eq("Employee").or_(P.neq("Person")), ["Alice"]),
        # The same, however the parts of and() are nested.
        (P.gt("F").and_(P.neq("Tag")).and_(P.lt("P")), []), (P.gt("F").and_(P.neq("Tag").and_(P.lt("P"))), []),
        # A part that mixes both kinds is tested by itself, so another label may satisfy it.
        (P.gt("F").and_(P.lt("P").or_(P.neq("Person"))), ["Alice"]),
        (P.gt("F").and_(P.lt("P").or_(P.neq("Tag"))), ["Alice", "Bob", "Carol"]),
        (P.not_(P.lt("F").and_(P.neq("Tag"))), ["Bob", "Carol"]),
        # Both branches contradict themselves, although Alice has both labels.
        (P.eq("Person").and_(P.neq("Person")).or_(P.eq("Employee").and_(P.neq("Employee"))), []),
        (P.not_(P.not_(P.lt("F").and_(P.neq("Tag")))), ["Alice"]),
    ]:
        assert sorted(g.V().has_label(predicate).values("name").to_list()) == expected, predicate
        assert sorted(g.V().has(T.label, predicate).values("name").to_list()) == expected, predicate
    # However a predicate is built, it and its negation split the vertices, also when the negation
    # has been moved to its parts, as the Java driver does.
    parts = [P.gt("F"), P.lt("P"), P.neq("Tag"), P.neq("Person"), P.eq("Employee"), TextP.not_containing("oy")]
    # lte() is not the opposite of gt() here, because each can match a different label.
    opposites = [
        P.not_(P.gt("F")), P.not_(P.lt("P")), P.eq("Tag"), P.eq("Person"), P.neq("Employee"), TextP.containing("oy"),
    ]
    everyone = ["Alice", "Bob", "Carol"]
    people = lambda key, p: (g.V().has_label(p) if key is None else g.V().has(key, p)).values("name").to_list()
    for a, not_a in zip(parts, opposites):
        for b, not_b in zip(parts, opposites):
            c, not_c = parts[1], opposites[1]
            for whole, moved in [
                (a.and_(b).and_(c), not_a.or_(not_b).or_(not_c)),
                (a.and_(b.or_(c)), not_a.or_(not_b.and_(not_c))),
                (a.or_(b.and_(c)), not_a.and_(not_b.or_(not_c))),
            ]:
                for key in (None, T.label):
                    matched = people(key, whole)
                    assert sorted(matched + people(key, moved)) == everyone, (whole, moved)
                    assert sorted(matched + people(key, P.not_(whole))) == everyone, whole
    # Python sends these by name, while Java sends and() and or().
    for predicate, expected in [
        (P.gt(36), 1), (P.gte(37), 1), (P.lt(37), 0), (P.lte(37.0), 1),
        (P.between(37, 38), 1), (P.between(30, 37), 0),
        (P.inside(36, 38), 1), (P.inside(37, 38), 0),
        (P.outside(38, 40), 1), (P.outside(37, 40), 0),
        (P.not_(P.between(38, 40)), 1), (P.gt(1).and_(P.lt(38)), 1), (P.gt(40).or_(P.lt(38)), 1),
        (P.not_(P.gt("a")), 1), (P.not_(P.within([])), 1), (TextP.not_containing("9"), 0),
    ]:
        assert g.V().has("age", predicate).count().next() == expected, predicate
    try:
        g.V().has("age", P.gt(float("-inf"))).to_list()
    except GremlinServerError as error:
        assert error.status_code == 498 and "non-null" in str(error), error
    else:
        raise AssertionError("a comparison with infinity must be rejected")
    assert sorted(g.V().has("name", "Carol").both("LIKES").values("name").toList()) == ["Alice", "Carol", "Carol"]
    assert sorted(g.V().values("name", "age").toList(), key=str) == [37, "Alice", "Bob", "Carol"]
    value_map = g.V().has("name", "Alice").valueMap("score", "samples", "missing").next()
    assert value_map == {"score": [score], "samples": [[1, score]]}, value_map
    assert type(value_map["samples"][0][0]) is int and type(value_map["score"][0]) is float
    element = g.V().has("name", "Bob").elementMap().next()
    assert element == {T.id: element[T.id], T.label: "Person", "name": "Bob", "age": 37}, element
    assert type(element[T.id]) is int
    edge_map = g.V().has("name", "Alice").outE("LIKES").elementMap().next()
    assert edge_map[T.label] == "LIKES" and edge_map["weight"] == 0.5 and edge_map["since"] == 2020
    assert edge_map[Direction.OUT] == {T.id: alice_id, T.label: "Person"}, edge_map
    assert edge_map[Direction.IN][T.label] == "Person", edge_map
    assert g.E().has("weight", 0.5).valueMap().next() == {"weight": 0.5, "since": 2020}
    try:
        g.add_v("DisabledWrite").next()
    except GremlinServerError as error:
        assert error.status_code == 498 and "writes are disabled" in str(error), error
    else:
        raise AssertionError("Gremlin writes must be opt-in")
    try:
        g.merge_v({T.label: "DisabledWrite"}).next()
    except GremlinServerError as error:
        assert error.status_code == 498 and "writes are disabled" in str(error), error
    else:
        raise AssertionError("mergeV() must be opt-in")
    try:
        g.V().drop().iterate()
    except GremlinServerError as error:
        assert error.status_code == 498 and "writes are disabled" in str(error), error
    else:
        raise AssertionError("drop() must be opt-in")
    g.V().iterate()
    path = g.V().has("name", "Bob").as_("start").out("KNOWS").has("name", "Carol").path().next()
    assert [vertex.id for vertex in path.objects] == [
        g.V().has("name", name).id_().next() for name in ("Bob", "Carol")
    ], path
    assert [set(labels) for labels in path.labels] == [{"start"}, set()], path
    pair = g.V().has("name", "Bob").as_("a").out("LIKES", "KNOWS").has("name", "Carol").as_("b").select("a", "b").by("name").next()
    assert pair == {"a": "Bob", "b": "Carol"}, pair
    try:
        g.V().range_(2, 1).to_list()
    except GremlinServerError as error:
        assert error.status_code == 498 and "range() requires" in str(error), error
    else:
        raise AssertionError("range() with low above high must be rejected")
    friends = g.V().project("name", "friends").by("name").by(__.out("KNOWS").values("name").fold()).to_list()
    maps = g.V().has("name", "Bob").project("properties", "element", "missing", "likes", "knows")
    [maps] = (
        maps.by(__.value_map()).by(__.element_map("age")).by(__.value_map("none")).by(__.out("LIKES").value_map())
        .by(__.out_e("KNOWS").value_map().fold()).to_list()
    )
    bob = g.V().has("name", "Bob").id_().next()
    knows = maps.pop("knows")
    assert maps == {
        "properties": {"name": ["Bob"], "age": [37]}, "element": {T.id: bob, T.label: "Person", "age": 37}, "missing": {},
    }, maps
    assert sorted(knows, key=len) == [{}, {"channel": "home"}], knows
    assert len(friends) == 3, friends
    assert {row["name"]: sorted(row["friends"]) for row in friends} == {
        "Alice": ["Bob", "Bob"], "Bob": ["Alice", "Carol"], "Carol": [],
    }, friends
    assert g.V().count().next() == 3
    print("Python Gremlin 3.8.3 checks passed")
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
