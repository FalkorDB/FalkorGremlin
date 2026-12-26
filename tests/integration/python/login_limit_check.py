"""Checks that clients that have not logged in cannot block others.

Expects a server with max-connections 64 and no other clients.
"""
import asyncio
import base64
import os
import time
from uuid import uuid4

from aiohttp import ClientSession, TCPConnector, WSMsgType
from gremlin_python.driver.request import RequestMessage
from gremlin_python.driver.serializer import GraphBinarySerializersV1
from gremlin_python.process.anonymous_traversal import traversal

PORT = int(os.environ["FALKORGREMLIN_TEST_GREMLIN_PORT"])
MAX_CONNECTIONS = 64


async def login(session, password, query=None, **options):
    """Opens a connection, sends one query, and logs in. Returns the socket and the status."""
    serializer = GraphBinarySerializersV1()
    socket = await session.ws_connect(f"ws://127.0.0.1:{PORT}/gremlin")
    query = query or traversal().with_remote(None).V().count()
    arguments = {"gremlin": query.bytecode, "aliases": {"g": "g"}, **options}
    query = RequestMessage("traversal", "bytecode", arguments)
    sasl = base64.b64encode(f"\0default\0{password}".encode()).decode()
    credentials = RequestMessage("traversal", "authentication", {"sasl": sasl})
    for request, expected in ((query, 407), (credentials, None)):
        await socket.send_bytes(serializer.serialize_message(uuid4(), request))
        reply = serializer.deserialize_message(await asyncio.wait_for(socket.receive_bytes(), 10))
        status = reply["status"]
        assert expected in (None, status["code"]), status
    return socket, status


async def idle_connections_do_not_block_logins(session):
    idle = [await asyncio.open_connection("127.0.0.1", PORT) for _ in range(MAX_CONNECTIONS + 10)]
    try:
        socket, status = await login(session, "secret")
        assert status["code"] == 200, status
        await socket.close()
        # Only the oldest connections made room.
        assert await asyncio.wait_for(idle[0][0].read(), 5) == b""
        try:
            await asyncio.wait_for(idle[-1][0].read(), 0.2)
        except asyncio.TimeoutError:
            pass
        else:
            raise AssertionError("the newest idle connection must stay open")
    finally:
        for _, writer in idle:
            writer.close()


async def failed_logins_are_slow(session):
    start = time.monotonic()
    guesses = [asyncio.create_task(login(session, f"guess{index}")) for index in range(12)]
    await asyncio.sleep(0.5)
    # The correct password works from the same address during the guesses.
    socket, status = await login(session, "secret")
    assert status["code"] == 200, status
    await socket.close()
    for socket, status in await asyncio.gather(*guesses):
        assert status["code"] == 401, status
        await socket.close()
    elapsed = time.monotonic() - start
    # Four logins at a time, and one second for each failure.
    assert 2.9 < elapsed < 8, elapsed


async def evicted_guesses_still_count(session):
    start = time.monotonic()
    guesses = [asyncio.create_task(login(session, f"evicted{index}")) for index in range(4)]
    await asyncio.sleep(0.3)
    # These take the places of the guesses, which are the oldest connections.
    idle = [await asyncio.open_connection("127.0.0.1", PORT) for _ in range(MAX_CONNECTIONS)]
    socket, status = await login(session, "secret")
    assert status["code"] == 200, status
    assert time.monotonic() - start > 0.9, "evicting a failed login must not end its delay"
    await socket.close()
    for guess in await asyncio.gather(*guesses, return_exceptions=True):
        assert isinstance(guess, Exception), guess
    for _, writer in idle:
        writer.close()


async def logged_in_connections_are_limited(session):
    sockets = []
    try:
        for _ in range(MAX_CONNECTIONS):
            socket, status = await login(session, "secret")
            sockets.append(socket)
            assert status["code"] == 200, (len(sockets), status)
        extra, status = await login(session, "secret")
        sockets.append(extra)
        assert status["code"] == 500 and "max-connections" in status["message"], status
        closed = await asyncio.wait_for(extra.receive(), 5)
        assert closed.type in (WSMsgType.CLOSE, WSMsgType.CLOSED), closed
    finally:
        for socket in sockets:
            await socket.close()


async def disconnecting_between_batches_frees_the_place(session):
    query = traversal().with_remote(None).V().both().both().both().both().both()
    for _ in range(MAX_CONNECTIONS + 5):
        socket, status = await login(session, "secret", query, batchSize=1)
        assert status["code"] == 206, status
        socket._response.connection.transport.abort()
    socket, status = await login(session, "secret")
    assert status["code"] == 200, status
    await socket.close()


async def main():
    async with ClientSession(connector=TCPConnector(limit=0)) as session:
        await idle_connections_do_not_block_logins(session)
        await failed_logins_are_slow(session)
        await evicted_guesses_still_count(session)
        await logged_in_connections_are_limited(session)
        await disconnecting_between_batches_frees_the_place(session)
    print("Clients that have not logged in do not block others")


asyncio.run(main())
