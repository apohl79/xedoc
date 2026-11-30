"""Local-owner host removal and certificate-bound remote self-removal."""

import base64
import ssl

from .ipc import LocalIpcClient


def unpair_request(handler, path, body, account, local_token):
    client = LocalIpcClient(
        xedoc_home=handler.server.workspaces.home,
        max_message_bytes=64 * 1024, max_result_bytes=64 * 1024,
        timeout_seconds=30,
    )
    if path == "/api/device/unpair":
        if handler.command != "POST" or body:
            raise ValueError("Expected POST with an empty object")
        if local_token is not None or not isinstance(handler.connection, ssl.SSLSocket):
            raise PermissionError("Paired device certificate required")
        certificate = handler.connection.getpeercert(binary_form=True)
        if not certificate:
            raise PermissionError("Paired device certificate required")
        result = client.call("device/peer/unpair", {
            "certificate": base64.b64encode(certificate).decode(),
        })
    else:
        if local_token is None or account["role"] != "admin":
            raise PermissionError("Unpairing hosts requires local owner access")
        if path == "/api/hosts/paired" and handler.command == "GET":
            result = client.call("host/paired", {})
        elif path == "/api/hosts/unpair" and handler.command == "POST":
            if set(body) != {"hostId"}:
                raise ValueError("Expected hostId")
            result = client.call("host/remove", body)
        else:
            raise ValueError("Unexpected unpairing request")
    handler.reply(200, result)
