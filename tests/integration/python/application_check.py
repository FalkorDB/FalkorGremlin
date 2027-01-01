import os
from contextlib import closing

from gremlin_python.driver.driver_remote_connection import DriverRemoteConnection
from gremlin_python.process.anonymous_traversal import traversal
from gremlin_python.process.graph_traversal import __
from gremlin_python.process.traversal import Order, P


port = os.environ["FALKORGREMLIN_TEST_GREMLIN_PORT"]
with closing(DriverRemoteConnection(
    f"ws://127.0.0.1:{port}/gremlin", "g", username="default", password="secret"
)) as remote:
    g = traversal().with_remote(remote)
    adults = (
        g.V().has("Person", "name", "Alice")
        .out("KNOWS").has("age", P.gte(18)).values("name").dedup().to_list()
    )
    assert adults == ["Bob"], adults

    connections = (
        g.V().has("Person", "name", "Alice")
        .out_e().group().by(__.label()).by(__.count()).next()
    )
    assert connections == {"KNOWS": 2, "LIKES": 1}, connections

    neighbors = (
        g.V().has("Person", "name", "Alice")
        .repeat(__.out("KNOWS")).times(2).values("name").dedup().order().to_list()
    )
    assert neighbors == ["Alice", "Carol"], neighbors

    people = g.V().has_label("Person").order().by("name")
    pages = [people.clone().range_(start, start + 2).values("name").to_list() for start in (0, 2, 4)]
    assert pages == [["Alice", "Bob"], ["Carol"], []], pages
    last = g.V().has_label("Person").order().by("name", Order.desc).limit(1).values("name").to_list()
    assert last == ["Carol"], last
    batched = g.with_("batchSize", 1).V().has_label("Person").values("name").order().to_list()
    assert batched == ["Alice", "Bob", "Carol"], batched

    assert g.V().has_label("Invitation").to_list() == []
    invitation = g.add_v("Invitation").property("recipient", "Carol").next()
    try:
        assert invitation.label == "Invitation", invitation
        recipients = g.V(invitation.id).has_label("Invitation").values("recipient").to_list()
        assert recipients == ["Carol"], recipients
    finally:
        g.V(invitation.id).drop().iterate()
    assert g.V().has_label("Invitation").to_list() == []

print("Python application traversal smoke checks passed")
