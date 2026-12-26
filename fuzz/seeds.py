"""Writes the inputs that fuzzing starts from: requests as the Python driver sends them, and a
dictionary of names. Usage: seeds.py DIRECTORY DICTIONARY"""
import pathlib
import sys
from uuid import UUID

from gremlin_python.driver.request import RequestMessage
from gremlin_python.driver.serializer import GraphBinarySerializersV1
from gremlin_python.process.anonymous_traversal import traversal
from gremlin_python.process.graph_traversal import __
from gremlin_python.statics import bigint
from gremlin_python.process.traversal import Cardinality, Column, Direction, Merge, Order, P, Pop, Scope, T, TextP

g = traversal().with_remote(None)
TRAVERSALS = [
    g.V(),
    g.V(1, 2).out("KNOWS").in_().both("A", "B"),
    g.E(3).out_v(),
    g.V().out_e().in_v().in_e("KNOWS").other_v().both_e().other_v(),
    g.V().has_label("Person", "City").has("name", "Ada \"'`\\\n").count(),
    # Must not become conditions of their own. The parts of the second are allowed names.
    g.V().has("a` = 1 OR v0.`b", 1),
    g.V().has("vertex` = 1 OR v0.`g", 1),
    g.V().has("a`\"b\"`c", 1),
    # Harmless as values, even where they look like the generated query.
    g.V().has("a", "`").has("a", "`a`").has("a", "``").has("a", "\" p1=\""),
    g.V().has("a", "a` = $p0 AND v0.`b").has("b", 1).count(),
    # Must stay different when the fuzz target replaces quotes.
    g.V().as_("'", "\ue000", "\ue0004").select("'", "\ue000", "\ue0004"),
    g.V().values('"', "\ue000", "\ue0002"),
    g.V().has("age", 1).has("weight", 2.5).has("ok", True),
    g.V().has("age", P.within(1, 2, 3)).has("age", P.without([4, 5])).has("age", P.neq(6)),
    g.V().has("name", TextP.starting_with("A")).has("name", TextP.ending_with("b")),
    g.V().has_id(1, 2).id_().limit(3),
    g.V().values("name", "age").dedup().order().by(Order.desc).range_(1, 5),
    g.V().order().by("age", Order.desc).by("name").skip(1).limit(2).value_map("name", "age"),
    g.V().value_map(),
    g.V().element_map("name"),
    g.V().label().dedup().count(),
    g.V().as_("a").out().as_("b").select("a", "b").by("name").by(T.id),
    g.V().as_("a").out().where(P.eq("a")).select(Pop.last, "a"),
    g.V().out().out().path().by("name"),
    g.V().as_("a").both().where(P.neq("a")).path(),
    g.V().has_label(P.not_(P.gt("F").and_(P.neq("Tag"))).or_(P.within("a", "b"))).values(),
    g.V().where(__.out("KNOWS").or_(__.has_not("x"), __.values("y").is_(P.lt(3))).has("age", P.not_(P.gt(9).or_(P.between(1, 2))))).not_(__.in_()),
    g.V().union(__.out(), __.in_("A"), __.identity()).values("name"),
    g.V().choose(__.has_label("A"), __.out(), __.in_()).id_(),
    g.V().coalesce(__.values("a"), __.constant("b")),
    g.V().values("age").sum_(),
    g.V().values("age").mean(),
    g.V().id_().max_(),
    g.V().project("a", "b\"`").by("name").by(__.out().values("x`").fold()).dedup().fold(),
    g.V().group().by("name").by(__.out("A").count()).unfold().select(Column.values).unfold().sum_(),
    g.V().group_count().by(T.label).order(Scope.local).by(Column.values, Order.desc).by(Column.keys).limit(Scope.local, 3),
    g.V().fold().count(Scope.local),
    g.V().project("a").by(__.values("b").fold()).select(Column.values).unfold().range_(Scope.local, 1, 2),
    g.V().order().by("name").tail(2).values("name").fold().tail(Scope.local, 1),
    g.V().properties("a", "b\"").key().dedup(),
    g.V().has("a").properties("a", "x y").drop(),
    g.V().optional(__.out().optional(__.in_())).out_e().properties().value(),
    g.V().repeat(__.out()).times(2),
    g.V().local(__.both_e().order().by("a`").limit(2).as_("b")).other_v().path(),
    g.V().local(__.out().dedup().values("x\"").order().tail(2).count()).is_(P.gt(1)),
    g.V().repeat(__.local(__.out().order().by("n").range_(1, 3))).times(2),
    g.V().match(__.as_("b").out("x").as_("c`"), __.as_("a").in_().as_("b"), __.where("a", P.neq("c`"))).where("a", P.eq("b")).select("a", "c`"),
    g.V().match(__.as_("a").both_e().as_("b"), __.and_(__.as_("b").in_v().as_("a"), __.not_(__.as_("a").out().as_("a")))),
    g.V().emit().repeat(__.out().simple_path()).times(3).path().by("a"),
    g.V().repeat(__.repeat(__.out_e().in_v()).emit(__.has("b\"", 1)).times(2)).until(__.or_(__.has("a`", 1), __.loops().is_(3))).cyclic_path().path(),
    g.V().until(__.has("a", 1).or_().loops().is_(2)).repeat(__.out()).emit().drop(),
    g.V().as_("a").repeat(__.both_e().other_v().simple_path().as_("b")).times(3).path(),
    g.V().out().cyclic_path().where(__.repeat(__.repeat(__.in_()).times(2)).times(2)),
    g.add_v("Person").property("name", "Ada").property(Cardinality.single, "age", 1),
    g.V(1).add_e("KNOWS").to(__.V(2)).property("since", 2.5),
    g.E(1).property("since", 1),
    g.V(1).property("a", 1).property("b", "c"),
    g.V().has("name", None),
    g.V().has_label("Person").drop(),
    g.merge_v({T.label: "Person", "name": "Ada"}).option(Merge.on_create, {"a": 1}).option(Merge.on_match, {"b": 2}),
    g.merge_e({T.label: "KNOWS", Direction.OUT: 1, Direction.IN: 2, "w": 1}).option(Merge.on_match, {"w": 2}),
    g.inject(1, 2.5, "x", [1, {"a": None}], {1, 2}, 2**40, bigint(2**70)),
]


def main(directory, dictionary):
    directory = pathlib.Path(directory)
    directory.mkdir(parents=True, exist_ok=True)
    serializer = GraphBinarySerializersV1()
    names = set()

    def write(name, message):
        data = serializer.serialize_message(UUID(int=7), message)
        (directory / name).write_bytes(bytes(data))

    def collect(value):
        if isinstance(value, str):
            names.add(value)
        elif hasattr(value, "bytecode") or hasattr(value, "step_instructions"):
            for step in getattr(value, "bytecode", value).step_instructions:
                for part in step:
                    collect(part)

    for index, item in enumerate(TRAVERSALS):
        collect(item)
        arguments = {"gremlin": item.bytecode, "aliases": {"g": "g"}}
        write(f"traversal-{index}", RequestMessage("traversal", "bytecode", arguments))
    write("login", RequestMessage("traversal", "authentication", {"sasl": "AGRlZmF1bHQAc2VjcmV0"}))
    options = traversal().with_remote(None).with_("evaluationTimeout", 5).with_("userAgent", "x").V()
    arguments = {"gremlin": options.bytecode, "aliases": {"g": "social"}, "batchSize": 8}
    write("options", RequestMessage("traversal", "bytecode", arguments))
    write("eval", RequestMessage("", "eval", {"gremlin": "g.V()", "batchSize": 8}))

    # libFuzzer's own mutations rarely produce whole step names.
    lines = []
    for name in sorted(name for name in names if name.isalpha()):
        encoded = len(name).to_bytes(4, "big") + name.encode()
        lines.append('"' + "".join(f"\\x{byte:02x}" for byte in encoded) + '"\n')
    pathlib.Path(dictionary).write_text("".join(lines))
    print(f"Wrote {len(TRAVERSALS) + 3} requests and {len(lines)} dictionary entries")


if __name__ == "__main__":
    main(*sys.argv[1:])
