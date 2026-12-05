"""Issue invitations on the listener protected by the deployment policy."""

import ssl

from .host_bridge_setup import check_bridge_route
from .host_pairing_scope import normalize_scope, require_project, scope_workspaces


def pairing_target(server, route: str | None = None):
    if route not in (None, "direct", "bridge"):
        raise ValueError("Expected a direct or bridge pairing route")
    if route != "bridge" and server.secure and server.device_pairing is not None:
        return server
    return server.bridge_access.server if route != "direct" else None


def can_invite_device(server) -> bool:
    return pairing_target(server) is not None


def invite_device(server, route: str | None = None, *, scope=None) -> dict:
    scope = normalize_scope(scope)
    if scope is not None:
        configured = {entry["workspaceId"] for entry in server.workspaces.snapshot()["workspaces"]}
        if not scope_workspaces(scope) <= configured:
            raise ValueError("Unknown scope workspace")
        for workspace_id, names in scope["projects"].items():
            for name in names:
                require_project(
                    {"scope": scope}, workspace_id, name, service=server.workspaces,
                )
    with server.pairing_lock:
        target = pairing_target(server, route)
        if target is None:
            raise ValueError("Configure LAN HTTPS or a sendnix bridge before inviting a device")
        if getattr(target, "bridge_only", False) and check_bridge_route(
            target, home=server.workspaces.home
        ) != "ready":
            raise ValueError(
                "The public bridge does not present this host's certificate. "
                "Choose Check again in Pair Device to check the route and find an unused port."
            )
        config = target.tls_config
        if config.tls_cert.read_bytes() != target.tls_certificate:
            raise ValueError(
                "The server certificate changed; restart Host GUI before pairing"
            )
        pairing = target.device_pairing
        if (
            ssl.PEM_cert_to_DER_cert(pairing.ca_path.read_text())
            not in target.tls_context.get_ca_certs(binary_form=True)
        ):
            raise ValueError(
                "The running listener client CA changed; restart Host GUI before pairing"
            )
        return pairing.invite_details(
            config, config.tls_cert.parent / "ca-cert.pem",
            route="bridge" if getattr(target, "bridge_only", False) else "direct",
            scope=scope,
        )
