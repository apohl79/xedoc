"""Install and supervise the outbound, transport-authenticated bridge connector."""

from datetime import datetime, timezone
import hashlib
from http.client import HTTPConnection, HTTPException
from http.cookies import SimpleCookie
import json
import os
from pathlib import Path
import platform
import plistlib
import shutil
import stat
import subprocess
import time
from types import SimpleNamespace
from urllib.parse import urlsplit

from cryptography import x509
from cryptography.exceptions import InvalidSignature
from cryptography.hazmat.primitives import serialization
from cryptography.x509.oid import ExtendedKeyUsageOID

from .bridge_settings import bridge_enabled, bridge_lock
from .bridge_ssh import load_connector, validate_ssh
from .host_bridge_setup import _addresses, _port_state, bridge_setup, check_bridge_route
from .host_gui_config import _write_file


def _xedoc_binary(home):
    binary = home / "packages" / "standalone" / "current" / "bin" / "xedoc"
    executable = str(binary) if binary.is_file() else shutil.which("xedoc")
    if executable is None or not os.access(executable, os.X_OK):
        raise ValueError("Xedoc executable is unavailable; install/update Xedoc first")
    return Path(executable).absolute()


def _private_directory(path):
    path.mkdir(mode=0o700, parents=True, exist_ok=True)
    info = path.lstat()
    if (
        not stat.S_ISDIR(info.st_mode)
        or info.st_uid != os.getuid()
        or info.st_mode & 0o077
    ):
        raise ValueError(f"Bridge directory must be owner-private: {path}")


def _credentials(home, ca_path, cert_path, key_path):
    directory = home / "bridge" / "transport"
    sources = (
        ca_path or directory / "bridge-ca.crt",
        cert_path or directory / "host.crt",
        key_path or directory / "host.key",
    )
    material = []
    for source in sources:
        source = Path(source).expanduser()
        if not source.is_file() or source.stat().st_size > 64 * 1024:
            raise ValueError(
                f"Missing or oversized transport credential: {source}. "
                "Supply --transport-ca, --transport-cert and --transport-key from "
                "the trusted bridge owner; never copy the transport CA private key."
            )
        material.append(source.read_bytes())
    ca_pem, cert_pem, key_pem = material
    try:
        if b"PRIVATE KEY" in ca_pem or b"PRIVATE KEY" in cert_pem:
            raise ValueError("Certificate files must not contain private keys")
        ca = x509.load_pem_x509_certificate(ca_pem)
        certificate = x509.load_pem_x509_certificate(cert_pem)
        key = serialization.load_pem_private_key(key_pem, password=None)
        certificate.verify_directly_issued_by(ca)
        now = datetime.now(timezone.utc)
        if (
            not ca.extensions.get_extension_for_class(x509.BasicConstraints).value.ca
            or certificate.extensions.get_extension_for_class(
                x509.BasicConstraints
            ).value.ca
            or ExtendedKeyUsageOID.CLIENT_AUTH
            not in certificate.extensions.get_extension_for_class(
                x509.ExtendedKeyUsage
            ).value
            or any(
                not item.not_valid_before_utc <= now < item.not_valid_after_utc
                for item in (ca, certificate)
            )
            or key.public_key().public_bytes(
                serialization.Encoding.DER,
                serialization.PublicFormat.SubjectPublicKeyInfo,
            )
            != certificate.public_key().public_bytes(
                serialization.Encoding.DER,
                serialization.PublicFormat.SubjectPublicKeyInfo,
            )
        ):
            raise ValueError("Invalid transport identity")
    except (ValueError, TypeError, InvalidSignature, x509.ExtensionNotFound) as error:
        raise ValueError(
            "Transport credentials are invalid, expired, or mismatched; obtain a "
            "valid client certificate/key and public transport CA from the bridge owner."
        ) from error
    return material


def _run(arguments):
    try:
        result = subprocess.run(
            arguments, capture_output=True, text=True, timeout=30, check=False
        )
    except (OSError, subprocess.TimeoutExpired) as error:
        raise ValueError(
            f"Could not run {Path(arguments[0]).name}; check its installation/service manager"
        ) from error
    if result.returncode:
        raise ValueError(
            f"{Path(arguments[0]).name} {arguments[1]} failed: {result.stderr.strip()[:512]}"
        )
    return result.stdout.strip()


def _service(home):
    suffix = hashlib.sha256(os.fsencode(home)).hexdigest()[:12]
    label = f"com.xedoc.bridge-connector-{suffix}"
    if platform.system() == "Darwin" and shutil.which("launchctl"):
        for domain in (f"gui/{os.getuid()}", f"user/{os.getuid()}"):
            result = subprocess.run(
                ["launchctl", "print", domain],
                capture_output=True,
                timeout=15,
                check=False,
            )
            if result.returncode == 0:
                return label, domain
        raise ValueError(
            "No launchd user domain is available; sign in locally and rerun setup"
        )
    if platform.system() == "Linux" and shutil.which("systemctl"):
        _run(["systemctl", "--user", "show-environment"])
        return label, "systemd"
    raise ValueError(
        "Bridge setup requires macOS launchctl or a running Linux systemd user session; "
        "no nonpersistent connector was started."
    )


def _reload_listener(home, config, expected):
    if _port_state(_addresses("127.0.0.1"), config.port, expected) == "ready":
        return
    try:
        path = home / "host-gui" / "local.json"
        info = path.lstat()
        if (
            not stat.S_ISREG(info.st_mode)
            or info.st_uid != os.getuid()
            or info.st_mode & 0o077
            or info.st_size > 4096
        ):
            raise ValueError("Local Host GUI descriptor must be owner-private")
        local = json.loads(path.read_text())
        origin, token = local["origin"], local["token"]
        parsed = urlsplit(origin)
        if (
            parsed.scheme != "http"
            or parsed.hostname != "127.0.0.1"
            or not parsed.port
            or parsed.netloc != f"127.0.0.1:{parsed.port}"
            or parsed.path
            or parsed.query
            or parsed.fragment
            or not isinstance(token, str)
            or not 32 <= len(token) <= 256
            or not token.isascii()
            or any(char.isspace() for char in token)
        ):
            raise ValueError("Invalid local Host GUI descriptor")
        connection = HTTPConnection("127.0.0.1", parsed.port, timeout=10)
        try:
            connection.request("GET", "/", headers={"Authorization": f"Bearer {token}"})
            response = connection.getresponse()
            cookie = SimpleCookie(response.getheader("Set-Cookie", ""))
            response.read(64 * 1024)
            if response.status != 200 or "xedoc_host" not in cookie:
                raise ValueError("Local Host GUI authentication failed")
            connection.request(
                "POST",
                "/api/device/bridge-reload",
                b"{}",
                {
                    "Cookie": f"xedoc_host={cookie['xedoc_host'].value}",
                    "Origin": origin,
                    "Content-Type": "application/json",
                },
            )
            response = connection.getresponse()
            result = json.loads(response.read(4096))
            if response.status != 200 or result != {
                "enabled": True,
                "origin": config.origin,
            }:
                raise ValueError("Local Host GUI could not reload the bridge")
        finally:
            connection.close()
    except (OSError, ValueError, KeyError, TypeError, HTTPException) as error:
        raise ValueError(
            "The bridge listener is not active. Start/update this host's Host GUI "
            "to a version supporting bridge setup, then rerun device-pairing setup. "
            "Direct access was not restarted."
        ) from error
    if _port_state(_addresses("127.0.0.1"), config.port, expected) != "ready":
        raise ValueError(
            "Host GUI reloaded, but its bridge listener certificate did not match"
        )


def _start_service(service, binary, config, directory):
    label, domain = service
    if domain == "systemd":
        path = Path.home() / ".config" / "systemd" / "user" / f"{label}.service"
        path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        command = " ".join(
            json.dumps(str(item), ensure_ascii=False)
            .replace("%", "%%")
            .replace("$", "$$")
            for item in (binary, "app-server", "--bridge-connector", config)
        )
        _write_file(
            path,
            (
                "[Unit]\nDescription=Xedoc bridge connector\n"
                f"[Service]\nExecStart={command}\nRestart=always\nRestartSec=5\n"
                "[Install]\nWantedBy=default.target\n"
            ).encode(),
        )
        _run(["systemctl", "--user", "daemon-reload"])
        _run(["systemctl", "--user", "enable", f"{label}.service"])
        _run(["systemctl", "--user", "restart", f"{label}.service"])
    else:
        path = Path.home() / "Library" / "LaunchAgents" / f"{label}.plist"
        path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        _write_file(
            path,
            plistlib.dumps(
                {
                    "Label": label,
                    "ProgramArguments": [
                        str(binary), "app-server", "--bridge-connector", str(config)
                    ],
                    "RunAtLoad": True,
                    "KeepAlive": True,
                    "ThrottleInterval": 10,
                    "StandardOutPath": str(directory / "connector.log"),
                    "StandardErrorPath": str(directory / "connector.log"),
                }
            ),
        )
        subprocess.run(
            ["launchctl", "bootout", f"{domain}/{label}"],
            capture_output=True,
            timeout=15,
            check=False,
        )
        _run(["launchctl", "enable", f"{domain}/{label}"])
        _run(["launchctl", "bootstrap", domain, str(path)])


def _owns_service(home, service):
    from .host_bridge_service import _definitions

    _, domain = service
    definitions = _definitions(home)
    for label, _, _, _ in definitions:
        arguments = (
            ["systemctl", "--user", "is-active", "--quiet", f"{label}.service"]
            if domain == "systemd"
            else ["launchctl", "print", f"{domain}/{label}"]
        )
        result = subprocess.run(
            arguments, capture_output=True, text=True, timeout=15, check=False
        )
        if result.returncode == 0 and (
            domain == "systemd"
            or any(line.strip() == "state = running" for line in result.stdout.splitlines())
        ):
            return True
    return False


def setup_connector(
    home, origin=None, ca_path=None, cert_path=None, key_path=None, *,
    ssh_destination=None, ssh_proxy_port=None, disable_ssh_workaround=False,
    ssh_agent_socket=None, ssh_known_hosts=None, ssh_port=None,
):
    from .host_bridge_service import (
        _definitions, remove_legacy_connector, stop_connector, stop_legacy_connector,
    )
    from .host_device_pairing import HostDevicePairing, _bridge_config
    from .host_gui_bridge import load_bridge_config

    home = home.expanduser().resolve()
    ssh_options = (ssh_proxy_port, ssh_agent_socket, ssh_known_hosts, ssh_port)
    if disable_ssh_workaround and (
        ssh_destination is not None or any(option is not None for option in ssh_options)
    ):
        raise ValueError("--disable-ssh-workaround cannot be combined with SSH options")
    if ssh_destination is None and any(option is not None for option in ssh_options):
        raise ValueError("SSH options require --ssh-destination")
    installed_ssh = load_connector(home).get("ssh")
    ssh = None if disable_ssh_workaround else installed_ssh
    if ssh_destination is not None:
        agent = ssh_agent_socket if ssh_agent_socket is not None else os.environ.get("SSH_AUTH_SOCK")
        if not agent:
            raise ValueError(
                "Set --ssh-agent-socket or SSH_AUTH_SOCK for agent-only SSH authentication; "
                "no private key is copied and OpenSSH configuration is not read"
            )
        ssh = validate_ssh({
            "destination": ssh_destination,
            "proxy_port": ssh_proxy_port if ssh_proxy_port is not None else 17443,
            "agent_socket": str(Path(agent).expanduser().resolve()),
            "known_hosts": str(
                Path(ssh_known_hosts if ssh_known_hosts is not None else Path.home() / ".ssh" / "known_hosts")
                .expanduser().resolve()
            ),
            "port": ssh_port if ssh_port is not None else 22,
        })
    if not bridge_enabled(home):
        stop_legacy_connector(home)
        return {"status": "disabled", "origin": None, "service": None}
    credentials = _credentials(home, ca_path, cert_path, key_path)
    service = _service(home)
    existing = load_bridge_config(home)
    directory = home / "bridge" / "connector"
    transport = home / "bridge" / "transport"
    if existing is not None and origin in (None, existing.origin):
        route = SimpleNamespace(
            origin=existing.origin, tls_certificate=existing.tls_cert.read_bytes()
        )
        if check_bridge_route(route, home=home) == "ready":
            installed = tuple(
                (transport / name).read_bytes()
                if (transport / name).is_file()
                else None
                for name in ("bridge-ca.crt", "host.crt", "host.key")
            )
            if installed != tuple(credentials) and not _owns_service(home, service):
                raise ValueError(
                    "The bridge route is already active through another connector. "
                    "Transport credentials were not changed; update that connector "
                    "using its owner-managed setup."
                )
    if origin is None and existing is None:
        origin = bridge_setup(None, home=home)["suggestedOrigin"]
        if origin is None:
            raise ValueError(
                "No unused sendnix bridge port found; configure --bridge-origin explicitly"
            )
    _private_directory(directory)
    _private_directory(transport)
    binary = _xedoc_binary(home)
    definitions = _definitions(home)
    pairing = HostDevicePairing(home)
    config = _bridge_config(home, pairing, origin)
    public = urlsplit(config.origin)
    values = {
        "relay_host": public.hostname,
        "remote_port": config.port,
        "local_port": config.port,
        "ca_file": str(transport / "bridge-ca.crt"),
        "cert_file": str(transport / "host.crt"),
        "key_file": str(transport / "host.key"),
    }
    if ssh is not None:
        values["ssh"] = ssh
    content = json.dumps(values, indent=2).encode()
    pairing._authority()
    config.create_tls_context()
    config.save(home / "bridge")
    leaf = config.tls_cert.read_bytes()
    expected = x509.load_pem_x509_certificate(leaf).public_bytes(
        serialization.Encoding.DER
    )
    _reload_listener(home, config, expected)
    config_path = directory / "connector.json"
    with bridge_lock(home):
        if not bridge_enabled(home):
            raise ValueError("Bridge access was disabled during setup; connector not started")
        stop_connector(home)
        for name, credential in zip(("bridge-ca.crt", "host.crt", "host.key"), credentials):
            _write_file(transport / name, credential)
        _write_file(config_path, content)
        _start_service(service, binary, config_path, directory)
        remove_legacy_connector(home, definitions)
    route = SimpleNamespace(origin=config.origin, tls_certificate=leaf)
    deadline = time.monotonic() + 20
    while True:
        state = check_bridge_route(route, home=home)
        if state == "ready":
            return {"status": "ready", "origin": config.origin, "service": service[0]}
        if time.monotonic() >= deadline:
            raise ValueError(
                f"Connector service installed, but the public bridge route is {state}. "
                "Check relay HTTPS 443, port allocation and connector logs; rerun setup."
            )
        time.sleep(1)
