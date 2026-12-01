"""Local-owner bridge settings and live listener/connector transitions."""

import logging

from .bridge_settings import bridge_enabled, bridge_lock, save_bridge
from .errors import BrokerError
from .host_bridge_service import connector_installed, start_existing_connector, stop_connector
from .host_gui_bridge import HostBridgeAccess, load_bridge_config


def bridge_settings_request(handler, body, can_configure: bool) -> None:
    if not can_configure:
        raise PermissionError("Bridge settings require local owner access")
    server = getattr(handler.server, "pairing_server", handler.server)
    home = server.workspaces.home
    with server.pairing_lock, bridge_lock(home):
        if server.bridge_closing:
            raise BrokerError.unavailable()
        configured = (
            (home / "bridge" / "host-gui" / "server.json").is_file()
            and connector_installed(home)
        )
        if handler.command == "GET":
            handler.reply(200, {
                "enabled": bridge_enabled(home),
                "configured": configured,
            })
            return
        if handler.command != "POST":
            handler.reply(405, {"error": "Method not allowed"})
            return
        if set(body) != {"enabled"} or type(body["enabled"]) is not bool:
            raise ValueError("enabled must be a boolean")
        enabled = body["enabled"]
        if enabled and not configured:
            save_bridge(home, True)
            handler.reply(200, {
                "enabled": True, "configured": False, "applied": True,
            })
            return
        if enabled:
            config = load_bridge_config(home)
            if config is None:
                raise ValueError("Configure the bridge with device-pairing setup first")
            config.create_tls_context()
        save_bridge(home, enabled)
        server.bridge_access.close()
        server.bridge_access = HostBridgeAccess(server, home)
        if enabled:
            try:
                if server.bridge_access.server is None:
                    raise ValueError("Could not start the configured bridge listener")
                start_existing_connector(home)
            except (OSError, ValueError):
                save_bridge(home, False)
                server.bridge_access.close()
                server.bridge_access = HostBridgeAccess(server, home)
                try:
                    stop_connector(home)
                except (OSError, ValueError):
                    logging.exception("Could not stop the failed bridge connector")
                raise
        else:
            stop_connector(home)
        handler.reply(200, {
            "enabled": enabled, "configured": configured, "applied": True,
        })
