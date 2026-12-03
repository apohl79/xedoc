#!/usr/bin/env python3
"""Submit one scheduled task through the local Xedoc app-server."""

import datetime as dt
import importlib.util
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import uuid


def acquire_lock(path):
    lock = path.open("a+b")
    if os.name == "nt":
        import msvcrt

        lock.seek(0)
        if lock.read(1) == b"":
            lock.seek(0)
            lock.write(b"\0")
            lock.flush()
        lock.seek(0)
        try:
            msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
        except OSError:
            lock.close()
            return None
    else:
        import fcntl

        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            lock.close()
            return None
    return lock


def due_today(config, state_path):
    if config.get("catch_up") != "daily":
        return True
    entry = config["schedule"][0]
    now = dt.datetime.now().astimezone()
    if entry["weekday"] is not None and entry["weekday"] != now.weekday():
        return False
    target = now.replace(
        hour=entry["hour"], minute=entry["minute"], second=0, microsecond=0
    )
    if now < target:
        return False
    try:
        return (
            json.loads(state_path.read_text()).get("last_submission_date")
            != now.date().isoformat()
        )
    except FileNotFoundError:
        return True


def load_sdk(xedoc):
    sdk_path = xedoc.parent / "session_script_sdk.py"
    if not sdk_path.is_file():
        raise RuntimeError(f"session SDK is missing beside Xedoc: {sdk_path}")
    spec = importlib.util.spec_from_file_location("xedoc_session_sdk", sdk_path)
    sdk = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(sdk)
    return sdk


def connect(sdk, home):
    socket_path = home / "app-server-control" / "app-server-control.sock"
    return sdk.SessionScriptClient.connect_unix_socket(socket_path, 30)


def submit(client, config):
    task = config["task"]
    message_id = f"scheduled-{uuid.uuid4().hex}"
    if config["mode"] == "fresh":
        thread = client.request("thread/start", {"cwd": config["cwd"]})["thread"]
        session_id = thread["id"]
        payload = {
            "threadId": session_id,
            "clientUserMessageId": message_id,
            "cwd": config["cwd"],
            "input": [{"type": "text", "text": task}],
        }
        client.request("turn/start", payload)
        return
    session_id = config["session_id"]
    snapshot = client.request(
        "thread/resume", {"threadId": session_id, "excludeTurns": True}
    )
    thread = snapshot.get("thread", {})
    status = thread.get("status", {}).get("type")
    if thread.get("canAcceptDirectInput") is not True:
        raise RuntimeError("session does not accept direct input")
    payload = {
        "threadId": session_id,
        "clientUserMessageId": message_id,
        "input": [{"type": "text", "text": task}],
    }
    if status == "idle":
        payload["cwd"] = config["cwd"]
        client.request("turn/start", payload)
    elif status == "active":
        details = client.request(
            "thread/resume", {"threadId": session_id, "excludeTurns": False}
        )
        turns = details.get("thread", {}).get("turns", [])
        turn = turns[-1] if turns else {}
        if turn.get("status") != "inProgress" or not turn.get("id"):
            raise RuntimeError("active session has no steerable turn")
        payload["expectedTurnId"] = turn["id"]
        client.request("turn/steer", payload)
    else:
        raise RuntimeError(f"session status is not schedulable: {status}")


def run(config_path):
    config = json.loads(config_path.read_text())
    lock = acquire_lock(config_path.parent / "job.lock")
    if lock is None:
        return 0
    try:
        state_path = config_path.parent / "state.json"
        if not due_today(config, state_path):
            return 0
        xedoc = Path(config["xedoc"])
        if not xedoc.is_file():
            raise RuntimeError(f"Xedoc binary is missing: {xedoc}")
        home = Path(config["xedoc_home"])
        daemon_env = os.environ.copy()
        daemon_env["XEDOC_HOME"] = str(home)
        result = subprocess.run(
            [str(xedoc), "app-server", "daemon", "start"],
            env=daemon_env,
            capture_output=True,
            text=True,
            timeout=45,
        )
        if result.returncode:
            raise RuntimeError("could not start the Xedoc app-server daemon")
        sdk = load_sdk(xedoc)
        client = connect(sdk, home)
        try:
            client.initialize("xedoc-session-scheduler", "Xedoc session scheduler", "1")
            submit(client, config)
        finally:
            client.close()
        if config.get("catch_up") == "daily":
            state_path.write_text(
                json.dumps(
                    {
                        "last_submission_date": dt.datetime.now()
                        .astimezone()
                        .date()
                        .isoformat()
                    }
                )
                + "\n"
            )
        return 0
    finally:
        if os.name == "nt":
            import msvcrt

            lock.seek(0)
            msvcrt.locking(lock.fileno(), msvcrt.LK_UNLCK, 1)
        else:
            import fcntl

            fcntl.flock(lock, fcntl.LOCK_UN)
        lock.close()


if __name__ == "__main__":
    try:
        raise SystemExit(run(Path(sys.argv[1])))
    except (
        OSError,
        KeyError,
        ValueError,
        RuntimeError,
        socket.timeout,
        subprocess.TimeoutExpired,
    ) as error:
        print(f"Scheduled Xedoc session failed: {error}", file=sys.stderr)
        raise SystemExit(1)
