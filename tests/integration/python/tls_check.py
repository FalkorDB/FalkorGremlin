"""Checks a listener that accepts remote connections over TLS. Usage: tls_check.py CA_FILE"""
import asyncio
import os
import socket
import ssl
import sys
import time
from concurrent.futures import ThreadPoolExecutor

from aiohttp import ClientSession, WSServerHandshakeError
from gremlin_python.driver.driver_remote_connection import DriverRemoteConnection
from gremlin_python.driver.protocol import GremlinServerError
from gremlin_python.process.anonymous_traversal import traversal

PORT = int(os.environ["FALKORGREMLIN_TEST_TLS_PORT"])


def query(url, password="secret", **options):
    remote = DriverRemoteConnection(
        url, "g", username="default", password=password, pool_size=1, **options
    )
    try:
        g = traversal().with_remote(remote)
        g.add_v("Remote").property("name", "x" * 100_000).iterate()
        return g.V().has_label("Remote").values("name").next()
    finally:
        remote.close()


def fails(expected, *args, **options):
    try:
        query(*args, **options)
    except expected as error:
        return error
    raise AssertionError(f"the connection must fail: {args}")


async def check_origins(trusted):
    url = f"https://localhost:{PORT}/gremlin"
    async with ClientSession() as session:
        # The Java driver sends its target as the origin.
        async with session.ws_connect(url, ssl=trusted, origin=f"https://localhost:{PORT}"):
            pass
        try:
            await session.ws_connect(url, ssl=trusted, origin="https://evil.example")
        except WSServerHandshakeError as error:
            assert error.status == 403, error
        else:
            raise AssertionError("another site's origin must be rejected")


def stall():
    """Connects without starting TLS and returns the seconds until the server disconnects."""
    start = time.monotonic()
    with socket.create_connection(("127.0.0.1", PORT), timeout=10) as client:
        assert client.recv(1) == b"", "a stalled handshake must be closed"
    return time.monotonic() - start


def main():
    # Clients that connect but never start TLS must not block others, and must be disconnected.
    start = time.monotonic()
    executor = ThreadPoolExecutor(5)
    stalled = [executor.submit(stall) for _ in range(5)]

    trusted = ssl.create_default_context(cafile=sys.argv[1])
    secure = f"wss://localhost:{PORT}/gremlin"
    assert query(secure, ssl_options=trusted) == "x" * 100_000
    assert time.monotonic() - start < 4, "stalled handshakes delayed another client"

    error = fails(GremlinServerError, secure, password="wrong", ssl_options=trusted)
    assert error.status_code == 401, error
    untrusted = fails(Exception, secure, ssl_options=ssl.create_default_context())
    assert "CERTIFICATE_VERIFY_FAILED" in str(untrusted), untrusted
    unencrypted = fails(Exception, f"ws://localhost:{PORT}/gremlin")
    assert not isinstance(unencrypted, GremlinServerError), unencrypted

    asyncio.run(check_origins(trusted))

    for client in stalled:
        assert 4 < client.result() < 7, "handshakes are limited to 5 seconds"
    print("Python TLS checks passed")


main()
