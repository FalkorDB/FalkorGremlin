import os

from gremlin_python.driver.driver_remote_connection import DriverRemoteConnection
from gremlin_python.driver.protocol import GremlinServerError
from gremlin_python.process.anonymous_traversal import traversal
from redis import Redis


def connect():
    return DriverRemoteConnection(
        f"ws://127.0.0.1:{os.environ['FALKORGREMLIN_TEST_GREMLIN_PORT']}/gremlin",
        "g",
        username="default",
        password="secret",
        # Later queries must use the connection of the failed one.
        pool_size=1,
    )


def too_long_in_a_batch():
    remote = connect()
    try:
        g = traversal().with_remote(remote).with_("batchSize", 1)
        for keys in (["b"], ["a", "b"]):
            try:
                g.V().has_label("Wide").values(*keys).to_list()
            except GremlinServerError as error:
                assert error.status_code == 500 and "limit" in str(error), error
            else:
                raise AssertionError("A value larger than the limit was returned")
            assert g.V().has_label("Wide").values("a").to_list() == [1], "the connection must stay open"
    finally:
        remote.close()


def main():
    port = int(os.environ["FALKORGREMLIN_TEST_VALKEY_PORT"])
    with Redis(host="127.0.0.1", port=port, password="secret", socket_timeout=30) as client:
        # Values are limited to 1 MiB. The error must also end a reply that has started.
        payload = "x" * (2 * 1024 * 1024)
        client.execute_command("GRAPH.QUERY", "social", f"CREATE (:Wide {{a: 1, b: '{payload}'}})")
        too_long_in_a_batch()
        client.execute_command("GRAPH.QUERY", "social", "MATCH (n:Wide) DELETE n")
        payload = "x" * (16 * 1024 * 1024)
        client.execute_command(
            "GRAPH.QUERY",
            "social",
            f"CREATE (:Large {{payload:'{payload}'}})",
        )

    remote = connect()
    try:
        g = traversal().withRemote(remote)
        try:
            g.V().hasLabel("Large").values("payload").next()
        except GremlinServerError as error:
            assert "16 MiB wire limit" in str(error), error
        else:
            raise AssertionError("A result larger than the response limit was returned")
        g.V().hasLabel("Large").values("payload").iterate()
        assert g.V().count().next() == 4, "Backend connection did not recover after an oversized reply"
    finally:
        remote.close()
    print("Oversized backend response was rejected before decoding and the connection recovered")


if __name__ == "__main__":
    main()
