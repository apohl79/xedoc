"""Control already-installed, host-owned bridge connector user services."""

import hashlib
import json
import os
from pathlib import Path
import platform
import plistlib
import shutil
import stat
import subprocess
from xml.parsers.expat import ExpatError


def _run(arguments, *, absent=()):
    try:
        result = subprocess.run(
            arguments, capture_output=True, text=True, timeout=30, check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as error:
        raise ValueError("Bridge connector service manager is unavailable") from error
    if result.returncode:
        message = result.stderr.strip()
        if any(value in message.lower() for value in absent):
            return False
        raise ValueError(
            f"Bridge connector {arguments[0]} {arguments[1]} failed: {message[:512]}"
        )
    return True


def _definitions(home):
    from .host_bridge_connector import _xedoc_binary

    system = platform.system()
    suffix = hashlib.sha256(os.fsencode(home)).hexdigest()[:12]
    label = f"com.xedoc.bridge-connector-{suffix}"
    directory = home / "bridge" / "connector"
    candidates = {
        label: [
            [str(directory / "frpc-0.72.0"), "-c", str(directory / "frpc.toml")]
        ]
    }
    try:
        binary = _xedoc_binary(home)
    except ValueError:
        pass
    else:
        candidates[label].insert(0, [
            str(binary), "app-server", "--bridge-connector",
            str(directory / "connector.json"),
        ])
    if system == "Darwin":
        candidates["org.e47.xedoc.bridge"] = [[
            str(home / "bridge" / "bin" / "frpc"), "-c",
            str(home / "bridge" / "frpc.toml"),
        ]]
        base = Path.home() / "Library" / "LaunchAgents"
    elif system == "Linux":
        base = Path.home() / ".config" / "systemd" / "user"
    else:
        return []
    definitions = []
    for label, commands in candidates.items():
        path = base / f"{label}{'.plist' if system == 'Darwin' else '.service'}"
        try:
            info = path.lstat()
        except FileNotFoundError:
            continue
        if (
            not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid()
            or info.st_mode & 0o077 or info.st_size > 64 * 1024
        ):
            raise ValueError(f"Bridge service definition is not owner-private: {path}")
        try:
            if system == "Darwin":
                value = plistlib.loads(path.read_bytes())
                arguments = value.get("ProgramArguments") if isinstance(value, dict) else None
                if (
                    label == "org.e47.xedoc.bridge"
                    and isinstance(arguments, list) and len(arguments) == 3
                    and all(isinstance(argument, str) for argument in arguments)
                ):
                    legacy_home = Path(arguments[2]).parent.parent
                    if (
                        legacy_home.is_absolute() and legacy_home.resolve() != home
                        and value.get("Label") == label
                        and value.get("Program", arguments[0]) == arguments[0]
                        and arguments == [
                            str(legacy_home / "bridge" / "bin" / "frpc"),
                            "-c", str(legacy_home / "bridge" / "frpc.toml"),
                        ]
                    ):
                        continue
                command = next((item for item in commands if arguments == item), None)
                matches = (
                    command is not None
                    and value.get("Label") == label
                    and value.get("Program", command[0]) == command[0]
                )
            else:
                content = path.read_text()
                command = None
                for arguments in commands:
                    encoded = " ".join(
                        json.dumps(item, ensure_ascii=False)
                        .replace("%", "%%").replace("$", "$$")
                        for item in arguments
                    )
                    if content == (
                        "[Unit]\nDescription=Xedoc bridge connector\n"
                        f"[Service]\nExecStart={encoded}\nRestart=always\nRestartSec=5\n"
                        "[Install]\nWantedBy=default.target\n"
                    ):
                        command = arguments
                        break
                matches = command is not None
        except (OSError, ValueError, plistlib.InvalidFileException, ExpatError) as error:
            raise ValueError(f"Could not validate bridge service definition: {path}") from error
        if not matches:
            raise ValueError(f"Refusing to control a different bridge service: {path}")
        definitions.append((label, Path(command[0]), Path(command[-1]), path))
    return definitions


def remove_legacy_connector(home, stopped_definitions):
    """Remove only known frpc artifacts after their validated services were stopped."""
    directory = home / "bridge" / "connector"
    legacy_definitions = {
        definition for _, _, config, definition in _definitions(home)
        if config.name == "frpc.toml"
    }
    artifacts = []
    for label, binary, config, definition in stopped_definitions:
        if config.name != "frpc.toml":
            continue
        artifacts.extend((binary, config))
        if definition in legacy_definitions:
            artifacts.append(definition)
        if label != "org.e47.xedoc.bridge":
            artifacts.extend(directory / name for name in (
                "frpc.pending.toml",
                "frp_0.72.0_darwin_amd64.tar.gz",
                "frp_0.72.0_darwin_arm64.tar.gz",
                "frp_0.72.0_linux_amd64.tar.gz",
                "frp_0.72.0_linux_arm64.tar.gz",
            ))
    for path in artifacts:
        if path.parent.resolve() != path.parent.absolute():
            continue
        try:
            info = path.lstat()
        except FileNotFoundError:
            continue
        if stat.S_ISREG(info.st_mode) and info.st_uid == os.getuid():
            path.unlink()


def _launchd_domains():
    if not shutil.which("launchctl"):
        raise ValueError("Bridge connector control requires launchctl")
    domains = [
        domain for domain in (f"gui/{os.getuid()}", f"user/{os.getuid()}")
        if _run(["launchctl", "print", domain], absent=("could not find domain",))
    ]
    if not domains:
        raise ValueError("No launchd user domain is available for the bridge connector")
    return domains


def _stop_launchd(definitions, domains):
    for label, _, _, _ in definitions:
        for domain in domains:
            target = f"{domain}/{label}"
            _run(["launchctl", "disable", target])
            if _run(
                ["launchctl", "print", target],
                absent=("could not find service", "could not find domain"),
            ):
                _run(
                    ["launchctl", "bootout", target],
                    absent=("could not find service", "no such process"),
                )


def _systemd_ready():
    if not shutil.which("systemctl"):
        raise ValueError("Bridge connector control requires a systemd user session")
    _run(["systemctl", "--user", "show-environment"])


def connector_installed(home: Path) -> bool:
    """Whether an owned connector can be resumed without running setup."""
    try:
        definitions = _definitions(home.expanduser().resolve())
    except (OSError, ValueError):
        return False
    return bool(definitions) and definitions[0][2].name == "connector.json" and all((
        definitions[0][1].is_file(),
        os.access(definitions[0][1], os.X_OK),
        definitions[0][2].is_file(),
    ))


def stop_connector(home: Path) -> None:
    """Persistently stop this home's installed connector without removing its setup."""
    home = home.expanduser().resolve()
    _stop_definitions(_definitions(home))


def stop_legacy_connector(home: Path) -> None:
    """Remove owned frpc services without enabling a disabled bridge."""
    definitions = [
        definition for definition in _definitions(home)
        if definition[2].name == "frpc.toml"
    ]
    _stop_definitions(definitions)
    remove_legacy_connector(home, definitions)


def _stop_definitions(definitions):
    if not definitions:
        return
    if platform.system() == "Darwin":
        _stop_launchd(definitions, _launchd_domains())
    else:
        _systemd_ready()
        for label, _, _, _ in definitions:
            _run(["systemctl", "--user", "disable", "--now", f"{label}.service"])


def start_existing_connector(home: Path) -> None:
    """Resume one owned connector, without installing or provisioning anything."""
    home = home.expanduser().resolve()
    definitions = _definitions(home)
    if not definitions:
        raise ValueError(
            "No owned bridge connector is installed. Run device-pairing setup locally first."
        )
    label, binary, config, path = definitions[0]
    if config.name != "connector.json":
        raise ValueError("The legacy bridge connector must be migrated; rerun setup locally")
    if not binary.is_file() or not os.access(binary, os.X_OK) or not config.is_file():
        raise ValueError("The installed bridge connector is incomplete; rerun setup locally")
    if platform.system() == "Darwin":
        domains = _launchd_domains()
        _stop_launchd(definitions[1:], domains)
        domain = domains[0]
        for other in domains[1:]:
            _stop_launchd([definitions[0]], [other])
        target = f"{domain}/{label}"
        _run(["launchctl", "enable", target])
        if _run(["launchctl", "print", target], absent=("could not find service",)):
            _run(["launchctl", "kickstart", "-k", target])
        else:
            _run(["launchctl", "bootstrap", domain, str(path)])
    else:
        _systemd_ready()
        _run(["systemctl", "--user", "daemon-reload"])
        _run(["systemctl", "--user", "enable", f"{label}.service"])
        _run(["systemctl", "--user", "restart", f"{label}.service"])
