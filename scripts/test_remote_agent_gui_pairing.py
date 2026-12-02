#!/usr/bin/env python3
"""Exercise paired Host GUI authorization over real HTTPS client certificates."""

import argparse
import base64
import http.client
import json
from pathlib import Path
import socket
import ssl
import sys
import tempfile
import threading

from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec

from xedoc_package.remote_agent_payload import build_payload_archive


def enroll_device(pairing, config, server_ca, name):
    invitation = pairing.invite_details(
        config, server_ca, scope={"workspaces": ["workspace"], "projects": {}}
    )["invitation"]
    decoded = base64.urlsafe_b64decode(invitation + "=" * (-len(invitation) % 4))
    details = json.loads(decoded)
    key = ec.generate_private_key(ec.SECP256R1())
    public_key = base64.b64encode(
        key.public_key().public_bytes(
            serialization.Encoding.X962,
            serialization.PublicFormat.UncompressedPoint,
        )
    ).decode()
    proof = (
        f"xedoc-device-enroll-v1\n{config.origin}\n{details['token']}\n"
        f"{public_key}\n{name}"
    )
    enrolled = pairing.enroll(
        {
            "token": details["token"],
            "publicKey": public_key,
            "signature": base64.b64encode(
                key.sign(proof.encode(), ec.ECDSA(hashes.SHA256()))
            ).decode(),
            "name": name,
        },
        config.origin,
    )
    return (
        base64.b64decode(enrolled["certificate"]),
        key.private_bytes(
            serialization.Encoding.PEM,
            serialization.PrivateFormat.PKCS8,
            serialization.NoEncryption(),
        ),
    )


def request(port, context, method, path, *, origin=None, body=None, cookie=None):
    headers = {"Host": f"127.0.0.1:{port}"}
    if origin is not None:
        headers["Origin"] = origin
    if body is not None:
        headers["Content-Type"] = "application/json"
    if cookie is not None:
        headers["Cookie"] = cookie
    connection = http.client.HTTPSConnection(
        "127.0.0.1", port, context=context, timeout=5
    )
    try:
        connection.request(
            method,
            path,
            body=json.dumps(body).encode() if body is not None else None,
            headers=headers,
        )
        response = connection.getresponse()
        payload = response.read()
        set_cookie = response.getheader("Set-Cookie")
        return (
            response.status,
            json.loads(payload) if payload else None,
            set_cookie.split(";", 1)[0] if set_cookie else cookie,
        )
    finally:
        connection.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--payload", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="xg-", dir="/tmp") as directory:
        root = Path(directory).resolve()
        payload = args.payload or root / "remote-agent.pyz"
        if args.payload is None:
            build_payload_archive(payload, force=False)
        sys.path.insert(0, str(payload))

        from xedoc_remote_agent.gui_peer_transport import GuiPeerTransport
        from xedoc_remote_agent.host_device_pairing import HostDevicePairing
        from xedoc_remote_agent.host_gui import HostServer
        from xedoc_remote_agent.host_gui_config import HostGuiConfig
        from xedoc_remote_agent.models import BrokerConfig, BrokerLimits
        from xedoc_remote_agent.peer import PeerService
        from xedoc_remote_agent.peer_state import PeerState
        from xedoc_remote_agent.ipc import LocalIpcServer

        home = root / "home"
        cert_path, key_path, server_ca = HostGuiConfig.generate_tls_material(
            home, "127.0.0.1"
        )
        pairing = HostDevicePairing(home)
        pairing._authority()
        with socket.socket() as reservation:
            reservation.bind(("127.0.0.1", 0))
            port = reservation.getsockname()[1]
        origin = f"https://127.0.0.1:{port}"
        tls_config = HostGuiConfig(
            "127.0.0.1",
            port,
            origin,
            cert_path,
            key_path,
            pairing.ca_path,
            network_mode="external",
        )
        device_certificate, device_key = enroll_device(
            pairing, tls_config, server_ca, "paired-device"
        )
        client_cert = root / "device.pem"
        client_key = root / "device-key.pem"
        client_cert.write_bytes(ssl.DER_cert_to_PEM_cert(device_certificate).encode())
        client_key.write_bytes(device_key)
        context = ssl.create_default_context(cafile=str(server_ca))
        context.load_cert_chain(client_cert, client_key)

        workspace_root = root / "workspace"
        (workspace_root / "demo").mkdir(parents=True)
        limits = BrokerLimits(8, 65536, 65536, 30, 15, 7)
        state = PeerState(home / "remote-agent", audit_retention_days=7)
        identity = state.ensure_identity()
        catalog = type(
            "Catalog",
            (),
            {"workspace_list": lambda self: [], "workspaces": None},
        )()
        service = PeerService(
            identity=identity,
            home=home,
            state=state,
            config=BrokerConfig((), limits),
            catalog=catalog,
        )
        remote_state = PeerState(root / "remote-peer", audit_retention_days=7)
        remote_identity = remote_state.ensure_identity()
        peer_host_id = remote_identity.host_id
        state.accept_device_pair(
            peer_host_id=peer_host_id,
            certificate=remote_identity.certificate,
            endpoint=f"device://{peer_host_id}",
        )
        broker = LocalIpcServer(
            catalog,
            object(),
            host_id=identity.host_id,
            max_message_bytes=65536,
            max_result_bytes=65536,
            peer_service=service,
            xedoc_home=home,
        )
        broker.start()
        gui_peers = broker._gui_peers
        assert isinstance(gui_peers, GuiPeerTransport)
        gui_peers._save(
            peer_host_id,
            {"boundDevice": base64.b64encode(device_certificate).decode()},
        )
        server = HostServer(
            ("127.0.0.1", port),
            origin,
            home,
            tls_config=tls_config,
        )
        server.workspaces._config = lambda: (
            {"workspace": str(workspace_root)},
            {
                "name": {"type": "user", "profile": None, "file": "test"},
                "version": "test",
            },
        )
        server.workspaces.new_session = lambda username, workspace_id, project_name: {
            "threadId": "thread_gui",
            "title": project_name,
        }
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            status, state_response, cookie = request(port, context, "GET", "/api/state")
            assert status == 200 and [
                workspace["workspaceId"] for workspace in state_response["workspaces"]
            ] == ["workspace"]
            status, session, cookie = request(
                port,
                context,
                "POST",
                "/api/session/new",
                origin=origin,
                body={"workspaceId": "workspace", "projectName": "demo"},
                cookie=cookie,
            )
            assert status == 200 and session == {
                "threadId": "thread_gui",
                "title": "demo",
            }
            print("PASS: paired device discovers workspaces and starts a GUI session")

            for relationship_status in ("suspended", "revoked"):
                state.set_status(
                    peer_host_id=peer_host_id,
                    status=relationship_status,
                    actor_host_id=identity.host_id,
                )
                status, _, _ = request(port, context, "GET", "/api/state")
                assert status == 403, (
                    f"{relationship_status} device was accepted by the GUI"
                )
                print(f"PASS: {relationship_status} peer is rejected by the GUI")

            state.remove(peer_host_id=peer_host_id, actor_host_id=identity.host_id)
            status, _, _ = request(port, context, "GET", "/api/state")
            assert status == 403, "Device mapped to a missing peer was accepted"
            print("PASS: mapped device without a paired relationship is rejected")
        finally:
            server.shutdown()
            server.server_close()
            thread.join(timeout=5)
            server.workspaces.close()
            broker.stop()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
