"""Checks graphs on other nodes of a cluster. Usage: cluster_check.py CA_FILE FIRST_PORT CONTAINER_NAME"""
import ssl
import subprocess
import sys
from contextlib import closing

from gremlin_python.driver.driver_remote_connection import DriverRemoteConnection
from gremlin_python.driver.protocol import GremlinServerError
from gremlin_python.process.anonymous_traversal import traversal

CA_FILE, FIRST_PORT, NAME = sys.argv[1], int(sys.argv[2]), sys.argv[3]
TRUSTED = ssl.create_default_context(cafile=CA_FILE)
# The slot of each graph, and the node that has it.
GRAPHS = {"fraud": (3217, 1), "social": (9628, 2), "123456789": (12739, 3)}
# Node 1 uses TLS with a client certificate, node 2 allows plaintext, and node 3 has the defaults.
ROUTING_NODES = (1, 2)


def cli(node, *arguments):
    command = ["docker", "exec", f"{NAME}-{node}", "redis-cli", "-e", "-a", "secret", "--no-auth-warning"]
    return subprocess.run([*command, *arguments], check=True, capture_output=True, text=True).stdout.strip()


def connect(node, graph, username="default", password="secret"):
    return closing(DriverRemoteConnection(
        f"wss://localhost:{FIRST_PORT + node}/gremlin", graph, username=username, password=password,
        pool_size=1, ssl_options=TRUSTED,
    ))


def on(node, graph, run, **login):
    with connect(node, graph, **login) as remote:
        return run(traversal().with_remote(remote))


def fails(node, graph, run, text, **login):
    try:
        on(node, graph, run, **login)
    except GremlinServerError as error:
        assert error.status_code == 500 and text in str(error), error
    else:
        raise AssertionError(f"expected {text!r} from node {node} for the graph {graph!r}")


def add(name):
    return lambda g: g.add_v("Tmp").property("name", name).iterate()


def names(g):
    return sorted(g.V().values("name").to_list())


for graph, (slot, owner) in GRAPHS.items():
    assert int(cli(1, "CLUSTER", "KEYSLOT", graph)) == slot
    for node in ROUTING_NODES:
        if node == ROUTING_NODES[0]:
            fails(node, graph, names, f"Graph '{graph}' does not exist")
        on(node, graph, add(f"from {node}"))
    for node in ROUTING_NODES:
        assert on(node, graph, names) == ["from 1", "from 2"]
    assert cli(owner, "EXISTS", graph) == "1"

# Passwords do not leave the host in plaintext unless that is allowed.
assert on(3, "123456789", names) == ["from 1", "from 2"]
fails(3, "social", names, "requires valkey-tls-ca-file")
fails(3, "social", add("refused"), "requires valkey-tls-ca-file")

# The node that has the graph checks the user's password and permissions.
reader = {"username": "reader", "password": "readerpass"}
for node in ROUTING_NODES:
    for graph in ("social", "fraud"):
        assert on(node, graph, names, **reader) == ["from 1", "from 2"]
        fails(node, graph, add("denied"), "NOPERM", **reader)
    fails(node, "123456789", names, "NOPERM", **reader)
# Node 1 permits everything here, so only node 2 can be the one that refuses.
guest = {"username": "guest", "password": "guestpass"}
cli(1, "ACL", "SETUSER", "guest", "on", ">guestpass", "~*", "+@all")
cli(2, "ACL", "SETUSER", "guest", "on", ">guestpass", "~other", "+@all")
assert on(1, "fraud", names, **guest) == ["from 1", "from 2"]
fails(1, "social", names, "NOPERM", **guest)
fails(1, "social", add("denied"), "NOPERM", **guest)
assert on(1, "social", names) == ["from 1", "from 2"]
cli(2, "ACL", "SETUSER", "reader", "resetpass", ">changed")
fails(1, "social", names, "Could not authenticate", **reader)

# While a slot moves, its old node answers ASK for graphs that it does not have. "moving{fraud}" has
# the slot of "fraud", but only "fraud" is on node 1.
ids = {node: cli(node, "CLUSTER", "MYID") for node in (1, 2, 3)}
with connect(1, "moving{fraud}") as moving, connect(2, "fraud") as remembering:
    remembered = traversal().with_remote(remembering)
    assert names(remembered) == ["from 1", "from 2"]
    cli(3, "CLUSTER", "SETSLOT", "3217", "IMPORTING", ids[1])
    cli(1, "CLUSTER", "SETSLOT", "3217", "MIGRATING", ids[3])
    g = traversal().with_remote(moving)
    for name in ("asked", "asked again"):
        add(name)(g)
    assert names(g) == ["asked", "asked again"]
    assert names(remembered) == ["from 1", "from 2"]
    assert cli(3, "CLUSTER", "COUNTKEYSINSLOT", "3217") != "0"

    # Finish the migration. Connections that remember the old node must find the new one.
    cli(1, "GRAPH.DELETE", "fraud")
    for node in (3, 1, 2):
        cli(node, "CLUSTER", "SETSLOT", "3217", "NODE", ids[3])
    assert names(g) == ["asked", "asked again"]
    add("moved")(remembered)
    assert names(remembered) == ["moved"]
    assert on(3, "fraud", names) == ["moved"]
print("Python cluster checks passed")
