"""Authenticated host workspace inventory, separate from session relays."""

import argparse
import base64
from dataclasses import replace
import getpass
import hashlib
from http.cookies import SimpleCookie
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from importlib.resources import files
import json
import logging
import os
import secrets
from pathlib import Path
import socket
import ssl
import sys
import threading
import time
from typing import Callable
from urllib.parse import parse_qs, urlsplit

from .errors import BrokerError, ErrorCode
from .bridge_settings import bridge_enabled
from .discovery_settings import discovery_enabled, save_discovery
from .host_auth import HostAuth
from .host_ca import (
    HostCA,
    approved_names,
    join_authority,
    join_discovered_authority,
)
from .host_ca_discovery import HostCADiscovery, discover_shared_cas
from .host_gui_bonjour import HostGuiBonjour
from .host_gui_discovery import HostGuiDiscovery
from .host_gui_config import HostGuiConfig
from .host_gui_bridge import HostBridgeAccess, load_bridge_config
from .host_gui_local import LocalHostAccess
from .host_gui_network import device_invitation, network_command, network_tls_config
from .host_device_pairing import HostDevicePairing
from .host_pairing_activation import can_invite_device, invite_device, pairing_target
from .host_pairing_scope import project_allowed, require_project, scope_choices
from .host_pins import HostPins
from .host_bridge_setup import bridge_setup
from .host_hostname import host_hostname
from .host_workspace import HostWorkspaces
from .host_voice_stream import VoiceTurnStream, serve_voice_turn
from .host_outside_projects import OTHER_WORKSPACE, outside_directory, session_inventory
from .host_session_gui import HostSessionGuis, proxy_session_gui
from .host_terminals import HostTerminals, serve_terminal_socket
from .host_plugin_panels import HostPluginPanels
from .host_browser import HostBrowser
from .host_panel_transport import PanelBroker, proxy_plugin_panel
from .host_updates import HostUpdates
from .host_push import HostPush
from .work_admission import WorkAdmissionGate


class HostServer(ThreadingHTTPServer):
    daemon_threads = True
    # On Windows, SO_REUSEADDR lets other sockets take over the bound port.
    allow_reuse_address = os.name != "nt"

    def __init__(
        self,
        address,
        origin: str,
        home: Path,
        *,
        bootstrap_path: Path | None = None,
        on_workspace_config_changed: Callable[[], None] | None = None,
        work_admission: WorkAdmissionGate | None = None,
        tls_config: HostGuiConfig | None = None,
    ):
        self.address_family = socket.AF_INET6 if ":" in address[0] else socket.AF_INET
        self.origin = origin
        self.authority = urlsplit(origin).netloc
        self.secure = origin.startswith("https://")
        tls_config = tls_config or HostGuiConfig.load(home)
        if tls_config.origin != origin:
            raise ValueError("Running TLS configuration must match the Host GUI origin")
        self.requires_device_pairing = True
        tls_config = network_tls_config(tls_config, home)
        self.tls_config = tls_config
        self.tls_context = tls_config.create_tls_context()
        self.tls_certificate = (
            tls_config.tls_cert.read_bytes() if tls_config.tls_cert is not None else None
        )
        self.active_connections: dict[int, socket.socket] = {}
        self.active_connections_lock = threading.Lock()
        self.device_pairing = (
            HostDevicePairing(home) if tls_config.tls_client_ca is not None else None
        )
        self.pairing_lock = threading.Lock()
        self.bridge_closing = False
        if self.device_pairing is not None and not self.secure:
            raise ValueError("Paired device access requires HTTPS")
        self.hostname = host_hostname()
        self.instance_id = secrets.token_hex(16)
        self.auth = HostAuth(home)
        self.pins = HostPins(home)
        self.ca = HostCA(home)
        self.updates = HostUpdates(home)
        self.workspaces = HostWorkspaces(
            home,
            bootstrap_path=bootstrap_path,
            on_config_changed=on_workspace_config_changed,
            work_admission=work_admission,
        )
        self.session_guis = HostSessionGuis(home, self.workspaces._bootstrap_path)
        self.terminals = HostTerminals(self.workspaces)
        self.plugin_panels = HostPluginPanels(
            home, self.workspaces, self.auth, self.session_guis
        )
        self.browser = HostBrowser(self.plugin_panels)
        self.slots = threading.BoundedSemaphore(48)
        self._last_accept_error = 0.0
        super().__init__(address, HostHandler)
        self.panel_broker = PanelBroker(self.plugin_panels)
        self.push = HostPush(
            home, self.auth, self.workspaces, self.hostname, self.origin
        )
        self.ca_discovery: HostCADiscovery | None = None
        self.host_discovery: HostGuiDiscovery | None = None
        self.bonjour: HostGuiBonjour | None = None
        self.discovery_lock = threading.Lock()
        self.discovery_closing = False
        self.configure_discovery(discovery_enabled(home))
        try:
            self.local_access = LocalHostAccess(self, home)
            self.bridge_access = HostBridgeAccess(self, home)
            if not bridge_enabled(home):
                from .host_bridge_service import stop_connector

                try:
                    stop_connector(home)
                except (OSError, ValueError):
                    logging.exception("Could not stop the disabled bridge connector")
        except BaseException:
            self.server_close()
            self.workspaces.close()
            raise

    def configure_discovery(self, enabled: bool) -> None:
        for name in ("bonjour", "host_discovery", "ca_discovery"):
            discovery = getattr(self, name)
            if discovery is not None:
                discovery.stop()
                setattr(self, name, None)
        if not enabled or self.discovery_closing:
            return
        tls_config = self.tls_config
        ca_certificate = self.ca.directory / "server-cert.pem"
        ca_key = self.ca.directory / "server-key.pem"
        if (
            self.secure
            and (self.ca.directory / "ca-key.pem").exists()
            and tls_config.tls_cert is not None
            and tls_config.tls_key is not None
            and tls_config.tls_cert.resolve() == ca_certificate.resolve()
            and tls_config.tls_key.resolve() == ca_key.resolve()
        ):
            try:
                discovery = HostCADiscovery(
                    self.hostname, self.origin, self.ca.fingerprint()
                )
                if discovery.start():
                    self.ca_discovery = discovery
                else:
                    logging.warning("Host GUI CA LAN discovery is unavailable")
            except (OSError, ValueError):
                logging.warning("Host GUI CA LAN discovery is unavailable")
        if self.secure:
            self.bonjour = HostGuiBonjour(self.hostname, self.origin)
            self.bonjour.start()
            discovery = HostGuiDiscovery(self.hostname, self.origin)
            if discovery.start():
                self.host_discovery = discovery
            else:
                logging.warning("Host GUI LAN discovery is unavailable")

    def origin_for_authority(self, authority: str) -> str:
        scheme = "https" if self.secure else "http"
        return f"{scheme}://{authority}"

    def server_close(self):
        if hasattr(self, "bridge_access"):
            with self.pairing_lock:
                self.bridge_closing = True
                self.bridge_access.close()
        if hasattr(self, "local_access"):
            self.local_access.close()
        self.push.close()
        with self.discovery_lock:
            self.discovery_closing = True
            self.configure_discovery(False)
        self.session_guis.close()
        self.terminals.close()
        self.plugin_panels.close()
        self.panel_broker.close()
        super().server_close()

    def process_request(self, request, client_address):
        if not self.slots.acquire(blocking=False):
            self.shutdown_request(request)
            return
        connection_id = request.fileno()
        with self.active_connections_lock:
            self.active_connections[connection_id] = request
        try:
            super().process_request(request, client_address)
        except BaseException:
            with self.active_connections_lock:
                if self.active_connections.get(connection_id) is request:
                    self.active_connections.pop(connection_id)
            self.slots.release()
            raise

    def close_existing_connections(self, except_connection=None):
        except_id = except_connection.fileno() if except_connection is not None else None
        with self.active_connections_lock:
            connections = [
                (connection_id, connection)
                for connection_id, connection in self.active_connections.items()
                if connection_id != except_id
            ]
        for _, connection in connections:
            try:
                connection.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            self.shutdown_request(connection)

    def get_request(self):
        try:
            return super().get_request()
        except OSError:
            now = time.monotonic()
            if now - self._last_accept_error >= 5:
                self._last_accept_error = now
                logging.warning("Host GUI connection accept failed", exc_info=True)
            raise

    def handle_error(self, request, client_address):
        logging.error("Host GUI connection handler failed", exc_info=True)

    def process_request_thread(self, request, client_address):
        connection_id = request.fileno()
        try:
            request.settimeout(15)
            tls_context = self.tls_context
            if tls_context is not None:
                request = tls_context.wrap_socket(request, server_side=True)
                with self.active_connections_lock:
                    self.active_connections[connection_id] = request
                if tls_context is not self.tls_context:
                    self.shutdown_request(request)
                    return
            super().process_request_thread(request, client_address)
        except OSError:
            logging.warning("Host GUI TLS connection failed", exc_info=True)
            self.shutdown_request(request)
        finally:
            with self.active_connections_lock:
                if self.active_connections.get(connection_id) is request:
                    self.active_connections.pop(connection_id)
            self.slots.release()


class HostGuiService:
    def __init__(
        self,
        home: Path,
        bootstrap_path: Path,
        *,
        on_workspace_config_changed: Callable[[], None] | None = None,
        work_admission: WorkAdmissionGate | None = None,
    ) -> None:
        self.home = home
        self.bootstrap_path = bootstrap_path
        self.on_workspace_config_changed = on_workspace_config_changed
        self.work_admission = work_admission
        self.config = HostGuiConfig.load(home)
        self.origin = self.config.origin
        self.server: HostServer | None = None
        self.thread: threading.Thread | None = None

    def start(self) -> bool:
        server = HostServer(
            (self.config.listen_address, self.config.port),
            self.config.origin,
            self.home,
            bootstrap_path=self.bootstrap_path,
            on_workspace_config_changed=self.on_workspace_config_changed,
            work_admission=self.work_admission,
            tls_config=self.config,
        )
        thread = threading.Thread(
            target=server.serve_forever,
            name="xedoc-host-gui",
            daemon=True,
        )
        try:
            thread.start()
        except BaseException:
            server.server_close()
            server.workspaces.close()
            raise
        self.server = server
        self.thread = thread
        return True

    def stop(self) -> None:
        server, self.server = self.server, None
        thread, self.thread = self.thread, None
        if server is None:
            return
        server.shutdown()
        server.server_close()
        server.workspaces.close()
        if thread is not None:
            thread.join(timeout=5)

    def has_active_turns(self) -> bool:
        server = self.server
        return server is not None and server.workspaces.has_active_turns()


class HostHandler(BaseHTTPRequestHandler):
    server: HostServer

    def setup(self):
        super().setup()
        self.connection.settimeout(15)

    def log_message(self, format, *args):
        pass

    def do_GET(self):
        self.dispatch()

    def do_POST(self):
        self.dispatch()

    do_PUT = do_POST
    do_PATCH = do_POST
    do_DELETE = do_POST
    do_OPTIONS = do_POST
    do_HEAD = do_GET

    def reply(
        self,
        status,
        value,
        *,
        content_type="application/json",
        cookie=None,
        session_frame=False,
        attachment_name=None,
        cache_control="no-store",
    ):
        if cookie is None:
            cookie = getattr(self, "local_session_cookie", None)
        body = value if isinstance(value, bytes) else json.dumps(value).encode()
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        if attachment_name is not None:
            self.send_header(
                "Content-Disposition", f'attachment; filename="{attachment_name}"'
            )
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", cache_control)
        self.send_header("X-Content-Type-Options", "nosniff")
        self.send_header("Referrer-Policy", "no-referrer")
        self.send_header(
            "Content-Security-Policy",
            (
                "default-src 'none'; base-uri 'none'; connect-src 'self'; "
                "img-src 'self' data:; font-src 'self'; object-src blob: data:; "
                "form-action 'none'; frame-ancestors 'self'; script-src 'self'; style-src 'self'; "
                "style-src-attr 'unsafe-inline'"
                if session_frame
                else "default-src 'self'; script-src 'self'; style-src 'self'; "
                "frame-src 'self' slack:; "
                "style-src-elem 'self' 'unsafe-inline'; "
                # xterm's DOM renderer applies 24-bit colors as inline style attributes.
                "style-src-attr 'unsafe-inline'; "
                "object-src 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'"
            ),
        )
        if cookie is not None:
            self.send_header(
                "Set-Cookie",
                f"xedoc_host={cookie}; Path=/; HttpOnly; SameSite=Strict; "
                f"Max-Age={604800 if cookie else 0}"
                + ("; Secure" if self.server.secure else ""),
            )
        self.end_headers()
        self.wfile.write(body)

    def dispatch(self):
        try:
            authority = self.headers.get("Host", "")
            if not authority or (
                not self.server.secure and authority != self.server.authority
            ) or (
                getattr(self.server, "bridge_only", False)
                and authority != self.server.authority
            ):
                self.reply(403, {"error": "Unexpected host"})
                return
            parsed = urlsplit(self.path)
            path = parsed.path
            local_token = getattr(self.server, "local_access_token", None)
            local_browser = False
            if local_token is not None:
                authorization = self.headers.get("Authorization", "")
                local_browser = (
                    self.command == "POST" and path == "/api/browser/command"
                    and secrets.compare_digest(authorization, f"Bearer {local_token}")
                )
                if self.command == "GET" and self.path == "/" and secrets.compare_digest(
                    authorization, f"Bearer {local_token}"
                ):
                    self.local_session_cookie = self.server.auth.owner_session()
                elif not local_browser and not path.startswith("/plugin-ui/"):
                    cookies = SimpleCookie(self.headers.get("Cookie", ""))
                    token = cookies["xedoc_host"].value if "xedoc_host" in cookies else ""
                    self.server.auth.account(token)
            pairing = self.server.device_pairing
            enrollment = self.command == "POST" and self.path == "/api/device/enroll"
            ca_enrollment = (
                self.server.tls_config.network_mode == "internal"
                and not getattr(self.server, "bridge_only", False)
                and self.command == "POST"
                and path in ("/api/ca/enroll", "/api/ca/enroll/discovered")
            )
            agent_request = self.command == "POST" and path == "/api/agent"
            if pairing is not None and not enrollment and not ca_enrollment and not agent_request:
                certificate = (
                    self.connection.getpeercert(binary_form=True)
                    if isinstance(self.connection, ssl.SSLSocket) else None
                )
                if not pairing.allowed(certificate):
                    self.reply(403, {"error": "Paired device certificate required"})
                    return
                if local_token is None:
                    from .ipc import LocalIpcClient

                    try:
                        result = LocalIpcClient(
                            xedoc_home=self.server.workspaces.home,
                            max_message_bytes=64 * 1024,
                            max_result_bytes=64 * 1024,
                        ).call(
                            "device/peer/authorize",
                            {"certificate": base64.b64encode(certificate).decode()},
                        )
                    except Exception as error:
                        raise BrokerError.unavailable(
                            "Paired host authorization could not be checked"
                        ) from error
                    if result.get("authorized") is not True:
                        self.reply(403, {"error": "Paired host is not authorized"})
                        return
            elif local_token is None and not enrollment and not ca_enrollment and not agent_request:
                self.reply(403, {"error": "Use paired HTTPS or this computer's local access"})
                return
            if (
                local_token is None and not enrollment and not ca_enrollment
                and not agent_request and path != "/api/host-info"
            ):
                cookies = SimpleCookie(self.headers.get("Cookie", ""))
                token = cookies["xedoc_host"].value if "xedoc_host" in cookies else ""
                owner_token = self.server.auth.paired_session(certificate, token)
                if owner_token != token:
                    self.local_session_cookie = owner_token
            if path.startswith("/plugin-ui/"):
                if local_token is None:
                    account = self.server.auth.account(
                        getattr(self, "local_session_cookie", None) or token
                    )
                    panel_token = path.split("/", 3)[2]
                    entry = self.server.plugin_panels.entry(panel_token)
                    if entry["owner"][0] != account["username"]:
                        raise PermissionError("Plugin panel access denied")
                proxy_plugin_panel(self, self.server.plugin_panels, path, parsed.query)
                return
            if self.command not in ("GET", "POST"):
                self.reply(405, {"error": "Method not allowed"})
                return
            body = {}
            if self.command == "POST":
                if self.headers.get("Origin") != self.server.origin_for_authority(
                    authority
                ):
                    self.reply(403, {"error": "Unexpected origin"})
                    return
                size = int(self.headers.get("Content-Length", "0"))
                if path == "/api/browser/result":
                    limit = 6 * 1024 * 1024
                elif path in (
                    "/api/session/voice/transcribe",
                    "/api/session/voice/endOfUtterance",
                ):
                    limit = 1_500_000
                else:
                    limit = 4 * 1024 * 1024 if agent_request else 64 * 1024
                if (
                    not 0 < size <= limit
                    or self.headers.get_content_type() != "application/json"
                ):
                    raise ValueError("Expected bounded JSON request")
                body = json.loads(self.rfile.read(size))
                if not isinstance(body, dict):
                    raise ValueError("Expected JSON object")
            if local_browser:
                self.connection.settimeout(125)
                local_login = self.server.auth.owner_session()
                try:
                    account = self.server.auth.account(local_login)
                finally:
                    self.server.auth.logout(local_login)
                self.reply(200, self.server.browser.command(account, body))
                return
            if enrollment and pairing is not None:
                self.reply(200, pairing.enroll(body, self.server.origin))
                return
            if self.command == "POST" and path in {"/api/agent", "/api/agent/pair"}:
                from .ipc import LocalIpcClient

                client = LocalIpcClient(
                    xedoc_home=self.server.workspaces.home,
                    max_message_bytes=4 * 1024 * 1024,
                    max_result_bytes=4 * 1024 * 1024,
                    timeout_seconds=120,
                )
                if path == "/api/agent/pair":
                    certificate = (
                        self.connection.getpeercert(binary_form=True)
                        if isinstance(self.connection, ssl.SSLSocket) else None
                    )
                    if pairing is None or not pairing.allowed(certificate):
                        raise PermissionError("Paired device certificate required")
                    method = "device/peer/pair"
                    params = {
                        "offer": body,
                        "certificate": base64.b64encode(certificate).decode(),
                    }
                else:
                    method, params = "device/peer/request", body
                self.reply(200, client.call(method, params, timeout_seconds=3_605))
                return
            if self.command == "GET" and path in (
                "/",
                "/host.js",
                "/sidebar-menu.js",
                "/activity.js",
                "/updates.js",
                "/plugin-panels.js",
                "/browser-automation.js",
                "/browser-page.js",
                "/terminals.js",
                "/xterm.js",
                "/xterm-addon-fit.js",
                "/xterm.css",
                "/host.css",
                "/favicon.svg",
                "/favicon.png",
                "/favicon.ico",
                "/onepassword-icon.png",
                "/IosevkaTermNFM-Medium.woff2",
                "/XedocAile-Regular.woff2",
            ):
                asset = {
                    "/": "host.html",
                    "/host.js": "host.js",
                    "/sidebar-menu.js": "sidebar-menu.js",
                    "/activity.js": "activity.js",
                    "/updates.js": "updates.js",
                    "/plugin-panels.js": "plugin-panels.js",
                    "/browser-automation.js": "browser-automation.js",
                    "/browser-page.js": "browser-page.js",
                    "/terminals.js": "terminals.js",
                    "/xterm.js": "xterm.js",
                    "/xterm-addon-fit.js": "xterm-addon-fit.js",
                    "/xterm.css": "xterm.css",
                    "/host.css": "host.css",
                    "/favicon.svg": "favicon.svg",
                    "/favicon.png": "favicon.png",
                    "/favicon.ico": "favicon.ico",
                    "/onepassword-icon.png": "onepassword-icon.png",
                    "/IosevkaTermNFM-Medium.woff2": "IosevkaTermNFM-Medium.woff2",
                    "/XedocAile-Regular.woff2": "XedocAile-Regular.woff2",
                }[path]
                kind = {
                    "/": "text/html; charset=utf-8",
                    "/host.js": "text/javascript",
                    "/sidebar-menu.js": "text/javascript",
                    "/activity.js": "text/javascript",
                    "/updates.js": "text/javascript",
                    "/plugin-panels.js": "text/javascript",
                    "/browser-automation.js": "text/javascript",
                    "/browser-page.js": "text/javascript",
                    "/terminals.js": "text/javascript",
                    "/xterm.js": "text/javascript",
                    "/xterm-addon-fit.js": "text/javascript",
                    "/xterm.css": "text/css",
                    "/host.css": "text/css",
                    "/favicon.svg": "image/svg+xml",
                    "/favicon.png": "image/png",
                    "/favicon.ico": "image/x-icon",
                    "/onepassword-icon.png": "image/png",
                    "/IosevkaTermNFM-Medium.woff2": "font/woff2",
                    "/XedocAile-Regular.woff2": "font/woff2",
                }[path]
                self.reply(
                    200,
                    files("xedoc_remote_agent")
                    .joinpath("host_assets", asset)
                    .read_bytes(),
                    content_type=kind,
                    cache_control="max-age=86400" if kind == "font/woff2" else "no-store",
                )
                return
            if self.command == "GET" and path == "/api/host-info":
                self.reply(200, {
                    "hostname": self.server.hostname,
                    "pairingId": hashlib.sha256(ssl.PEM_cert_to_DER_cert(
                        HostDevicePairing(self.server.workspaces.home).ca_path.read_text()
                    )).hexdigest() if self.server.secure else "",
                    "pairingCA": base64.b64encode(ssl.PEM_cert_to_DER_cert(
                        HostDevicePairing(self.server.workspaces.home).ca_path.read_text()
                    )).decode() if self.server.secure else "",
                })
                return
            if self.command == "GET" and path == "/ca.crt":
                self.reply(
                    200,
                    self.server.ca.certificate(),
                    content_type="application/x-x509-ca-cert",
                    attachment_name="xedoc-lan-ca.crt",
                )
                return
            if self.command == "GET" and path == "/ca.mobileconfig":
                self.reply(
                    200,
                    self.server.ca.mobileconfig(),
                    content_type="application/x-apple-aspen-config",
                    attachment_name="xedoc-lan-ca.mobileconfig",
                )
                return
            if self.command == "GET" and path == "/api/ca/fingerprint":
                self.reply(200, {"sha256": self.server.ca.fingerprint()})
                return
            if self.command == "GET" and path in ("/trust", "/trust.js"):
                asset = "trust.html" if path == "/trust" else "trust.js"
                self.reply(
                    200,
                    files("xedoc_remote_agent")
                    .joinpath("host_assets", asset)
                    .read_bytes(),
                    content_type="text/html; charset=utf-8"
                    if path == "/trust"
                    else "text/javascript",
                )
                return
            if self.command == "POST" and path == "/api/ca/enroll":
                self.reply(
                    200, self.server.ca.enroll(body.get("token"), body.get("csr"))
                )
                return
            if self.command == "POST" and path == "/api/ca/enroll/discovered":
                discovery = self.server.ca_discovery
                if discovery is None or not discovery.consume_challenge(
                    body.get("challenge"), self.client_address[0]
                ):
                    raise PermissionError("Invalid or expired CA discovery challenge")
                self.reply(
                    200,
                    self.server.ca.enroll_discovered(
                        body.get("csr"), self.client_address[0]
                    ),
                )
                return
            cookies = SimpleCookie(self.headers.get("Cookie", ""))
            token = getattr(self, "local_session_cookie", None) or (
                cookies["xedoc_host"].value if "xedoc_host" in cookies else ""
            )
            if self.command == "POST" and path == "/api/push/unregister":
                self.server.push.unregister(body.get("subscriptionId"), token)
                self.reply(200, {"registered": False})
                return
            account = self.server.auth.account(token)
            admin = account["role"] == "admin"
            service = self.server.workspaces
            if path in {"/api/hosts/paired", "/api/hosts/unpair", "/api/device/unpair"}:
                from .host_unpair import unpair_request

                unpair_request(self, path, body, account, local_token)
                return
            can_configure_discovery = local_token is not None and admin
            if path == "/api/settings/bridge":
                from .host_bridge_control import bridge_settings_request

                bridge_settings_request(self, body, can_configure_discovery)
                return
            if path == "/api/settings/discovery":
                if not can_configure_discovery:
                    raise PermissionError("Discovery settings require local owner access")
                with self.server.discovery_lock:
                    if self.server.discovery_closing:
                        raise BrokerError.unavailable()
                    if self.command == "GET":
                        self.reply(200, {"enabled": discovery_enabled(service.home)})
                    elif self.command == "POST":
                        if set(body) != {"enabled"} or type(body["enabled"]) is not bool:
                            raise ValueError("enabled must be a boolean")
                        from .ipc import LocalIpcClient

                        enabled = body["enabled"]
                        save_discovery(service.home, enabled)
                        self.server.configure_discovery(enabled)
                        LocalIpcClient(
                            xedoc_home=service.home, timeout_seconds=60,
                            max_message_bytes=64 * 1024, max_result_bytes=64 * 1024,
                        ).call("host/discovery/reload", {})
                        self.reply(200, {"enabled": enabled, "applied": True})
                    else:
                        self.reply(405, {"error": "Method not allowed"})
                return
            if self.command == "GET" and path == "/api/push/status":
                self.reply(200, self.server.push.status())
                return
            if self.command == "POST" and path == "/api/push/register":
                self.server.push.register(
                    body, token, account, self.server.origin_for_authority(authority)
                )
                self.reply(200, {"registered": True})
                return
            if self.command == "GET" and path == "/api/hosts/discover":
                from .ipc import LocalIpcClient

                client = LocalIpcClient(
                    xedoc_home=service.home,
                    max_message_bytes=64 * 1024,
                    max_result_bytes=64 * 1024,
                )
                hosts = client.call("host/list", {})["data"]
                self.reply(
                    200,
                    {
                        "hosts": [
                            {"hostname": host.get("hostname") or host["hostId"],
                             "origin": host["endpoint"]}
                            for host in hosts
                            if host["status"] == "paired"
                            and host["endpoint"].startswith("https://")
                        ]
                    },
                )
                return
            if self.command == "GET" and path.startswith("/session-ui/"):
                parts = path.split("/", 3)
                if len(parts) != 4:
                    self.reply(404, {"error": "Not found"})
                    return
                gui_token, resource = parts[2:]
                entry = self.server.session_guis.entry(gui_token, account)
                proxy_session_gui(self, entry, gui_token, resource, token)
                return
            if self.command == "GET" and path == "/api/terminal/socket":
                query = parse_qs(parsed.query)
                serve_terminal_socket(
                    self,
                    account,
                    token,
                    query.get("terminalId", [""])[0],
                    int(query.get("offset", ["0"])[0]),
                )
                return
            if self.command == "GET" and path == "/api/terminal/list":
                self.reply(200, {"terminals": self.server.terminals.list(account)})
                return
            if self.command == "POST" and path == "/api/terminal/close":
                terminal_id = body.get("terminalId")
                if not isinstance(terminal_id, str):
                    raise ValueError("Terminal ID is required")
                self.server.terminals.close(account["username"], terminal_id)
                self.reply(200, {"ok": True})
                return
            if self.command == "GET" and path == "/api/state":
                state = service.snapshot()
                allowed = (
                    {entry["workspaceId"] for entry in state["workspaces"]}
                    if admin
                    else set(account["workspaces"])
                )
                state["workspaces"] = [
                    entry
                    for entry in state["workspaces"]
                    if entry["workspaceId"] in allowed
                ]
                if admin:
                    state["workspaces"].append(
                        {
                            "workspaceId": OTHER_WORKSPACE,
                            "label": "Other folders",
                            "root": "",
                            "external": True,
                        }
                    )
                self.reply(
                    200,
                    {
                        **state,
                        "account": account,
                        "hostname": self.server.hostname,
                        "instanceId": self.server.instance_id,
                        "canConfigureDiscovery": can_configure_discovery,
                        "canConfigureBridge": can_configure_discovery,
                    },
                )
                return
            if self.command == "GET" and path == "/api/activity":
                roots, _ = service._config()
                inventory = session_inventory(
                    service, account["username"], roots, include_outside=admin
                )
                self.reply(
                    200,
                    {
                        "workspaces": [
                            {"workspaceId": key, "sessions": [
                                session for session in sessions
                                if project_allowed(account.get("scope"), service, key, session["projectName"])
                            ]}
                            for key, sessions in inventory.items()
                            if admin
                            or (key != OTHER_WORKSPACE and key in account["workspaces"])
                        ]
                    },
                )
                return
            if self.command == "POST" and path in (
                "/api/session/voice/mode",
                "/api/session/voice/liveSession",
                "/api/session/voice/transcribe",
                "/api/session/voice/endOfUtterance",
                "/api/session/voice/synthesize",
                "/api/session/voice/turn",
                "/api/session/voice/turn/stream",
            ):
                self.connection.settimeout(
                    45 if path == "/api/session/voice/liveSession" else 305
                )
                gui_token = body.get("guiToken")
                if not isinstance(gui_token, str):
                    raise BrokerError.not_found()
                entry = self.server.session_guis.entry(gui_token, account)
                if path == "/api/session/voice/mode":
                    self.reply(200, service.voice_status(entry["threadId"]))
                elif path == "/api/session/voice/liveSession":
                    self.reply(
                        200,
                        service.live_voice_session(
                            entry["threadId"],
                            body.get("sdp"),
                            body.get("voice"),
                        ),
                    )
                elif path == "/api/session/voice/transcribe":
                    self.reply(
                        200,
                        service.transcribe_voice(
                            entry["threadId"],
                            body.get("audioBase64"),
                            body.get("locale"),
                        ),
                    )
                elif path == "/api/session/voice/endOfUtterance":
                    self.reply(
                        200,
                        service.end_of_utterance_voice(
                            entry["threadId"],
                            body.get("audioBase64"),
                            body.get("confidenceThreshold"),
                        ),
                    )
                elif path == "/api/session/voice/synthesize":
                    self.reply(
                        200,
                        service.synthesize_voice(
                            entry["threadId"],
                            body.get("text"),
                            body.get("locale"),
                            body.get("voice"),
                        ),
                    )
                elif path == "/api/session/voice/turn/stream":
                    stream = VoiceTurnStream(
                        service,
                        account["username"],
                        entry["workspaceId"],
                        entry["projectName"],
                        entry["threadId"],
                        body.get("transcript"),
                    )
                    serve_voice_turn(self, stream)
                else:
                    self.reply(
                        200,
                        service.start_voice_turn(
                            account["username"],
                            entry["workspaceId"],
                            entry["projectName"],
                            entry["threadId"],
                            body.get("transcript"),
                        ),
                    )
                return
            workspace_id = (
                body.get("workspaceId")
                if self.command == "POST"
                else parse_qs(parsed.query).get("workspaceId", [""])[0]
            )
            if path in (
                "/api/project/sessions",
                "/api/session/open",
                "/api/session/new",
                "/api/session/data",
                "/api/session/close",
                "/api/session/turn",
                "/api/session/gui",
                "/api/session/rebind",
                "/api/terminal/new",
                "/api/plugin/panels",
                "/api/plugin/actions",
                "/api/plugin/composer",
                "/api/plugin/open",
                "/api/plugin/close",
                "/api/browser/command",
                "/api/browser/poll",
                "/api/browser/result",
            ):
                multiplex_browser_poll = path == "/api/browser/poll" and "sessions" in body
                if not admin and not multiplex_browser_poll and (
                    workspace_id == OTHER_WORKSPACE
                    or workspace_id not in account["workspaces"]
                ):
                    self.reply(403, {"error": "Workspace access denied"})
                    return
                project_name = (
                    body.get("projectName")
                    if self.command == "POST"
                    else parse_qs(parsed.query).get("projectName", [""])[0]
                )
                if not multiplex_browser_poll:
                    require_project(account, workspace_id, project_name, service=service)
                if path == "/api/browser/command":
                    raise BrokerError.unauthorized(
                        "Browser commands require local host authentication"
                    )
                if path.startswith("/api/browser/"):
                    if self.command != "POST":
                        self.reply(405, {"error": "Method not allowed"})
                        return
                    thread_id = body.get("threadId")
                    browser = self.server.browser
                    if path == "/api/browser/poll":
                        self.reply(200, browser.poll(
                            account, workspace_id, project_name, thread_id,
                            **({"sessions": body["sessions"]} if "sessions" in body else {}),
                        ))
                    elif path == "/api/browser/result":
                        self.reply(200, browser.complete(
                            account, workspace_id, project_name, thread_id, body
                        ))
                    else:
                        self.reply(404, {"error": "Not found"})
                    return
                if path.startswith("/api/plugin/"):
                    params = body if self.command == "POST" else {
                        key: values[0] for key, values in parse_qs(parsed.query).items()
                    }
                    thread_id = params.get("threadId")
                    panels = self.server.plugin_panels
                    if self.command == "GET" and path == "/api/plugin/panels":
                        self.reply(200, panels.snapshot(
                            account, workspace_id, project_name, thread_id
                        ))
                    elif self.command == "POST" and path == "/api/plugin/actions":
                        self.reply(200, panels.actions(
                            account, workspace_id, project_name, thread_id, body.get("target")
                        ))
                    elif self.command == "POST" and path == "/api/plugin/composer":
                        self.reply(200, panels.composer(
                            account, workspace_id, project_name, thread_id,
                            body.get("pluginId"), body.get("panelId"), body.get("buttonId"),
                            body.get("target"),
                        ))
                    elif self.command == "POST" and path == "/api/plugin/open":
                        self.reply(200, panels.open(
                            account, workspace_id, project_name, thread_id,
                            body.get("pluginId"), body.get("panelId"), body.get("target"),
                            body.get("handlerId"),
                        ))
                    elif self.command == "POST" and path == "/api/plugin/close":
                        panels.close_panel(
                            account, workspace_id, project_name, thread_id, body.get("panelId")
                        )
                        self.reply(200, {"ok": True})
                    else:
                        self.reply(405, {"error": "Method not allowed"})
                    return
                if self.command == "POST" and path == "/api/session/rebind":
                    thread_id = body.get("threadId")
                    with service._lock:
                        project = service._project_path(workspace_id, project_name)
                        service._thread_for_project(thread_id, project)
                        previous_thread_id = self.server.session_guis.rebind(
                            body.get("token"), account, workspace_id,
                            project_name, thread_id,
                        )
                        if previous_thread_id != thread_id:
                            service._remember_closed(
                                account["username"], previous_thread_id, True
                            )
                        service._remember_closed(
                            account["username"], thread_id, False
                        )
                    if previous_thread_id != thread_id:
                        self.server.plugin_panels.close(
                            account["username"], previous_thread_id
                        )
                    self.server.plugin_panels.attach(
                        account, token, workspace_id, project_name, thread_id, project
                    )
                    self.reply(200, {"ok": True})
                    return
                if self.command == "POST" and path == "/api/session/gui":
                    thread_id = body.get("threadId")
                    with service._lock:
                        project = service._project_path(workspace_id, project_name)
                        service._thread_for_project(thread_id, project)
                        result = service._request(
                            "thread/webUi/open", {"threadId": thread_id}
                        )
                    gui = self.server.session_guis.open(
                        account["username"],
                        workspace_id,
                        project_name,
                        thread_id,
                        project,
                        result["url"],
                    )
                    self.server.plugin_panels.attach(
                        account, token, workspace_id, project_name, thread_id, project
                    )
                    self.reply(200, gui)
                    return
                if self.command == "GET" and path == "/api/project/sessions":
                    include_history = (
                        parse_qs(parsed.query).get("includeHistory", [""])[0] == "1"
                    )
                    sessions = service.project_sessions(
                        account["username"],
                        workspace_id,
                        project_name,
                        include_history=include_history,
                    )
                    self.reply(200, {"sessions": sessions})
                    return
                if self.command == "POST" and path == "/api/session/new":
                    self.reply(
                        200,
                        service.new_session(
                            account["username"], workspace_id, project_name
                        ),
                    )
                    return
                if self.command == "POST" and path == "/api/session/open":
                    self.reply(
                        200,
                        service.resume_session(
                            account["username"],
                            workspace_id,
                            project_name,
                            body.get("threadId"),
                            archived=body.get("archived") is True,
                        ),
                    )
                    return
                if self.command == "GET" and path == "/api/session/data":
                    query = parse_qs(parsed.query)
                    thread_id = query.get("threadId", [""])[0]
                    self.reply(
                        200,
                        service.session_data(
                            account["username"],
                            workspace_id,
                            project_name,
                            thread_id,
                            query.get("cursor", [None])[0],
                        ),
                    )
                    return
                if self.command == "POST" and path == "/api/session/close":
                    service.close_session(
                        account["username"],
                        workspace_id,
                        project_name,
                        body.get("threadId"),
                    )
                    self.server.session_guis.close(
                        account["username"], body.get("threadId")
                    )
                    self.server.plugin_panels.close(
                        account["username"], body.get("threadId")
                    )
                    self.reply(200, {"ok": True})
                    return
                if self.command == "POST" and path == "/api/session/turn":
                    result = service.start_turn(
                        account["username"],
                        workspace_id,
                        project_name,
                        body.get("threadId"),
                        body.get("message"),
                    )
                    self.reply(200, result)
                    return
                if self.command == "POST" and path == "/api/terminal/new":
                    with service._lock:
                        project = service._project_path(workspace_id, project_name)
                    self.reply(
                        200,
                        self.server.terminals.open(
                            account["username"],
                            workspace_id,
                            project_name,
                            project,
                            body.get("cols"),
                            body.get("rows"),
                        ),
                    )
                    return
                self.reply(404, {"error": "Not found"})
                return
            if path in (
                "/api/projects",
                "/api/project/pin",
                "/api/project/create",
                "/api/project/clone",
            ):
                if not admin and (
                    workspace_id == OTHER_WORKSPACE
                    or workspace_id not in account["workspaces"]
                ):
                    self.reply(403, {"error": "Workspace access denied"})
                    return
                if self.command == "GET" and path == "/api/projects":
                    pins = self.server.pins.get(account["username"], workspace_id)
                    projects = service.projects(
                        workspace_id,
                        username=account["username"],
                        activity_only=parse_qs(parsed.query).get(
                            "activity", [""]
                        )[0]
                        == "1",
                    )
                    if workspace_id == OTHER_WORKSPACE:
                        listed = {project["name"] for project in projects}
                        projects.extend(
                            {
                                "name": name,
                                "label": Path(name).name or name,
                                "path": name,
                                "updatedAt": 0,
                                "sessionActivity": [],
                            }
                            for name in pins
                            if name not in listed
                        )
                    projects = [
                        project for project in projects
                        if project_allowed(account.get("scope"), service, workspace_id, project["name"])
                    ]
                    pins = [
                        name for name in pins
                        if project_allowed(account.get("scope"), service, workspace_id, name)
                    ]
                    self.reply(
                        200,
                        {
                            "projects": projects,
                            "pins": pins,
                        },
                    )
                    return
                require_project(
                    account, workspace_id, body.get("projectName")
                    if path == "/api/project/pin" else body.get("name"),
                )
                if self.command == "POST" and path == "/api/project/pin":
                    if workspace_id != OTHER_WORKSPACE and workspace_id not in {
                        entry["workspaceId"] for entry in service.snapshot()["workspaces"]
                    }:
                        raise ValueError("Unknown workspace")
                    self.reply(
                        200,
                        {
                            "pins": self.server.pins.set(
                                account["username"],
                                workspace_id,
                                body.get("projectName"),
                                body.get("pinned"),
                            )
                        },
                    )
                    return
                if self.command == "POST" and path == "/api/project/create":
                    service.create_project(workspace_id, body.get("name"))
                    self.reply(200, {"ok": True})
                    return
                if self.command == "POST" and path == "/api/project/clone":
                    if body.get("source") == "github" and not admin:
                        self.reply(
                            403,
                            {
                                "error": "Administrator access is required to use the host GitHub CLI credentials"
                            },
                        )
                        return
                    name = service.clone_project(
                        workspace_id,
                        body.get("url"),
                        body.get("name"),
                        body.get("source", "https"),
                    )
                    self.reply(200, {"name": name})
                    return
            if not admin:
                self.reply(403, {"error": "Administrator access required"})
                return
            if self.command == "POST" and path == "/api/device/agent-host":
                if local_token is None:
                    raise PermissionError("Use this computer's local desktop connection")
                from .ipc import LocalIpcClient

                client = LocalIpcClient(
                    xedoc_home=service.home,
                    max_message_bytes=64 * 1024,
                    max_result_bytes=64 * 1024,
                    timeout_seconds=60,
                )
                self.reply(200, client.call("host/pair-device", body))
                return
            pairing_server = getattr(self.server, "pairing_server", self.server)
            bridge = pairing_server.bridge_access.server
            target = pairing_target(pairing_server)
            pairing = target.device_pairing if target is not None else None
            if self.command == "POST" and path == "/api/device/bridge-reload":
                if local_token is None:
                    self.reply(403, {"error": "Run bridge setup on the host itself"})
                    return
                if body:
                    raise ValueError("Expected an empty bridge reload request")
                with pairing_server.pairing_lock:
                    home = pairing_server.workspaces.home
                    if pairing_server.bridge_closing or not bridge_enabled(home):
                        raise ValueError("Bridge access is disabled in this computer's Settings")
                    config = load_bridge_config(home)
                    if config is None:
                        raise ValueError("Configure the bridge before starting its connector")
                    config.create_tls_context()
                    pairing_server.bridge_access.close()
                    pairing_server.bridge_access = HostBridgeAccess(pairing_server, home)
                    bridge = pairing_server.bridge_access.server
                    if bridge is None:
                        raise ValueError("Could not start the configured bridge listener")
                    self.reply(200, {"enabled": True, "origin": bridge.origin})
                return
            if self.command == "GET" and path == "/api/device/bridge-setup":
                if not bridge_enabled(service.home):
                    self.reply(200, {
                        "status": "disabled", "origin": None, "suggestedOrigin": None,
                    })
                else:
                    self.reply(200, bridge_setup(bridge, home=service.home))
                return
            if self.command == "GET" and path == "/api/device/pairing":
                self.reply(200, {
                    "enabled": target is not None,
                    "canInvite": can_invite_device(pairing_server),
                    "origin": target.origin if target is not None else None,
                    "networkMode": pairing_server.tls_config.network_mode,
                    "routes": [
                        {"route": route, "origin": listener.origin}
                        for route in ("direct", "bridge")
                        if (listener := pairing_target(pairing_server, route)) is not None
                    ],
                    "scopeChoices": scope_choices(service),
                })
                return
            if self.command == "POST" and path in (
                "/api/device/invite", "/api/device/pairing-status"
            ):
                if target is None:
                    self.reply(409, {
                        "error": "Configure LAN HTTPS with host-gui setup, or configure "
                        "a sendnix bridge with device-pairing setup, then try again."
                    })
                    return
                if path == "/api/device/pairing-status":
                    if pairing is None:
                        self.reply(409, {"error": "Create a device invitation first"})
                        return
                    if set(body) != {"invitationId"}:
                        raise ValueError("Expected an invitation ID")
                    self.reply(200, pairing.invitation_status(body["invitationId"]))
                    return
                if set(body) - {"route", "scope"} or (
                    "route" in body and body["route"] not in ("direct", "bridge")
                ):
                    raise ValueError("Expected a direct or bridge invitation request")
                self.reply(200, invite_device(
                    pairing_server, body.get("route"), scope=body.get("scope"),
                ))
                return
            if self.command == "POST" and path in (
                "/api/project/open-folder", "/api/session/instant"
            ):
                if path == "/api/session/instant":
                    directory = Path(
                        HostGuiConfig.load(service.home).instant_chat_directory
                    )
                    directory.mkdir(mode=0o700, parents=True, exist_ok=True)
                    directory = outside_directory(str(directory))
                else:
                    directory = outside_directory(body.get("path"))
                roots, _ = service._config()
                workspace_id = next(
                    (
                        key
                        for key, root in roots.items()
                        if directory.parent == Path(root).resolve()
                        and not directory.name.startswith(".")
                    ),
                    OTHER_WORKSPACE,
                )
                project = (
                    str(directory)
                    if workspace_id == OTHER_WORKSPACE
                    else directory.name
                )
                result = service.new_session(
                    account["username"], workspace_id, project
                )
                self.reply(
                    200,
                    {"workspaceId": workspace_id, "projectName": project, **result},
                )
                return
            if self.command == "GET" and path == "/api/update/check":
                self.reply(200, self.server.updates.check())
                return
            if self.command == "GET" and path == "/api/update/status":
                cursor = int(parse_qs(parsed.query).get("cursor", ["0"])[0])
                self.reply(200, self.server.updates.status(cursor))
                return
            if self.command == "POST" and path == "/api/update/start":
                self.reply(200, self.server.updates.start(body.get("tag")))
                return
            if self.command == "POST" and path == "/api/update/input":
                self.server.updates.input(body.get("data"))
                self.reply(200, {"ok": True})
                return
            if self.command == "GET" and path == "/api/browse":
                self.reply(
                    200,
                    service.browse(
                        parse_qs(parsed.query).get("path", [str(Path.home())])[0]
                    ),
                )
                return
            if self.command == "POST" and path == "/api/workspace/add":
                service.add(workspace_id, body.get("root"), body.get("create") is True)
            elif self.command == "POST" and path == "/api/workspace/remove":
                service.remove(workspace_id)
                self.server.session_guis.close(workspace_id=workspace_id)
                self.server.terminals.close(workspace_id=workspace_id)
                self.server.plugin_panels.close(workspace_id=workspace_id)
            else:
                self.reply(404, {"error": "Not found"})
                return
            self.reply(200, {"ok": True})
        except PermissionError as error:
            self.reply(401, {"error": str(error)})
        except (ValueError, TypeError, KeyError) as error:
            self.reply(400, {"error": str(error)})
        except BrokerError as error:
            status = {
                ErrorCode.INVALID_REQUEST: 400,
                ErrorCode.UNAUTHORIZED: 403,
                ErrorCode.NOT_FOUND: 404,
                ErrorCode.CONFLICT: 409,
                ErrorCode.LIMIT_EXCEEDED: 413,
                ErrorCode.UNAVAILABLE: 503,
                ErrorCode.INTERNAL: 500,
            }[error.code]
            self.reply(status, {"error": error.message})
        except OSError:
            logging.warning("Host GUI request unavailable", exc_info=True)
            self.reply(
                503,
                {
                    "error": "Host service unavailable; check the controller and workspace configuration"
                },
            )
        except Exception:
            logging.exception("Host GUI request failed")
            self.reply(500, {"error": "Host request failed"})


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(prog="xedoc-remote-agentd host-gui")
    parser.add_argument(
        "action", choices=("setup", "serve", "invite", "network", "pair-device")
    )
    parser.add_argument("network_mode", nargs="?", choices=("internal", "external"))
    parser.add_argument(
        "--xedoc-home",
        type=Path,
        default=Path(os.environ.get("XEDOC_HOME", Path.home() / ".xedoc")),
    )
    parser.add_argument("--listen", default="0.0.0.0")
    parser.add_argument("--port", type=int, default=50000)
    parser.add_argument("--origin")
    parser.add_argument("--tls-cert")
    parser.add_argument("--tls-key")
    parser.add_argument("--server-ca", type=Path)
    parser.add_argument("--allow-insecure-http", action="store_true")
    args = parser.parse_args(argv)
    if args.network_mode is not None and args.action != "network":
        parser.error("A network mode is only valid with the network action")
    if args.action in ("network", "pair-device"):
        try:
            if args.action == "network":
                network_command(args.xedoc_home, args.network_mode)
            else:
                print(device_invitation(args.xedoc_home, args.server_ca)["invitation"])
                print(
                    "Restart Host GUI after changing network mode before pairing.",
                    file=sys.stderr,
                )
        except (OSError, ValueError, ssl.SSLError) as error:
            parser.error(str(error))
        return 0
    if args.action == "serve":
        from .runtime import configure_runtime

        configure_runtime(args.xedoc_home, service="host-gui")
    if args.action == "invite":
        try:
            config = HostGuiConfig.load(args.xedoc_home)
            if not config.origin.startswith("https://"):
                raise ValueError("Configure HTTPS before inviting another host")
            names = input(
                "Exact DNS names/IPs for the new host (comma separated): "
            ).strip()
            invitation = HostCA(args.xedoc_home).invite(config.origin, names)
            print(
                "Paste this private, single-use invitation into the new host's setup within 10 minutes:"
            )
            print(invitation)
        except (OSError, ValueError) as error:
            parser.error(str(error))
        return 0
    if args.action == "setup":
        previous_config = HostGuiConfig.load(args.xedoc_home)
        remote_access = input(
            "Enable remote access over HTTPS on your private network? [y/N]: "
        ).strip()
        try:
            if remote_access.casefold() in ("y", "yes"):
                default_origin = f"https://{host_hostname()}:50000"
                origin = input(
                    f"HTTPS origin clients will visit [{default_origin}]: "
                ).strip() or default_origin
                origin_parts = urlsplit(origin)
                if (
                    origin_parts.scheme != "https"
                    or not origin_parts.hostname
                    or origin_parts.path
                    or origin_parts.query
                    or origin_parts.fragment
                    or origin_parts.username
                    or origin_parts.password
                ):
                    raise ValueError(
                        "Remote Host GUI origins must be an exact HTTPS origin."
                    )
                hostname = origin_parts.hostname.lower()
                authority = f"[{hostname}]" if ":" in hostname else hostname
                port = origin_parts.port or 443
                origin = f"https://{authority}"
                if port != 443:
                    origin = f"{origin}:{port}"
                default_listener = "::" if ":" in hostname else "0.0.0.0"
                listen_address = (
                    input(
                        "Listener address "
                        f"[{default_listener}; use :: for IPv6-only networks]: "
                    ).strip()
                    or default_listener
                )
                use_existing_certificate = input(
                    "Use an existing TLS certificate/key instead of generating a "
                    "private CA and server certificate? [y/N]: "
                ).strip()
                if use_existing_certificate.casefold() in ("y", "yes"):
                    cert = Path(input("TLS certificate chain PEM path: ").strip())
                    key = Path(input("TLS private key PEM path: ").strip())
                    tls_cert = cert.expanduser().resolve()
                    tls_key = key.expanduser().resolve()
                    ca_cert = None
                else:
                    ca_directory = args.xedoc_home / "host-gui"
                    ca_key_path = ca_directory / "ca-key.pem"
                    ca_cert_path = ca_directory / "ca-cert.pem"
                    if ca_cert_path.exists() and not ca_key_path.exists():
                        tls_cert, tls_key, ca_cert = HostCA(
                            args.xedoc_home
                        ).existing_server_identity(hostname)
                    elif ca_key_path.exists() or ca_cert_path.exists():
                        tls_cert, tls_key, ca_cert = (
                            HostGuiConfig.generate_tls_material(
                                args.xedoc_home, hostname
                            )
                        )
                    else:
                        lan_discovery = discovery_enabled(args.xedoc_home)
                        print(
                            "Searching the local network for an IPv4-reachable coordinator CA..."
                            if lan_discovery else "Local network discovery is disabled.",
                            flush=True,
                        )
                        try:
                            candidates = discover_shared_cas(
                                current_origin=origin,
                                local_hostnames=(socket.gethostname(),),
                            ) if lan_discovery else ()
                        except OSError as error:
                            print(f"CA discovery failed: {error}", flush=True)
                            candidates = ()
                        candidate = None
                        manual_joined = False
                        if candidates:
                            for index, item in enumerate(candidates, start=1):
                                print(
                                    f"{index}. {item.hostname} — {item.origin} — "
                                    f"SHA-256 {item.fingerprint}",
                                    flush=True,
                                )
                            if len(candidates) == 1:
                                candidate = candidates[0]
                            else:
                                choice = input(
                                    "Coordinator number, or 0 to create a local CA: "
                                ).strip()
                                if choice.isdigit() and 1 <= int(choice) <= len(
                                    candidates
                                ):
                                    candidate = candidates[int(choice) - 1]
                            if candidate is not None:
                                print(
                                    "This CA will sign this host's HTTPS certificate. "
                                    "Only continue if you recognize and trust this coordinator.",
                                    flush=True,
                                )
                                use_shared_ca = input(
                                    f"Use the shared CA from {candidate.hostname}? [y/N]: "
                                ).strip()
                                if use_shared_ca.casefold() not in ("y", "yes"):
                                    candidate = None
                        else:
                            invitation = getpass.getpass(
                                "No IPv4-reachable coordinator CA found. Paste a manual invitation, "
                                "or press Enter to create a local CA: "
                            ).strip()
                            if invitation:
                                names = (
                                    input(
                                        f"Certificate names approved by the coordinator [{hostname}]: "
                                    ).strip()
                                    or hostname
                                )
                                if hostname not in {
                                    str(name.value) for name in approved_names(names)
                                }:
                                    raise ValueError(
                                        "Certificate names must include the HTTPS origin hostname"
                                    )
                                tls_cert, tls_key, ca_cert = join_authority(
                                    args.xedoc_home, invitation, names
                                )
                                manual_joined = True
                        if candidate is not None:
                            tls_cert, tls_key, ca_cert = join_discovered_authority(
                                args.xedoc_home,
                                candidate.origin,
                                candidate.server_address,
                                candidate.fingerprint,
                                candidate.challenge,
                                candidate.client_address,
                                hostname,
                            )
                        elif not manual_joined:
                            tls_cert, tls_key, ca_cert = (
                                HostGuiConfig.generate_tls_material(
                                    args.xedoc_home, hostname
                                )
                            )
                config = HostGuiConfig(
                    listen_address,
                    port,
                    origin,
                    tls_cert,
                    tls_key,
                    previous_config.tls_client_ca,
                    previous_config.instant_chat_directory,
                    previous_config.network_mode,
                )
                config.create_tls_context()
            else:
                config = replace(
                    HostGuiConfig.local_only(),
                    instant_chat_directory=previous_config.instant_chat_directory,
                )
            config.save(args.xedoc_home)
        except (OSError, ValueError, ssl.SSLError) as error:
            parser.error(str(error))

        print(f"Host GUI configured for {config.origin}.")
        if remote_access.casefold() in ("y", "yes"):
            print("Pair each device from Pair Device on this host, or run "
                  "`xedoc-remote-agentd host-gui pair-device`. No user login is required.")
        return 0
    origin = urlsplit(args.origin or "")
    if (
        origin.scheme not in ("http", "https")
        or not origin.netloc
        or origin.path
        or origin.query
        or origin.fragment
        or origin.username
    ):
        parser.error(
            "--origin must be the exact browser origin, e.g. https://hostname:50000"
        )
    if origin.scheme == "https" and not (args.tls_cert and args.tls_key):
        parser.error("HTTPS requires --tls-cert and --tls-key")
    if origin.scheme == "http" and not args.allow_insecure_http:
        parser.error(
            "Use TLS, or explicitly opt into plaintext credentials with --allow-insecure-http"
        )
    if origin.scheme == "http" and (args.tls_cert or args.tls_key):
        parser.error("TLS certificates require an HTTPS origin")
    saved = HostGuiConfig.load(args.xedoc_home)
    if saved.tls_client_ca is not None and origin.scheme != "https":
        parser.error("Paired device access requires HTTPS")
    tls_config = HostGuiConfig(
        args.listen, args.port, args.origin,
        Path(args.tls_cert) if args.tls_cert else None,
        Path(args.tls_key) if args.tls_key else None,
        saved.tls_client_ca,
        saved.instant_chat_directory,
        saved.network_mode,
    )
    with HostServer(
        (args.listen, args.port), args.origin, args.xedoc_home, tls_config=tls_config
    ) as server:
        print(f"Host GUI: {args.origin}", flush=True)
        try:
            server.serve_forever()
        except KeyboardInterrupt:
            pass
        finally:
            server.workspaces.close()
    return 0
