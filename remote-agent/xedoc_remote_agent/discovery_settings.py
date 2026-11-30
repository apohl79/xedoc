"""Host-wide policy for ambient LAN discovery, independent of paired routes."""

import json
import os
from pathlib import Path
import tempfile


def discovery_enabled(home: Path) -> bool:
    try:
        with (home / "remote-agent" / "discovery.json").open("rb") as stream:
            content = stream.read(1025)
        if len(content) > 1024:
            return False
        value = json.loads(content)
        return (
            isinstance(value, dict)
            and set(value) == {"enabled"}
            and value["enabled"] is True
        )
    except FileNotFoundError:
        return True
    except (OSError, ValueError):
        return False


def save_discovery(home: Path, enabled: bool) -> None:
    directory = home / "remote-agent"
    directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    descriptor, temporary = tempfile.mkstemp(dir=directory)
    try:
        with os.fdopen(descriptor, "w") as stream:
            json.dump({"enabled": enabled}, stream)
        os.replace(temporary, directory / "discovery.json")
    finally:
        if os.path.exists(temporary):
            os.unlink(temporary)
