import os
from contextlib import closing

from gremlin_python.driver.driver_remote_connection import DriverRemoteConnection
from gremlin_python.process.anonymous_traversal import traversal
from gremlin_python.process.graph_traversal import __
from gremlin_python.process.traversal import P


port = os.environ["FALKORGREMLIN_TEST_GREMLIN_PORT"]
with closing(DriverRemoteConnection(
    f"ws://127.0.0.1:{port}/gremlin", "g", username="default", password="secret"
)) as remote:
    g = traversal().with_remote(remote)
    adults = (
        g.V().has("Person", "name", "Alice")
        .out("KNOWS").has("age", P.gte(18)).dedup().values("name").to_list()
    )
    assert adults == ["Bob"], adults

    connections = (
        g.V().has("Person", "name", "Alice")
        .out_e().group().by(__.label()).by(__.count()).next()
    )
    assert connections == {"KNOWS": 2, "LIKES": 1}, connections

    neighbors = (
        g.V().has("Person", "name", "Alice")
        .repeat(__.out("KNOWS")).times(2).dedup().values("name").order().to_list()
    )
    assert neighbors == ["Alice", "Carol"], neighbors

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
