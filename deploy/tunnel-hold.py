#!/usr/bin/python3 -I
"""The only login program for the dedicated account. No shell or commands."""
import asyncio
import os
from pathlib import Path
import re
import sys

HOME = Path("/var/lib/perch-tunnel")


async def copy(reader, writer):
    while chunk := await reader.read(65536):
        writer.write(chunk)
        await writer.drain()
    writer.write_eof()


async def serve(keys):
    original = keys.read()
    fields = os.environ.get("SSH_ORIGINAL_COMMAND", "").split()
    if not original or len(fields) != 2 or fields[0] != original.split()[-1] or not re.fullmatch("[a-f0-9]{24}", fields[1]):
        return
    path = HOME / "run" / fields[1]
    if not path.is_socket():
        return
    port = int(original.split()[-2])
    clients = set()

    async def forward(reader, writer):
        if len(clients) >= 16:
            writer.close()
            return
        clients.add(writer)
        out = None
        try:
            incoming, out = await asyncio.open_unix_connection(path)
            await asyncio.gather(copy(reader, out), copy(incoming, writer))
        except (OSError, RuntimeError):
            pass
        finally:
            if out:
                out.close()
            writer.close()
            clients.remove(writer)

    loop = asyncio.get_running_loop()
    done = asyncio.Event()
    alarm = loop.call_later(65, done.set)

    def beat():
        nonlocal alarm
        alarm.cancel()
        command = os.read(0, 1)
        if command == b".":
            alarm = loop.call_later(65, done.set)
        else:
            done.set()
            if command == b"x":
                keys.seek(0)
                if keys.read() == original:
                    keys.truncate(0)

    try:
        async with await asyncio.start_server(forward, "127.0.0.1", port):
            loop.add_reader(0, beat)
            await done.wait()
    finally:
        loop.remove_reader(0)
        alarm.cancel()
        path.unlink(missing_ok=True)


with (HOME / ".ssh/authorized_keys").open("r+") as keys:
    asyncio.run(serve(keys))
