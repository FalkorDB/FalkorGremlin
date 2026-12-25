"""Checks how long an authenticated connection may stay idle.

idle_check.py keeps SECONDS    a request succeeds after SECONDS without messages
idle_check.py closes SECONDS   the server closes the connection after about SECONDS
"""
import asyncio
import os
import sys
import time

from aiohttp import ClientSession, WSMsgType
from gremlin_python.driver.driver_remote_connection import DriverRemoteConnection
from gremlin_python.driver.request import RequestMessage
from gremlin_python.driver.serializer import GraphBinarySerializersV1
from gremlin_python.process.anonymous_traversal import traversal
from uuid import uuid4

URL = f"ws://127.0.0.1:{os.environ['FALKORGREMLIN_TEST_GREMLIN_PORT']}/gremlin"


def keeps(seconds):
    remote = DriverRemoteConnection(URL, "g", username="default", password="secret", pool_size=1)
    try:
        g = traversal().with_remote(remote)
        g.V().count().next()
        time.sleep(seconds)
        g.V().count().next()
    finally:
        remote.close()


async def closes(seconds):
    serializer = GraphBinarySerializersV1()

    async def status(socket):
        return serializer.deserialize_message(
            await asyncio.wait_for(socket.receive_bytes(), 5)
        )["status"]["code"]

    async with ClientSession() as session, session.ws_connect(URL) as socket:
        bytecode = traversal().with_remote(None).V().count().bytecode
        query = RequestMessage("traversal", "bytecode", {"gremlin": bytecode, "aliases": {"g": "g"}})
        await socket.send_bytes(serializer.serialize_message(uuid4(), query))
        assert await status(socket) == 407
        login = RequestMessage("traversal", "authentication", {"sasl": "AGRlZmF1bHQAc2VjcmV0"})
        await socket.send_bytes(serializer.serialize_message(uuid4(), login))
        assert await status(socket) == 200
        start = time.monotonic()
        message = await asyncio.wait_for(socket.receive(), seconds + 5)
        elapsed = time.monotonic() - start
        assert message.type in (WSMsgType.CLOSE, WSMsgType.CLOSED), message
        assert seconds - 1 < elapsed < seconds + 3, elapsed


if __name__ == "__main__":
    mode, duration = sys.argv[1], int(sys.argv[2])
    if mode == "keeps":
        keeps(duration)
    else:
        asyncio.run(closes(duration))
    print(f"An idle connection {mode} as expected at {duration} seconds")
