"""CONNECT proxy that leads to one place only: this stack's own TLS server.

Any other target is refused, so it is not an open proxy.  TLS runs end to end
between the device and nginx; nothing is decrypted here."""
import asyncio
import os

TARGET = f"{os.environ['SEARCH_HOST']}:443".lower()


async def pipe(reader, writer):
    try:
        while data := await reader.read(65536):
            writer.write(data)
            await writer.drain()
    except OSError:
        pass
    finally:
        writer.close()


async def serve(reader, writer):
    try:
        head = await asyncio.wait_for(reader.readuntil(b"\r\n\r\n"), 10)
        method, target, *_ = head.split(b"\r\n", 1)[0].decode("ascii").split(" ")
        if method != "CONNECT" or target.lower() != TARGET:
            writer.write(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")
            await writer.drain()
            writer.close()
            return
        up_reader, up_writer = await asyncio.open_connection("tls", 443)
    except (OSError, ValueError, asyncio.TimeoutError, asyncio.IncompleteReadError,
            asyncio.LimitOverrunError):
        writer.close()
        return
    writer.write(b"HTTP/1.1 200 Connection established\r\n\r\n")
    await asyncio.gather(pipe(reader, up_writer), pipe(up_reader, writer))


async def main():
    async with await asyncio.start_server(serve, "0.0.0.0", 8118) as server:
        await server.serve_forever()


asyncio.run(main())
