"""Check traversal outcomes and connection lifetime through Valkey or Redis INFO."""

import asyncio
import os
from base64 import b64encode
from uuid import uuid4

from aiohttp import ClientSession
from gremlin_python.driver.request import RequestMessage
from gremlin_python.driver.serializer import GraphBinarySerializersV1
from gremlin_python.process.anonymous_traversal import traversal
from redis import Redis

URL = f"ws://127.0.0.1:{os.environ['FALKORGREMLIN_TEST_GREMLIN_PORT']}/gremlin"
SERIALIZER = GraphBinarySerializersV1()
FIELDS = (
    "active_connections", "completed_requests", "rejected_requests",
    "timed_out_requests", "backend_failures",
)


async def send(socket, op, args):
    request = RequestMessage("traversal", op, args)
    await socket.send_bytes(SERIALIZER.serialize_message(uuid4(), request))


async def submit(socket, query, **options):
    await send(socket, "bytecode", {"gremlin": query.bytecode, "aliases": {"g": "g"}, **options})


async def login(socket, user, password):
    sasl = b64encode(f"\0{user}\0{password}".encode()).decode()
    await send(socket, "authentication", {"sasl": sasl})


async def replies(socket):
    codes = []
    while not codes or codes[-1] == 206:
        message = await asyncio.wait_for(socket.receive_bytes(), 5)
        codes.append(SERIALIZER.deserialize_message(message)["status"]["code"])
    return codes


async def expect_stats(redis, *counts):
    expected = {f"falkorgremlin_{field}": count for field, count in zip(FIELDS, counts)}
    deadline = asyncio.get_running_loop().time() + 3
    while True:
        info = redis.info("falkorgremlin_stats")
        if info == expected:
            return
        assert asyncio.get_running_loop().time() < deadline, (expected, info)
        await asyncio.sleep(0.02)


async def check_metrics():
    g = traversal().with_remote(None)
    with Redis(port=int(os.environ["FALKORGREMLIN_TEST_VALKEY_PORT"]), password="secret") as redis:
        await expect_stats(redis, 0, 0, 0, 0, 0)
        async with ClientSession() as session:
            async with session.ws_connect(URL) as socket:
                await submit(socket, g.V().both().limit(5), batchSize=2)
                assert await replies(socket) == [407]
                await expect_stats(redis, 0, 0, 0, 0, 0)
                await login(socket, "default", "secret")
                assert await replies(socket) == [206, 206, 200]
                await expect_stats(redis, 1, 1, 0, 0, 0)

                await submit(socket, g.V().count(), batchSize=0)
                assert await replies(socket) == [498]
                await expect_stats(redis, 1, 1, 1, 0, 0)

                walk = g.V()
                for _ in range(16):
                    walk = walk.both()
                await submit(socket, walk.count(), evaluationTimeout=50)
                assert await replies(socket) == [500]
                await expect_stats(redis, 1, 1, 1, 1, 0)

            await expect_stats(redis, 0, 1, 1, 1, 0)
            async with session.ws_connect(URL) as socket:
                await submit(socket, g.V().count())
                assert await replies(socket) == [407]
                # This ACL user can log in but cannot issue graph commands.
                await login(socket, "blocked", "blockedpass")
                assert await replies(socket) == [500]
                await expect_stats(redis, 1, 1, 1, 1, 1)
            await expect_stats(redis, 0, 1, 1, 1, 1)


asyncio.run(check_metrics())
print("FalkorGremlin INFO metrics passed")
