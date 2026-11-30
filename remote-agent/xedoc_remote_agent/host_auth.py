"""Owner sessions behind the Host GUI's device and local-access gates."""

import hashlib
import json
from pathlib import Path
import secrets
import tempfile
import os
import threading
import time


class HostAuth:
    def __init__(self, home: Path) -> None:
        self.directory = home / "host-gui"
        self.path = self.directory / "users.json"
        self.session_path = self.directory / "sessions.json"
        self.lock = threading.RLock()
        self.sessions: dict[str, tuple[str, float]] = {}
        self.users = {}
        if self.path.exists():
            if self.path.stat().st_size > 1024 * 1024:
                raise ValueError("Account store exceeds size limit")
            self.users = json.loads(self.path.read_text())
        self.owner = next(
            (name for name, user in self.users.items() if user["role"] == "admin"),
            None,
        )
        if self.owner is None:
            self.owner = "local-owner"
            while self.owner in self.users:
                self.owner = f"local-owner-{secrets.token_hex(4)}"
            self._persist({
                **self.users,
                self.owner: {"role": "admin", "workspaces": []},
            })
        if self.session_path.exists():
            if self.session_path.stat().st_size > 128 * 1024:
                raise ValueError("Login store exceeds size limit")
            stored = json.loads(self.session_path.read_text())
            if stored.get("usersHash") == self._users_hash():
                now = time.time()
                self.sessions = {
                    key: (value[0], value[1])
                    for key, value in stored["sessions"].items()
                    if value[1] > now and value[0] in self.users
                }

    def _persist(self, users: dict) -> None:
        self.directory.mkdir(mode=0o700, parents=True, exist_ok=True)
        descriptor, temporary = tempfile.mkstemp(dir=self.directory)
        try:
            with os.fdopen(descriptor, "w") as stream:
                json.dump(users, stream)
                stream.flush()
                os.fsync(stream.fileno())
            os.replace(temporary, self.path)
        finally:
            if os.path.exists(temporary):
                os.unlink(temporary)
        self.users = users
        self.sessions.clear()
        self._persist_sessions()

    def _users_hash(self) -> str:
        return hashlib.sha256(
            json.dumps(self.users, sort_keys=True).encode()
        ).hexdigest()

    def _persist_sessions(self) -> None:
        self.directory.mkdir(mode=0o700, parents=True, exist_ok=True)
        descriptor, temporary = tempfile.mkstemp(dir=self.directory)
        try:
            with os.fdopen(descriptor, "w") as stream:
                json.dump(
                    {"usersHash": self._users_hash(), "sessions": self.sessions},
                    stream,
                )
                stream.flush()
                os.fsync(stream.fileno())
            os.replace(temporary, self.session_path)
        finally:
            if os.path.exists(temporary):
                os.unlink(temporary)

    def owner_session(self, token: str = "") -> str:
        with self.lock:
            try:
                if self.account(token)["username"] == self.owner:
                    return token
            except PermissionError:
                pass
            return self._create_session(self.owner)

    def _create_session(self, name: str) -> str:
        with self.lock:
            now = time.time()
            self.sessions = {
                key: value for key, value in self.sessions.items() if value[1] > now
            }
            if len(self.sessions) >= 256:
                self.sessions.pop(next(iter(self.sessions)))
            token = secrets.token_urlsafe(48)
            self.sessions[hashlib.sha256(token.encode()).hexdigest()] = (
                name,
                now + 7 * 24 * 3600,
            )
            self._persist_sessions()
            return token

    def account(self, token: str) -> dict:
        with self.lock:
            key = hashlib.sha256(token.encode()).hexdigest()
            name, deadline = self.sessions.get(key, ("", 0))
            if deadline <= time.time() or name not in self.users:
                self.sessions.pop(key, None)
                raise PermissionError("Host session required")
            user = self.users[name]
            return {
                "username": name,
                "role": user["role"],
                "workspaces": list(user["workspaces"]),
            }

    def logout(self, token: str) -> None:
        with self.lock:
            self.sessions.pop(hashlib.sha256(token.encode()).hexdigest(), None)
            self._persist_sessions()
