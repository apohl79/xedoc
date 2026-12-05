"""Use the connector-owned SOCKS tunnel without changing HTTPS identities."""

import json
import os
from pathlib import Path
import socket
import stat
import time


def validate_ssh(value):
    if value is None:
        return None
    if not isinstance(value, dict) or set(value) != {
        "destination", "proxy_port", "agent_socket", "known_hosts", "port"
    }:
        raise ValueError("Bridge SSH requires destination, proxy_port, agent_socket, known_hosts and port")
    destination, proxy = value["destination"], value["proxy_port"]
    if not isinstance(destination, str) or destination.count("@") != 1:
        raise ValueError("Bridge SSH requires an explicit user@hostname, not an OpenSSH alias")
    username, host = destination.split("@")
    if (
        not destination.isascii()
        or not 1 <= len(username) <= 64
        or username.startswith("-")
        or any(not (char.isalnum() or char in "._-") for char in username)
        or not 1 <= len(host) <= 253
        or any(
            not 1 <= len(label) <= 63 or label.startswith("-") or label.endswith("-")
            or any(not (char.isalnum() or char == "-") for char in label)
            for label in host.split(".")
        )
        or type(proxy) is not int
        or not 1024 <= proxy <= 65535
        or 50001 <= proxy <= 50010
        or type(value["port"]) is not int
        or not 1 <= value["port"] <= 65535
        or os.name == "nt"
    ):
        raise ValueError("Bridge SSH requires user@hostname, SSH port 1–65535 and a non-bridge proxy port >=1024 on macOS/Linux")
    for field in ("agent_socket", "known_hosts"):
        path = value[field]
        if (
            not isinstance(path, str) or "\0" in path or len(path.encode()) > 16_384
            or not Path(path).is_absolute()
        ):
            raise ValueError(f"Bridge SSH {field} must be a bounded absolute path")
    return dict(value)


def load_connector(home):
    if home is None:
        return {}
    path = Path(home) / "bridge" / "connector" / "connector.json"
    try:
        descriptor = os.open(
            path, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
        )
    except FileNotFoundError:
        return {}
    with os.fdopen(descriptor, "rb") as stream:
        info = os.fstat(stream.fileno())
        if (
            not stat.S_ISREG(info.st_mode) or info.st_size > 64 * 1024
            or (os.name != "nt" and (info.st_uid != os.getuid() or info.st_mode & 0o077))
        ):
            raise ValueError("Bridge connector configuration must be bounded and owner-private")
        content = stream.read(64 * 1024 + 1)
    if len(content) > 64 * 1024:
        raise ValueError("Bridge connector configuration exceeds 64 KiB")
    value = json.loads(content)
    if not isinstance(value, dict):
        raise ValueError("Bridge connector configuration must be an object")
    ssh = validate_ssh(value.get("ssh"))
    host = value.get("relay_host")
    if ssh is not None and (
        not isinstance(host, str) or not 1 <= len(host) <= 253 or not host.isascii()
        or any(not (char.isalnum() or char in "._-") for char in host)
    ):
        raise ValueError("Bridge SSH requires a relay hostname")
    return value


def proxy_port(home, host, port):
    if port != 443 and not 50001 <= port <= 50010:
        return None
    try:
        value = load_connector(home)
    except ValueError as error:
        raise OSError("Invalid bridge SSH configuration") from error
    ssh = value.get("ssh")
    if ssh is not None and host.lower() == value["relay_host"].lower():
        return ssh["proxy_port"]
    return None


def create_connection(host, port, timeout, *, proxy_port=None):
    if proxy_port is None:
        return socket.create_connection((host, port), timeout)
    deadline = time.monotonic() + timeout
    try:
        connection = socket.create_connection(("127.0.0.1", proxy_port), timeout)
    except OSError as error:
        raise OSError("Bridge SSH SOCKS proxy is unavailable") from error

    def remaining():
        value = deadline - time.monotonic()
        if value <= 0:
            raise TimeoutError("Bridge SSH SOCKS handshake timed out")
        return value

    def receive(length):
        data = bytearray()
        while len(data) < length:
            connection.settimeout(remaining())
            chunk = connection.recv(length - len(data))
            if not chunk:
                raise OSError("Bridge SSH SOCKS proxy closed the connection")
            data.extend(chunk)
        return data

    try:
        encoded = host.encode("ascii")
        if not 1 <= len(encoded) <= 253:
            raise OSError("Invalid bridge SSH relay hostname")
        connection.settimeout(remaining())
        connection.sendall(b"\x05\x01\x00")
        if receive(2) != b"\x05\x00":
            raise OSError("Bridge SSH SOCKS authentication failed")
        connection.settimeout(remaining())
        connection.sendall(b"\x05\x01\x00\x03" + bytes([len(encoded)]) + encoded + port.to_bytes(2, "big"))
        reply = receive(4)
        if reply[0] != 5 or reply[2] != 0:
            raise OSError("Invalid bridge SSH SOCKS reply")
        address_length = {1: 4, 4: 16}.get(reply[3])
        if reply[3] == 3:
            address_length = receive(1)[0]
        if not address_length:
            raise OSError("Invalid bridge SSH SOCKS address")
        receive(address_length + 2)
        if reply[1] == 5:
            raise ConnectionRefusedError("Bridge SSH relay port refused the connection")
        if reply[1] != 0:
            raise OSError("Bridge SSH SOCKS connection failed")
        connection.settimeout(timeout)
        return connection
    except BaseException:
        connection.close()
        raise
