#!/usr/bin/env python3
"""mTLS WebSocket transport for opaque, end-to-end encrypted host connections."""

import argparse
import asyncio
import hashlib
import os
import secrets
import socket
import ssl
from dataclasses import dataclass, field
from urllib.parse import unquote

from aiohttp import WSMsgType, web


@dataclass
class Registration:
    identity: bytes
    control: web.WebSocketResponse
    listener: asyncio.Server | None = None
    pending: dict = field(default_factory=dict)
    tasks: set = field(default_factory=set)
    closing: bool = False


class Relay:
    def __init__(self, public_bind="0.0.0.0"):
        self.ports = {}
        self.public_bind = public_bind

    def authenticate(self, request):
        tls = request.transport.get_extra_info("ssl_object")
        certificate = tls.getpeercert(binary_form=True) if tls else None
        peer = request.transport.get_extra_info("socket")
        if not tls and peer is not None and peer.family == socket.AF_UNIX:
            # Only filesystem-authorized nginx may assert its verified TLS identity.
            pem = request.headers.get("X-Xedoc-Bridge-Client-Cert", "")
            if not pem or len(pem) > 16384:
                raise web.HTTPForbidden()
            try:
                certificate = ssl.PEM_cert_to_DER_cert(unquote(pem, errors="strict"))
            except ValueError:
                raise web.HTTPForbidden() from None
        if not certificate:
            raise web.HTTPForbidden()
        return hashlib.sha256(certificate).digest()

    def port(self, request):
        try:
            port = int(request.match_info["port"])
        except ValueError:
            raise web.HTTPNotFound() from None
        if not 50001 <= port <= 50010:
            raise web.HTTPNotFound()
        return port

    async def control(self, request):
        identity = self.authenticate(request)
        port = self.port(request)
        if port in self.ports or any(
            registration.identity == identity for registration in self.ports.values()
        ):
            raise web.HTTPConflict()
        ws = web.WebSocketResponse(
            heartbeat=20, compress=False, max_msg_size=65536
        )
        registration = Registration(identity, ws)
        self.ports[port] = registration
        try:
            try:
                registration.listener = await asyncio.start_server(
                    lambda reader, writer: self.accept(registration, reader, writer),
                    host=self.public_bind,
                    port=port,
                )
            except OSError:
                raise web.HTTPServiceUnavailable() from None
            if registration.closing:
                raise web.HTTPServiceUnavailable()
            await ws.prepare(request)
            await asyncio.wait_for(ws.send_str("ready"), 15)
            async for message in ws:
                # Ping/pong is handled by aiohttp; control has no application input.
                break
        finally:
            await self.close(port, registration)
        return ws

    def accept(self, registration, reader, writer):
        if registration.closing or len(registration.tasks) >= 48:
            writer.close()
            return
        task = asyncio.create_task(self.forward(registration, reader, writer))
        registration.tasks.add(task)
        task.add_done_callback(registration.tasks.discard)

    async def forward(self, registration, reader, writer):
        nonce = secrets.token_hex(16)
        attached = asyncio.get_running_loop().create_future()
        finished = asyncio.get_running_loop().create_future()
        registration.pending[nonce] = (attached, finished)
        ws = None
        pumps = []
        try:
            await asyncio.wait_for(registration.control.send_str(nonce), 15)
            ws = await asyncio.wait_for(attached, 15)

            async def to_host():
                while data := await reader.read(16384):
                    await asyncio.wait_for(ws.send_bytes(data), 15)

            async def to_device():
                async for message in ws:
                    if message.type != WSMsgType.BINARY:
                        break
                    writer.write(message.data)
                    await asyncio.wait_for(writer.drain(), 15)

            pumps = [asyncio.create_task(to_host()), asyncio.create_task(to_device())]
            await asyncio.wait(pumps, return_when=asyncio.FIRST_COMPLETED)
        except (ConnectionError, RuntimeError, asyncio.TimeoutError):
            pass
        finally:
            registration.pending.pop(nonce, None)
            writer.close()
            for task in pumps:
                task.cancel()
            await asyncio.gather(*pumps, return_exceptions=True)
            if ws is None and attached.done() and not attached.cancelled():
                ws = attached.result()
            if ws is not None:
                try:
                    await asyncio.wait_for(ws.close(), 15)
                except (ConnectionError, RuntimeError, asyncio.TimeoutError):
                    pass
            if not finished.done():
                finished.set_result(None)

    async def data(self, request):
        identity = self.authenticate(request)
        port = self.port(request)
        registration = self.ports.get(port)
        if (
            registration is None
            or registration.closing
            or registration.identity != identity
        ):
            raise web.HTTPForbidden()
        pending = registration.pending.pop(request.match_info["nonce"], None)
        if pending is None:
            raise web.HTTPNotFound()
        attached, finished = pending
        if attached.done():
            raise web.HTTPNotFound()
        ws = web.WebSocketResponse(
            heartbeat=20, compress=False, max_msg_size=65536
        )
        try:
            await ws.prepare(request)
            # The public TCP task owns reads and writes until either peer closes.
            if attached.done():
                await ws.close()
                return ws
            attached.set_result(ws)
            await finished
        finally:
            if not attached.done():
                attached.cancel()
            await ws.close()
        return ws

    async def close(self, port, registration):
        registration.closing = True
        if registration.listener is not None:
            registration.listener.close()
        if self.ports.get(port) is registration:
            del self.ports[port]
        for attached, _ in registration.pending.values():
            attached.cancel()
        for task in list(registration.tasks):
            task.cancel()
        await asyncio.gather(*registration.tasks, return_exceptions=True)
        if registration.listener is not None:
            await registration.listener.wait_closed()

    async def shutdown(self, app):
        await asyncio.gather(
            *(value.control.close() for value in list(self.ports.values())
              if value.control.prepared)
        )
        await asyncio.gather(
            *(self.close(port, value) for port, value in list(self.ports.items()))
        )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--unix-socket", help="Trust nginx identities over this private Unix socket")
    args = parser.parse_args()
    relay = Relay()
    app = web.Application(client_max_size=65536)
    app.router.add_get("/v1/bridge/{port}/control", relay.control)
    app.router.add_get("/v1/bridge/{port}/data/{nonce}", relay.data)
    app.on_shutdown.append(relay.shutdown)
    if args.unix_socket:
        # Unix sockets start with mode 0777; remove execute and other access.
        os.umask(0o117)
        web.run_app(app, path=args.unix_socket, access_log=None)
    else:
        tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        tls.minimum_version = ssl.TLSVersion.TLSv1_2
        tls.load_cert_chain("/etc/xedoc-bridge/server.crt", "/etc/xedoc-bridge/server.key")
        tls.load_verify_locations("/etc/xedoc-bridge/bridge-ca.crt")
        tls.verify_mode = ssl.CERT_REQUIRED
        web.run_app(app, host="0.0.0.0", port=8443, ssl_context=tls, access_log=None)


if __name__ == "__main__":
    main()
