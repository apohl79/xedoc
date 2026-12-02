#!/usr/bin/env python3
"""Exercise paired-host grants, device scope, and session authorization over TLS."""

import argparse
import json
from pathlib import Path
import sys
import tempfile
import time

from xedoc_package.remote_agent_payload import build_payload_archive


class Catalog:
    def __init__(self, workspaces):
        self.workspaces = workspaces

    def workspace_list(self):
        return [
            {"workspaceId": workspace.workspace_id, "projects": []}
            for workspace in self.workspaces.workspaces
        ]


class SessionController:
    def __init__(self, roots):
        self.threads = {
            "thread_allowed": {
                "id": "thread_allowed",
                "cwd": str(roots["allowed"]),
                "status": "completed",
                "isRunning": False,
                "turns": [],
            },
            "thread_blocked": {
                "id": "thread_blocked",
                "cwd": str(roots["blocked"]),
                "status": "completed",
                "isRunning": False,
                "turns": [],
            },
        }
        self.on_read = None

    def _start_session(self, cwd):
        thread = {
            "id": "thread_started",
            "cwd": cwd,
            "status": "completed",
            "isRunning": False,
            "turns": [],
        }
        self.threads[thread["id"]] = thread
        return {"thread": thread}

    def _resume_session(self, thread_id):
        return {"thread": self.threads[thread_id]}

    def _attach_session(self, thread_id):
        return {"thread": self.threads[thread_id]}

    def _read_session(self, thread_id, *, include_turns):
        if self.on_read is not None:
            callback, self.on_read = self.on_read, None
            callback()
        return {"thread": self.threads[thread_id]}

    def _latest_active_turn_id(self, thread_id):
        return None

    def _start_turn(self, *args):
        return {"turnId": "turn_started"}

    def _steer_turn(self, *args):
        return {"turnId": "turn_started"}

    def _interrupt_turn(self, *args):
        return None

    def _unsubscribe(self, thread_id):
        return None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--payload", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="xpa-", dir="/tmp") as directory:
        root = Path(directory).resolve()
        payload = args.payload or root / "remote-agent.pyz"
        if args.payload is None:
            build_payload_archive(payload, force=False)
        sys.path.insert(0, str(payload))

        from xedoc_remote_agent.errors import BrokerError, ErrorCode
        from xedoc_remote_agent.extension import RemoteAgentExtension
        from xedoc_remote_agent.ipc import LocalIpcClient, LocalIpcServer
        from xedoc_remote_agent.models import BrokerConfig, BrokerLimits, Workspace
        from xedoc_remote_agent.peer import PeerService
        from xedoc_remote_agent.peer_protocol import PeerEndpoint
        from xedoc_remote_agent.peer_sessions import PeerSessionOperations
        from xedoc_remote_agent.peer_state import Grant, PeerState
        from xedoc_remote_agent.peer_transport import PeerServer
        from xedoc_remote_agent.workspaces import WorkspaceRegistry

        limits = BrokerLimits(8, 65536, 65536, 30, 15, 7)
        roots = {name: root / name for name in ("allowed", "blocked")}
        for workspace_root in roots.values():
            workspace_root.mkdir()
        workspaces = WorkspaceRegistry(
            tuple(
                Workspace(name, workspace_root)
                for name, workspace_root in roots.items()
            )
        )
        catalog = Catalog(workspaces)
        controller = SessionController(roots)

        def host(name, *, with_sessions=False):
            home = root / name
            state = PeerState(home, audit_retention_days=7)
            session_operations = None
            if with_sessions:
                session_operations = PeerSessionOperations(
                    controller,
                    workspaces,
                    max_attached_sessions=8,
                    max_message_bytes=65536,
                    max_result_bytes=65536,
                    max_wait_seconds=30,
                )
            service = PeerService(
                identity=state.ensure_identity(),
                home=home,
                state=state,
                config=BrokerConfig(tuple(workspaces.workspaces), limits),
                catalog=catalog,
                session_operations=session_operations,
            )
            return service

        coordinator = host("coordinator")
        managed = host("managed", with_sessions=True)
        rogue = host("rogue")
        server = PeerServer(
            managed,
            PeerEndpoint("127.0.0.1", 0),
            max_request_bytes=65536,
            max_response_bytes=65536,
        )
        server.start()
        managed._server = server
        endpoint = PeerEndpoint.parse(server.endpoint).value

        try:
            for source, destination, peer_endpoint in (
                (coordinator, managed, endpoint),
                (managed, coordinator, "tls://127.0.0.1:1"),
            ):
                source.state.accept_pair(
                    peer_host_id=destination.host_id,
                    certificate=destination.identity.certificate,
                    endpoint=peer_endpoint,
                    require_pending=False,
                )

            # Recreate the historical paired state: revision zero and no grants.
            with managed.state._lock, managed.state._transaction() as connection:
                connection.execute(
                    "DELETE FROM grants WHERE peer_host_id = ?",
                    (coordinator.host_id,),
                )
                connection.execute(
                    "UPDATE relationships SET grant_revision = 0 WHERE peer_host_id = ?",
                    (coordinator.host_id,),
                )
            migrated = PeerState(root / "managed", audit_retention_days=7)
            managed.state = migrated
            assert migrated.relationship(coordinator.host_id).grant_revision == 1
            assert migrated.current_grants(coordinator.host_id)
            expected = {
                "data": [
                    {"workspaceId": "allowed", "projects": []},
                    {"workspaceId": "blocked", "projects": []},
                ]
            }
            assert (
                coordinator.peer_read("workspace/list", {"hostId": managed.host_id})
                == expected
            )
            print(
                "PASS: paired revision-zero state migrates and workspace/list succeeds"
            )

            scope = {"value": {"workspaces": ["allowed"], "projects": {}}}
            scope_peers = {coordinator.host_id}
            migrated.pairing_device_bound = lambda host_id: host_id in scope_peers
            migrated.pairing_scope_loader = lambda host_id: (
                {
                    "workspaces": list(scope["value"]["workspaces"]),
                    "projects": dict(scope["value"]["projects"]),
                }
                if host_id in scope_peers
                else None
            )
            migrated.pairing_workspaces = workspaces
            revision = migrated.relationship(coordinator.host_id).grant_revision
            grant_expires_at = int(time.time()) + 3600
            migrated.replace_grants(
                peer_host_id=coordinator.host_id,
                revision=revision + 1,
                grants=(
                    Grant("workspaceRead", "blocked", None, None),
                    Grant("sessionRead", "blocked", "thread_blocked", None),
                    Grant("sessionWrite", "blocked", None, grant_expires_at),
                ),
                actor_host_id=managed.host_id,
            )

            ipc_server = LocalIpcServer(
                catalog,
                None,
                host_id=coordinator.host_id,
                max_message_bytes=65536,
                max_result_bytes=65536,
                peer_service=coordinator,
                xedoc_home=root / "coordinator",
            )
            ipc_server.start()
            extension = RemoteAgentExtension(
                LocalIpcClient(
                    xedoc_home=root / "coordinator",
                    max_message_bytes=65536,
                    max_result_bytes=65536,
                ),
                thread_id="thread_parent",
                extension_id="paired-host-functional",
            )
            call_index = 0

            def invoke_remote_tool(tool, arguments):
                nonlocal call_index
                call_index += 1
                response = extension.handle_request(
                    {
                        "method": "item/tool/call",
                        "params": {
                            "threadId": "thread_parent",
                            "turnId": "turn_parent",
                            "callId": f"call_{call_index}",
                            "namespace": "remote",
                            "tool": tool,
                            "arguments": arguments,
                            "extensionId": "paired-host-functional",
                        },
                    }
                )
                assert response["success"], response
                result = json.loads(response["contentItems"][0]["text"])
                assert result["status"] == "ok", result
                return result["result"]

            try:
                workspaces_result = invoke_remote_tool(
                    "workspaces_list", {"hostId": managed.host_id}
                )
                assert workspaces_result == {
                    "data": [{"workspaceId": "allowed", "projects": []}]
                }
                started = invoke_remote_tool(
                    "session_start",
                    {
                        "hostId": managed.host_id,
                        "workspaceId": "allowed",
                        "relativePath": "",
                    },
                )
                waited = invoke_remote_tool(
                    "session_wait",
                    {
                        "hostId": managed.host_id,
                        "operationId": started["operationId"],
                        "timeoutSeconds": 0,
                    },
                )
                assert waited["result"] == {
                    "threadId": "thread_started",
                    "workspaceId": "allowed",
                }
                status = invoke_remote_tool(
                    "session_status",
                    {"hostId": managed.host_id, "threadId": "thread_started"},
                )
                assert status["workspaceId"] == "allowed"
            finally:
                ipc_server.stop()
            print(
                "PASS: remote extension workspace/session tools pass through local IPC to the scoped TLS peer"
            )

            for operation, params in (
                ("session/start", {"workspaceId": "blocked", "relativePath": ""}),
                ("session/status", {"threadId": "thread_blocked"}),
            ):
                try:
                    coordinator.peer_session(operation, managed.host_id, params)
                except BrokerError:
                    pass
                else:
                    raise AssertionError(
                        f"Device scope unexpectedly authorized {operation}"
                    )
            print(
                "PASS: workspace and session operations outside the device scope are denied"
            )

            controller.on_read = lambda: scope.__setitem__(
                "value", {"workspaces": ["blocked"], "projects": {}}
            )
            try:
                coordinator.peer_session(
                    "session/status", managed.host_id, {"threadId": "thread_allowed"}
                )
            except BrokerError:
                pass
            else:
                raise AssertionError(
                    "Session result survived a concurrent scope change"
                )
            scope["value"] = {"workspaces": ["allowed"], "projects": {}}
            print(
                "PASS: a scope change during session/status suppresses the stale result"
            )

            migrated.set_status(
                peer_host_id=coordinator.host_id,
                status="suspended",
                actor_host_id=managed.host_id,
            )
            try:
                coordinator.peer_read("workspace/list", {"hostId": managed.host_id})
            except BrokerError:
                pass
            else:
                raise AssertionError("Suspended paired host remained authorized")
            migrated.accept_pair(
                peer_host_id=coordinator.host_id,
                certificate=coordinator.identity.certificate,
                endpoint="tls://127.0.0.1:1",
                require_pending=False,
            )
            rogue_pairing = migrated.begin_pair(
                peer_host_id=rogue.host_id,
                certificate=rogue.identity.certificate,
                endpoint=endpoint,
                direction="inbound",
                pairing_id="pending_scope_test_0123456789",
                expires_at=int(time.time()) + 60,
            )
            scope_peers.add(rogue.host_id)
            try:
                migrated.admit_read(
                    peer_host_id=rogue.host_id,
                    certificate_fingerprint=rogue_pairing.certificate.fingerprint,
                    scope="workspaceRead",
                )
            except BrokerError as error:
                assert error.code is ErrorCode.UNAUTHORIZED
            else:
                raise AssertionError(
                    "Pending peer bypassed paired-device authorization"
                )
            print("PASS: pending peer remains unauthorized with a device scope")

            migrated.set_status(
                peer_host_id=coordinator.host_id,
                status="revoked",
                actor_host_id=managed.host_id,
            )
            try:
                coordinator.peer_read("workspace/list", {"hostId": managed.host_id})
            except BrokerError:
                pass
            else:
                raise AssertionError("Revoked paired host remained authorized")
            print("PASS: suspended and revoked peer credentials are rejected")
        finally:
            server.stop()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
