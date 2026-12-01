"""Host-owned bridge policy, independent of discovery and saved pairing trust."""

from contextlib import contextmanager
import json
import os
from pathlib import Path

from .host_gui_config import _write_file


def bridge_enabled(home: Path) -> bool:
    try:
        with (home / "remote-agent" / "bridge.json").open("rb") as stream:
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
        # Existing configured bridges retain their behavior until explicitly disabled.
        return True
    except (OSError, ValueError):
        return False


def save_bridge(home: Path, enabled: bool) -> None:
    directory = home / "remote-agent"
    directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    _write_file(directory / "bridge.json", json.dumps({"enabled": enabled}).encode())


@contextmanager
def bridge_lock(home: Path):
    directory = home / "remote-agent"
    directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    with (directory / "bridge.lock").open("a+b") as lock:
        if os.name == "nt":
            import msvcrt

            if lock.tell() == 0:
                lock.write(b"\0")
                lock.flush()
            lock.seek(0)
            msvcrt.locking(lock.fileno(), msvcrt.LK_LOCK, 1)
        else:
            import fcntl

            fcntl.flock(lock, fcntl.LOCK_EX)
        try:
            yield
        finally:
            if os.name == "nt":
                lock.seek(0)
                msvcrt.locking(lock.fileno(), msvcrt.LK_UNLCK, 1)
            else:
                fcntl.flock(lock, fcntl.LOCK_UN)
