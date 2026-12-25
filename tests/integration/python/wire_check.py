import asyncio
import os
from uuid import uuid4

from aiohttp import ClientSession, WSMsgType
from gremlin_python.driver.serializer import GraphBinarySerializersV1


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
                pongs = 0
                try:
                    await socket.ping()
                    while (await socket.receive()).type == WSMsgType.PONG:
                        pongs += 1
                        await asyncio.sleep(1)
                        await socket.ping()
                except ConnectionError:
                    pass
                return pongs

            assert await asyncio.wait_for(ping_until_closed(), 15) > 1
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
