import os
import time
from contextlib import closing, contextmanager

from gremlin_python.driver.driver_remote_connection import DriverRemoteConnection
from gremlin_python.driver.protocol import GremlinServerError
from gremlin_python.process.anonymous_traversal import traversal
from gremlin_python.process.graph_traversal import __
from gremlin_python.process.traversal import Cardinality, Column, Direction, Merge, Order, P, Scope, T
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

        # Merges create once, then match, so a retry has no duplicate side effects.
        person = {T.label: "MergeTest", "name": 'M"1'}
        merged = [
            g.merge_v(person).option(Merge.on_create, {"hits": 1}).option(Merge.on_match, {"hits": 2}).next()
            for _ in range(2)
        ]
        assert merged[0].id == merged[1].id
        assert g.V(merged[0].id).values("hits").next() == 2
        other = g.merge_v({T.label: "MergeTest", "name": "M2"}).next()
        assert g.V().has_label("MergeTest").count().next() == 2
        assert len(g.merge_v({T.label: "MergeTest"}).option(Merge.on_match, {"all": True}).to_list()) == 2
        assert g.V().has("all", True).count().next() == 2
        link = {T.label: "MERGE_TEST", Direction.OUT: other.id, Direction.IN: merged[0].id, "w": 1}
        edges = [g.merge_e(link).option(Merge.on_create, {"c": 1}).next() for _ in range(2)]
        assert edges[0].id == edges[1].id and edges[0].outV.id == other.id and edges[0].inV.id == merged[0].id
        reverse = g.merge_e({**link, Direction.OUT: merged[0].id, Direction.IN: other.id}).next()
        assert reverse.id != edges[0].id
        assert g.merge_e({**link, Direction.IN: 987654321}).to_list() == []
        assert g.V().has_label("MergeTest").out_e("MERGE_TEST").count().next() == 2
        g.V(other.id).property(Cardinality.single, "name", "M3").iterate()
        assert g.V(other.id).values("name").next() == "M3"
        unlabeled = [g.merge_v({"unlabeled": 1}).next() for _ in range(2)]
        assert unlabeled[0].id == unlabeled[1].id and unlabeled[0].label == "vertex"
        g.V(unlabeled[0].id).drop().iterate()
        # FalkorDB adds integers as doubles, but sums must stay exact.
        high, low = 2**63 - 1, -(2**63)
        for values, total in [
            ([2**53 + 1, 0], 2**53 + 1), ([high - 1, 1], high), ([low + 1, -1], low), ([high, low], -1),
            ([high, high, low, low], -2), ([high, 1], None), ([low, -1], None),
        ]:
            redis.execute_command(
                "GRAPH.QUERY", "social",
                "UNWIND [" + ", ".join(f"[{value // 2}, {value - value // 2}]" for value in values)
                + "] AS half CREATE (:Sum {value: half[0] + half[1]})",
            )
            numbers = g.V().has_label("Sum").values("value")
            try:
                numbers.clone().sum_().iterate()
            except GremlinServerError as error:
                assert total is None and "too large" in str(error), error
            else:
                assert total is not None, "iterate() must report the error too"
            assert sorted(numbers.clone().to_list()) == sorted(values)
            assert numbers.clone().max_().next() == max(values) and numbers.clone().min_().next() == min(values)
            for step in ("sum_", "mean"):
                try:
                    result = getattr(numbers.clone(), step)().next()
                except GremlinServerError as error:
                    assert total is None and error.status_code == 500 and "too large" in str(error), error
                else:
                    assert total is not None and result == (total if step == "sum_" else total / len(values)), result
            g.V().has_label("Sum").drop().iterate()
        # Integers have an exact sum before a double is added.
        redis.execute_command("GRAPH.QUERY", "social", "UNWIND [9007199254740993, 1, 0.0] AS x CREATE (:Sum {value: x})")
        assert g.V().has_label("Sum").values("value").sum_().next() == 9007199254740994.0
        g.V().has_label("Sum").drop().iterate()
        # Doubles can add up to infinity.
        # The sums of groups are exact as well, and only a sum that does not fit is an error.
        high, low = 2**63 - 1, -(2**63)
        for values, total in [
            ([2**53 + 1, 0], 2**53 + 1), ([2**53 + 1, 1], 2**53 + 2), ([high - 1, 1], high), ([low + 1, -1], low),
            ([high, low], -1), ([high, high, low, low], -2), ([high, 1], None), ([low, -1], None),
            ([high, high], None), ([low, low], None), ([-(2**44), 1], 1 - 2**44), ([2**22, -1], 2**22 - 1),
        ]:
            redis.execute_command(
                "GRAPH.QUERY", "social",
                "UNWIND [" + ", ".join(f"[{value // 2}, {value - value // 2}]" for value in values)
                + "] AS half CREATE (:Sum {value: half[0] + half[1], team: 'a'})",
            )
            redis.execute_command("GRAPH.QUERY", "social", "CREATE (:Sum {value: 5, team: 'b'}), (:Sum {team: 'c'})")
            teams = g.V().has_label("Sum").group().by("team")
            for reducer, a, b in [("sum_", total, 5), ("mean", total and total / len(values), 5.0)]:
                groups = teams.clone().by(getattr(__.values("value"), reducer)())
                try:
                    result = groups.clone().next()
                except GremlinServerError as error:
                    assert total is None and error.status_code == 500 and "too large" in str(error), error
                else:
                    assert total is not None and result == {"a": a, "b": b}, (values, result)
                    assert all(type(value) is type(b) for value in result.values()), result
            for reducer, a in [("min_", min(values)), ("max_", max(values))]:
                assert teams.clone().by(getattr(__.values("value"), reducer)()).next() == {"a": a, "b": 5}
            g.V().has_label("Sum").drop().iterate()
        for reducer in ["sum_", "mean", "min_", "max_"]:
            assert g.V().has_label("Sum").group().by("team").by(getattr(__.values("value"), reducer)()).next() == {}
        redis.execute_command(
            "GRAPH.QUERY", "social",
            f"UNWIND range(1, 100000) AS i CREATE (:Sum {{team: i % 2, value: {high} - i}})",
        )
        try:
            g.V().has_label("Sum").group().by("team").by(__.values("value").sum_()).next()
        except GremlinServerError as error:
            assert "too large" in str(error), error
        else:
            raise AssertionError("the sum of each group must not wrap around")
        groups = g.V().has_label("Sum").group().by("team").by(__.values("value").sum_())
        for later in [
            groups.clone().select(Column.keys),
            groups.clone().select(Column.values),
            groups.clone().order(Scope.local).by(Column.values).limit(Scope.local, 1),
            groups.clone().unfold(),
        ]:
            try:
                later.to_list()
            except GremlinServerError as error:
                assert "too large" in str(error), error
            else:
                raise AssertionError("a later step must not hide the failure of a group")
        try:
            groups.clone().iterate()
        except GremlinServerError as error:
            assert "too large" in str(error), error
        else:
            raise AssertionError("iterate() must report the failure of a group")
        g.V().has_label("Sum").drop().iterate()
        for sign in (1, -1):
            redis.execute_command("GRAPH.QUERY", "social", f"UNWIND [{sign}e308, {sign}e308, 1] AS x CREATE (:Sum {{value: x}})")
            for step in ("sum_", "mean"):
                assert getattr(g.V().has_label("Sum").values("value"), step)().next() == sign * float("inf")
                groups = g.V().has_label("Sum").group().by(T.label).by(getattr(__.values("value"), step)())
                assert groups.clone().next() == {"Sum": sign * float("inf")}
                assert groups.clone().select(Column.values).next() == [sign * float("inf")]
            g.V().has_label("Sum").drop().iterate()
        # Partial sums of the digits must also stay exact for many large values.
        redis.execute_command(
            "GRAPH.QUERY", "social",
            f"UNWIND range(1, 100000) AS i CREATE (:Sum {{value: CASE i % 2 WHEN 0 THEN {high} ELSE {low + 1} - 1 END}})",
        )
        assert g.V().has_label("Sum").values("value").sum_().next() == -50000
        g.V().has_label("Sum").drop().iterate()
        # FalkorDB treats 1 and 1.0 as equal, but they are different keys in Gremlin. In Python they
        # are one key again, with the count of one of them: 2 or 1, but not 3.
        redis.execute_command(
            "GRAPH.QUERY", "social", "UNWIND [1, 1.0, 1, '1'] AS x CREATE (:Sum {value: x, name: toString(x)})"
        )
        for counts in (g.V().has_label("Sum").group_count().by("value"), g.V().has_label("Sum").values("value").group_count()):
            assert counts.clone().count(Scope.local).next() == 3
            counts = counts.next()
            assert counts["1"] == 1 and counts[1] in (1, 2), counts
        g.V().has_label("Sum").drop().iterate()
        # properties().drop() removes properties, but no elements.
        redis.execute_command(
            "GRAPH.QUERY", "social",
            "CREATE (a:Props {a: 1, b: 'x', c: true})-[:PROPS {a: 1, b: 2}]->(:Props {b: [1]})",
        )
        props = g.V().has_label("Props")
        edges = g.E().has_label("PROPS")
        assert sorted((p.key, p.value) for p in edges.clone().properties()) == [("a", 1), ("b", 2)]
        ids = [p.id for p in props.clone().properties()]
        assert len(set(ids)) == len(ids) == 4, ids
        props.clone().properties("a", "missing").drop().iterate()
        assert sorted(props.clone().properties().key().to_list()) == ["b", "b", "c"]
        props.clone().has("c").properties().drop().iterate()
        assert props.clone().properties().value().to_list() == [[1]]
        props.clone().out_e().properties("b").drop().iterate()
        assert edges.clone().properties().key().to_list() == ["a"]
        edges.clone().properties().drop().iterate()
        assert edges.clone().properties().count().next() == 0
        assert edges.clone().count().next() == 1 and props.clone().count().next() == 2
        props.clone().drop().iterate()
        # Only Cypher creates a vertex without labels. It has none that could match or exclude it.
        redis.execute_command("GRAPH.QUERY", "social", "CREATE ({bare: 1})")
        for predicate, expected in [
            (P.neq("A"), 1), (P.gt("B"), 0), (P.neq("A").and_(P.gt("B").or_(P.neq("C"))), 1),
            (P.neq("A").and_(P.gt("B")), 0), (P.gt("B").or_(P.neq("A")), 1),
        ]:
            assert g.V().has("bare", 1).has_label(predicate).count().next() == expected, predicate
        g.V().has("bare", 1).drop().iterate()
        try:
            g.merge_e({Direction.OUT: other.id, Direction.IN: other.id}).next()
        except GremlinServerError as error:
            assert error.status_code == 498 and "T.label" in str(error), error
        else:
            raise AssertionError("mergeE() without T.label must be rejected")
        g.V().has_label("MergeTest").drop().iterate()

        # Strings compare by code point. TinkerGraph's UTF-16 order would give the opposite result.
        g.add_v("TextTest").property("name", "\U00010000").iterate()
        assert g.V().has_label("TextTest").has("name", P.gt("\ue000")).count().next() == 1
        assert g.V().has_label("TextTest").has("name", P.lt("\ue000")).count().next() == 0
        g.V().has_label("TextTest").drop().iterate()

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
        # property() updates every selected element once, even when the update changes the filter.
        assert len(g.V().has_label("DropTest").has("i", 1).property("i", 7).property("u", "x").to_list()) == 1
        assert g.V().has_label("DropTest").order().by("i").values("i").to_list() == [2, 3, 7]
        assert len(g.V().has_label("DropTest").union(__.identity(), __.identity()).property("n", 1).to_list()) == 6
        assert g.V().has_label("DropTest").has("n", 1).count().next() == 3
        redis.execute_command("GRAPH.QUERY", "social", "MATCH (a:DropTest) CREATE (a)-[:DROP_TEST]->(a)")
        g.V().has_label("DropTest").out_e("DROP_TEST").property("w", 0.5).iterate()
        assert g.E().has("w", 0.5).count().next() == 3
        assert len(g.V().has_label("DropTest").out_e("DROP_TEST").property("w", 1.5).to_list()) == 3
        assert g.E().has("w", 1.5).count().next() == 3
        assert g.V().has_label("Missing").property("n", 1).to_list() == []
        g.V().has_label("DropTest").has("i", 7).property("i", 1).iterate()
        for drop_all in (g.V().drop(), g.E().drop(), g.V().order().drop(), g.V().skip(0).drop(), g.V().emit().repeat(__.out()).times(2).drop(), g.V().local(__.limit(1)).drop(), g.V().local(__.union(__.identity(), __.identity()).range_(1, 2)).drop(), g.V().local(__.optional(__.out("NONE"))).drop(), g.V().coalesce(__.out("NONE"), __.identity()).drop(), g.V().where(__.local(__.out("NONE").count())).drop(), g.V().local(__.range_(0, 1)).drop(), g.V().repeat(__.identity()).emit().times(1).drop(), g.V().emit(__.identity()).repeat(__.out()).times(1).drop()):
            try:
                drop_all.iterate()
            except GremlinServerError as error:
                assert error.status_code == 498 and "allow-drop-all" in str(error), error
            else:
                raise AssertionError("dropping every element must be opt-in")
        assert count("(v)") > 0 and count("()-[]->()") > 0
        target = g.V().has_label("DropTarget").next()
        for _ in range(2):
            g.V(target.id, target.id).drop().iterate()
            assert count("(:DropTarget)") == 2
        g.V().has_label("DropTest").drop().iterate()
        g.V().has_label("DropTarget").drop().iterate()
        assert count("(v)") == total - 10

        # FalkorDB 6 applies a pushed-down LIMIT to the first hop, which used to lose these rows.
        # An edge label filter hides the problem, so these steps have none.
        redis.execute_command(
            "GRAPH.QUERY", "social",
            "CREATE (a:Hop {n:'a'})-[:HOP]->(:Hop {n:'b'}), (a)-[:HOP]->(c:Hop {n:'c'})-[:HOP]->(:Hop {n:'d'})",
        )
        hops = g.V().has_label("Hop")
        names = lambda t: sorted(t.to_list())
        two = lambda: __.out().out()
        assert names(hops.clone().where(two()).values("n")) == ["a"]
        assert names(hops.clone().not_(two()).values("n")) == ["b", "c", "d"]
        assert names(hops.clone().choose(two(), __.values("n"), __.label())) == ["Hop", "Hop", "Hop", "a"]
        assert hops.clone().out().out().limit(1).values("n").to_list() == ["d"]
        assert hops.clone().out().out().values("n").limit(1).to_list() == ["d"]
        assert hops.clone().out().out().limit(1).count().next() == 1
        assert len(hops.clone().out().out().limit(1).property("hit", 1).to_list()) == 1
        hops.clone().has("n", "a").not_(two()).drop().iterate()
        assert hops.clone().count().next() == 4
        hops.clone().drop().iterate()

        # Java, and so Gremlin, treats Long 1 and Double 1.0 as different values.
        redis.execute_command(
            "GRAPH.QUERY", "social",
            "UNWIND [1, 1.0, 1, 1.0, 'a', 'a'] AS x CREATE (:Dedup {x:x})",
        )
        distinct = g.V().has_label("Dedup").values("x").dedup()
        assert sorted(map(repr, distinct.clone().to_list())) == ["'a'", "1", "1.0"]
        assert distinct.clone().count().next() == 3
        # The same inside of maps, paths, and lists.
        redis.execute_command("GRAPH.QUERY", "social", "MATCH (n:Dedup) SET n.l = [n.x]")
        mixed = g.V().has_label("Dedup")
        for nested in (
            mixed.clone().project("x").by("x"),
            mixed.clone().project("l").by("l"),
            mixed.clone().project("x").by(__.values("x").fold()),
            mixed.clone().project("l").by(__.values("l").fold()),
            mixed.clone().as_("a").as_("b").select("a", "b").by("x"),
            mixed.clone().value_map("x"),
            mixed.clone().value_map("l"),
            mixed.clone().path().by("x"),
            mixed.clone().values("l"),
        ):
            assert nested.dedup().count().next() == 3, nested
        # Python treats the keys [1] and [1.0] as one, so a count of 2 means that FalkorDB did not.
        for keys in (
            mixed.clone().group_count().by("l"),
            mixed.clone().group_count().by(__.values("x").fold()),
            mixed.clone().values("l").group_count(),
        ):
            assert sorted(keys.clone().next().values()) == [2, 2], keys
            assert keys.count(Scope.local).next() == 3, keys
        ordered = g.V().has_label("Dedup").has("x", P.within(1, 1.0)).values("x").order().dedup()
        assert ordered.count().next() == 2
        g.V().has_label("Dedup").drop().iterate()
        try:
            g.V().has("a`b", 1).to_list()
        except GremlinServerError as error:
            assert error.status_code == 498 and "backtick" in str(error), error
        else:
            raise AssertionError("a key that cannot be quoted must be rejected")
        assert g.V().properties("a`b").to_list() == []
        assert len(g.V().value_map("a`b").to_list()) == g.V().count().next()

        # A traversal with far too many walks ends at the timeout, and the server goes on.
        redis.execute_command(
            "GRAPH.QUERY", "social",
            "UNWIND range(1, 60) AS i CREATE (:Dense {i: i}) WITH count(i) AS n MATCH (a:Dense), (b:Dense) WHERE a.i <> b.i CREATE (a)-[:DENSE]->(b)",
        )
        dense = lambda: g.with_("evaluationTimeout", 1000).V().has_label("Dense")
        for runaway in (
            dense().repeat(__.out()).times(8).count(),
            dense().repeat(__.out()).emit().times(8).count(),
            dense().repeat(__.out()).until(__.or_(__.has("i", 0), __.loops().is_(8))).count(),
        ):
            start = time.monotonic()
            try:
                runaway.next()
            except GremlinServerError as error:
                assert error.status_code == 500 and "tim" in str(error).lower(), error
            else:
                raise AssertionError("a runaway traversal must be stopped")
            assert time.monotonic() - start < 4
        assert g.V().has_label("Dense").repeat(__.out()).times(2).count().next() == 60 * 59 * 59
        g.V().has_label("Dense").drop().iterate()
        # Deletes a tree, whose root is returned more than once by emit().
        root = g.add_v("Tree").next()
        leaf = g.add_v("Tree").next()
        for source, target in ((root, leaf), (root, leaf), (leaf, leaf), (leaf, root)):
            g.V(source.id).add_e("TREE").to(__.V(target.id)).iterate()
        g.V(root.id).emit().repeat(__.out("TREE")).times(3).drop().iterate()
        assert not g.V().has_label("Tree").has_next()
        # The implicit max-results cap must not lose rows either.
        redis.execute_command(
            "GRAPH.QUERY", "social",
            "UNWIND range(1, 12000) AS i CREATE (s:Cap)-[:CAP]->(m:Cap {i:i}) WITH m, i WHERE i > 11990 CREATE (m)-[:CAP]->(:Cap {end:i})",
        )
        far = g.V().has_label("Cap").out().out()
        assert far.clone().count().next() == 10
        assert len(far.clone().to_list()) == 10 and len(far.clone().path().to_list()) == 10
        try:
            g.V().has_label("Cap").to_list()
        except GremlinServerError as error:
            assert error.status_code == 500 and "result limit" in str(error), error
        else:
            raise AssertionError("more than max-results rows must be rejected")
        # FalkorDB truncates at RESULTSET_SIZE without an error.
        size = redis.execute_command("GRAPH.CONFIG", "GET", "RESULTSET_SIZE")[1]
        redis.execute_command("GRAPH.CONFIG", "SET", "RESULTSET_SIZE", 100)
        try:
            assert len(g.V().has_label("Cap").limit(99).to_list()) == 99
            for truncated in (g.V().has_label("Cap").limit(100), g.V().has_label("Cap").id_()):
                try:
                    truncated.to_list()
                except GremlinServerError as error:
                    assert error.status_code == 500 and "RESULTSET_SIZE" in str(error), error
                else:
                    raise AssertionError("a truncated result must be rejected")
        finally:
            redis.execute_command("GRAPH.CONFIG", "SET", "RESULTSET_SIZE", size)
        # Steps inside FalkorDB compare whole lists, even those that are too long to return.
        redis.execute_command(
            "GRAPH.QUERY", "social",
            "CREATE (t:Cap) WITH t UNWIND [10002, 10003] AS n CREATE (s:Many) WITH s, t, n UNWIND range(1, n) AS i CREATE (s)-[:CAP]->(t)",
        )
        # Maps count towards the limit like other elements.
        for maps in (__.out().value_map().fold(), __.out().element_map().fold()):
            maps = g.V().has_label("Many").project("all").by(maps)
            try:
                maps.to_list()
            except GremlinServerError as error:
                assert "result limit" in str(error), error
            else:
                raise AssertionError("the maps in a list must be limited")
        lists = g.V().has_label("Many").project("all").by(__.out().fold())
        assert lists.clone().dedup().count().next() == 2
        try:
            lists.clone().limit(1).to_list()
        except GremlinServerError as error:
            assert error.status_code == 500 and "result limit" in str(error), error
        else:
            raise AssertionError("a list with more than max-results elements must be rejected")
        g.V().has_label("Many").drop().iterate()
        g.V().has_label("Cap").drop().iterate()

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
                g.merge_v({T.label: "DeniedWrite"}).next()
            except GremlinServerError as error:
                assert error.status_code == 500 and "noperm" in str(error).lower(), error
            else:
                raise AssertionError(f"{user} unexpectedly merged a vertex")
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
