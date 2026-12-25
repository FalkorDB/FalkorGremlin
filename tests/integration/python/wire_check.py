import asyncio
import os
from uuid import uuid4

from aiohttp import ClientSession, WSMsgType
from gremlin_python.driver.request import RequestMessage
from gremlin_python.driver.serializer import GraphBinarySerializersV1
from gremlin_python.process.anonymous_traversal import traversal


def count_request(name):
    bytecode = traversal().with_remote(None).V().has("name", name).count().bytecode
    message = RequestMessage("traversal", "bytecode", {"gremlin": bytecode, "aliases": {"g": "g"}})
    return GraphBinarySerializersV1().serialize_message(uuid4(), message)


async def receive(socket):
    return GraphBinarySerializersV1().deserialize_message(
        await asyncio.wait_for(socket.receive_bytes(), 5)
    )


async def main():
    url = f"ws://127.0.0.1:{os.environ['FALKORGREMLIN_TEST_GREMLIN_PORT']}/gremlin"
    async with ClientSession() as session:
        async with session.ws_connect(url) as oversized:
            try:
                await oversized.send_bytes(b"x" * (1024 * 1024 + 1))
            except ConnectionError:
                pass
            result = await asyncio.wait_for(oversized.receive(), 5)
            assert result.type in (WSMsgType.CLOSE, WSMsgType.CLOSED, WSMsgType.ERROR), result
            assert result.type != WSMsgType.BINARY, result
        async with session.ws_connect(url) as socket:
            # A rejected request must not close the connection for the next one, up to the
            # number tolerated before authentication.
            for _ in range(8):
                request_id = uuid4()
                await socket.send_bytes(
                    b"\x20application/vnd.graphbinary-v1.0\x81" + request_id.bytes
                )
                response = GraphBinarySerializersV1().deserialize_message(
                    await asyncio.wait_for(socket.receive_bytes(), 5)
                )
                assert response["requestId"] == str(request_id), response
                assert response["status"]["code"] == 498, response
            closed = await asyncio.wait_for(socket.receive(), 5)
            assert closed.type in (WSMsgType.CLOSE, WSMsgType.CLOSED), closed
        async with session.ws_connect(url, autoping=False) as socket:
            # Pings must not extend the time a connection has to authenticate.
            async def ping_until_closed():
                while True:
                    try:
                        await socket.ping()
                    except ConnectionError:
                        return
                    message = await socket.receive()
                    if message.type in (WSMsgType.CLOSE, WSMsgType.CLOSED):
                        return
                    assert message.type == WSMsgType.PONG, message
                    await asyncio.sleep(0.5)

            start = asyncio.get_running_loop().time()
            await asyncio.wait_for(ping_until_closed(), 15)
            elapsed = asyncio.get_running_loop().time() - start
            assert 8 < elapsed < 13, elapsed
        # Requests sent before authentication wait for it, up to 64 requests and 1 MiB in total.
        for sizes in ([0] * 65, [600_000, 600_000]):
            async with session.ws_connect(url) as socket:
                for size in sizes[:-1]:
                    await socket.send_bytes(count_request("x" * size))
                challenge = await receive(socket)
                assert challenge["status"]["code"] == 407, challenge
                try:
                    unexpected = await asyncio.wait_for(socket.receive(), 0.3)
                except asyncio.TimeoutError:
                    pass
                else:
                    raise AssertionError(f"queued requests were answered early: {unexpected}")
            async with session.ws_connect(url) as socket:
                for size in sizes:
                    await socket.send_bytes(count_request("x" * size))
                assert (await receive(socket))["status"]["code"] == 407
                rejected = await receive(socket)
                assert rejected["status"]["code"] == 401, rejected
                assert "Too many requests" in rejected["status"]["message"], rejected
                closed = await asyncio.wait_for(socket.receive(), 5)
                assert closed.type in (WSMsgType.CLOSE, WSMsgType.CLOSED), closed
        async with session.ws_connect(url) as socket:
            unload = await asyncio.create_subprocess_exec(
                "redis-cli", "-e", "-p", os.environ["FALKORGREMLIN_TEST_VALKEY_PORT"],
                "MODULE", "UNLOAD", "falkorgremlin",
                env={**os.environ, "REDISCLI_AUTH": "secret"},
                stdout=asyncio.subprocess.PIPE,
                stderr=asyncio.subprocess.STDOUT,
            )
            try:
                output, _ = await asyncio.wait_for(unload.communicate(), 5)
            except asyncio.TimeoutError:
                unload.kill()
                await unload.wait()
                raise
            assert unload.returncode == 0 and output.strip() == b"OK", output
            message = await asyncio.wait_for(socket.receive(), 5)
            assert message.type in (WSMsgType.CLOSE, WSMsgType.CLOSED), message


if __name__ == "__main__":
    asyncio.run(main())
