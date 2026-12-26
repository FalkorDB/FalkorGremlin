"""Checks request options and result batches. Expects the driver_check.py graph."""
import asyncio
import os
import time
from uuid import uuid4

from aiohttp import ClientSession
from gremlin_python.driver.client import Client
from gremlin_python.driver.driver_remote_connection import DriverRemoteConnection
from gremlin_python.driver.protocol import GremlinServerError
from gremlin_python.driver.request import RequestMessage
from gremlin_python.driver.serializer import GraphBinarySerializersV1
from gremlin_python.process.anonymous_traversal import traversal

URL = f"ws://127.0.0.1:{os.environ['FALKORGREMLIN_TEST_GREMLIN_PORT']}/gremlin"
LOGIN = {"username": "default", "password": "secret"}


def slow(g):
    walk = g.V()
    for _ in range(16):
        walk = walk.both()
    return walk.count()


def rejected(run, code, text):
    try:
        run()
    except GremlinServerError as error:
        assert error.status_code == code and text in str(error).lower(), error
    else:
        raise AssertionError(f"expected an error with {text!r}")


def driver_options():
    remote = DriverRemoteConnection(URL, "g", **LOGIN)
    client = Client(URL, "g", **LOGIN)
    try:
        g = traversal().with_remote(remote)
        names = sorted(g.V().values("name").to_list())
        options = {
            "evaluationTimeout": 4000, "batchSize": 2, "userAgent": "test", "materializeProperties": "tokens",
        }
        source = g
        for name, value in options.items():
            source = source.with_(name, value)
        assert sorted(source.V().values("name").to_list()) == names
        bytecode = g.V().values("name").bytecode
        for size in (1, 2, 3, 100):
            results = client.submit(bytecode, request_options={**options, "batchSize": size})
            assert sorted(item.object for item in results.all().result()) == names

        start = time.monotonic()
        rejected(lambda: slow(g.with_("evaluationTimeout", 50)).next(), 500, "tim")
        submit = lambda **options: client.submit(slow(g).bytecode, request_options=options).all().result()
        rejected(lambda: submit(evaluationTimeout=50), 500, "tim")
        assert time.monotonic() - start < 3
        # The server allows 5 seconds, which a request cannot raise.
        start = time.monotonic()
        rejected(lambda: slow(g.with_("evaluationTimeout", 600_000)).next(), 500, "tim")
        assert 4 < time.monotonic() - start < 8

        for name, value, text in [
            ("evaluationTimeout", 0, "positive"), ("evaluationTimeout", "5", "positive"),
            ("batchSize", -1, "positive"), ("materializeProperties", "all", "tokens"), ("language", "x", "unsupported"),
        ]:
            rejected(lambda: g.with_(name, value).V().to_list(), 498, text)
            rejected(lambda: client.submit(bytecode, request_options={name: value}).all().result(), 498, text)
        assert sorted(g.V().values("name").to_list()) == names
    finally:
        client.close()
        remote.close()


async def batches():
    serializer = GraphBinarySerializersV1()
    async with ClientSession() as session, session.ws_connect(URL) as socket:
        async def send(processor_op, arguments):
            message = RequestMessage("traversal", processor_op, arguments)
            await socket.send_bytes(serializer.serialize_message(uuid4(), message))

        async def replies():
            while True:
                reply = serializer.deserialize_message(await asyncio.wait_for(socket.receive_bytes(), 5))
                yield reply["status"]["code"], len(reply["result"]["data"] or [])
                if reply["status"]["code"] != 206:
                    return

        g = traversal().with_remote(None)
        await send("bytecode", {"gremlin": g.V().count().bytecode, "aliases": {"g": "g"}})
        assert [reply async for reply in replies()] == [(407, 0)]
        await send("authentication", {"sasl": "AGRlZmF1bHQAc2VjcmV0"})
        assert [reply async for reply in replies()] == [(200, 1)]
        for count, expected in [
            (0, [(200, 0)]), (1, [(200, 1)]), (2, [(200, 2)]), (3, [(206, 2), (200, 1)]),
            (5, [(206, 2), (206, 2), (200, 1)]),
        ]:
            query = g.V().both().limit(count).bytecode
            await send("bytecode", {"gremlin": query, "aliases": {"g": "g"}, "batchSize": 2})
            received = [reply async for reply in replies()]
            assert received == expected, (count, received)


driver_options()
asyncio.run(batches())
print("Request options and result batches passed")
