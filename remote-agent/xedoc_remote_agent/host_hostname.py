"""Qualified system hostname for host discovery."""

import socket
import subprocess
import sys


def host_hostname() -> str:
    hostname = socket.gethostname().rstrip(".")
    if "." in hostname:
        return hostname
    try:
        qualified_hostname = socket.getfqdn(hostname).rstrip(".")
        if "." in qualified_hostname:
            return qualified_hostname
    except OSError:
        pass
    if sys.platform == "darwin":
        try:
            result = subprocess.run(
                ["/usr/sbin/scutil", "--get", "LocalHostName"],
                check=True,
                capture_output=True,
                text=True,
                timeout=2,
            )
            local_hostname = result.stdout.strip().rstrip(".")
            if local_hostname:
                return f"{local_hostname}.local"
        except (OSError, subprocess.SubprocessError, UnicodeError):
            pass
        return f"{hostname}.local"
    return hostname
