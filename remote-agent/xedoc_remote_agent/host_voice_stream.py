"""Bounded, turn-scoped assistant text for voice playback."""

from collections import deque
import json
import select
import ssl
import time

from .errors import BrokerError, map_controller_error


_TEXT_LIMIT = 16_384
_PENDING_LIMIT = 512
_PENDING_TEXT_LIMIT = 65_536
_TURN_TIMEOUT = 120.0


class VoiceTurnStream:
    def __init__(
        self, service, username, workspace_id, project_name, thread_id, transcript
    ):
        if (
            not isinstance(transcript, str)
            or not transcript.strip()
            or len(transcript.encode("utf-8")) > _TEXT_LIMIT
        ):
            raise BrokerError.invalid_request(
                "Voice transcript must contain 1–16 KiB of text"
            )
        self.service = service
        self.thread_id = thread_id
        self.turn_id = None
        self.pending = deque()
        self.pending_bytes = 0
        self.text_bytes = 0
        self.items = {}
        self.finished = False
        self.deadline = time.monotonic() + _TURN_TIMEOUT
        self.client = service._new_client(
            observe_notifications=False, timeout=_TURN_TIMEOUT
        )
        try:
            self.client.set_notification_handler(self._observe)
            response = service.start_turn(
                username,
                workspace_id,
                project_name,
                thread_id,
                transcript,
                _request=self.client.request,
            )
            turn = response.get("turn")
            self.turn_id = (
                turn.get("id", turn.get("turnId"))
                if isinstance(turn, dict)
                else response.get("turnId")
            )
            if not isinstance(self.turn_id, str):
                raise BrokerError.unavailable("The voice turn did not start")
        except Exception as error:
            self.close()
            raise map_controller_error(error) from error

    def _observe(self, message):
        self.service._observe_notification(message)
        params = message.get("params")
        if not isinstance(params, dict) or params.get("threadId") != self.thread_id:
            return
        method = message.get("method")
        turn = params.get("turn")
        turn_id = (
            turn.get("id")
            if method == "turn/completed" and isinstance(turn, dict)
            else params.get("turnId")
        )
        if not isinstance(turn_id, str) or (
            self.turn_id is not None and turn_id != self.turn_id
        ):
            return
        if method == "item/agentMessage/delta":
            item_id, text = params.get("itemId"), params.get("delta")
            kind = "delta"
        elif method == "item/completed":
            item = params.get("item")
            if not isinstance(item, dict) or item.get("type") != "agentMessage":
                return
            item_id, text = item.get("id"), item.get("text")
            kind = "item"
        elif method == "turn/completed":
            item_id, text = "", turn.get("status")
            kind = "done"
        else:
            return
        if not isinstance(item_id, str) or not isinstance(text, str):
            return
        text = text.encode("utf-8")[:_TEXT_LIMIT].decode("utf-8", "ignore")
        size = len(text.encode("utf-8"))
        if (
            len(self.pending) >= _PENDING_LIMIT
            or self.pending_bytes + size > _PENDING_TEXT_LIMIT
        ):
            raise BrokerError.limit_exceeded("Voice response buffering is full")
        self.pending.append((turn_id, kind, item_id[:128], text))
        self.pending_bytes += size

    def events(self, connection):
        while not self.finished:
            while self.pending:
                turn_id, kind, item_id, text = self.pending.popleft()
                self.pending_bytes -= len(text.encode("utf-8"))
                if turn_id != self.turn_id:
                    continue
                if kind == "done":
                    self.finished = True
                    if text != "completed":
                        raise BrokerError.unavailable(
                            "The Xedoc voice turn did not complete"
                        )
                    if not self.text_bytes:
                        raise BrokerError.unavailable(
                            "The Xedoc voice turn returned no answer"
                        )
                    yield {"type": "done", "turnId": self.turn_id}
                    return
                previous = self.items.get(item_id, "")
                if kind == "item":
                    text = text[len(previous) :] if text.startswith(previous) else ""
                remaining = _TEXT_LIMIT - self.text_bytes
                text = text.encode("utf-8")[:remaining].decode("utf-8", "ignore")
                if not text:
                    continue
                if item_id not in self.items and len(self.items) >= _PENDING_LIMIT:
                    raise BrokerError.limit_exceeded("Voice response has too many items")
                self.items[item_id] = previous + text
                self.text_bytes += len(text.encode("utf-8"))
                yield {"type": "delta", "text": text}
            remaining = self.deadline - time.monotonic()
            if remaining <= 0:
                raise BrokerError.unavailable("The Xedoc voice turn timed out")
            transport = self.client._transport
            if not self.client.has_buffered_message():
                readable, _, _ = select.select(
                    [transport.socket, connection], [], [], min(remaining, 1.0)
                )
                if connection in readable:
                    timeout = connection.gettimeout()
                    connection.setblocking(False)
                    try:
                        connection.recv(1)
                    except (
                        BlockingIOError,
                        ssl.SSLWantReadError,
                        ssl.SSLWantWriteError,
                    ):
                        pass
                    else:
                        return
                    finally:
                        connection.settimeout(timeout)
                if transport.socket not in readable:
                    continue
            transport.socket.settimeout(remaining)
            self.client.handle_message(self.client.receive_message())

    def close(self):
        self.client.close()
        self.pending.clear()


def serve_voice_turn(handler, stream):
    try:
        handler.close_connection = True
        handler.send_response(200)
        handler.send_header("Content-Type", "application/x-ndjson")
        handler.send_header("Cache-Control", "no-store")
        handler.send_header("X-Content-Type-Options", "nosniff")
        handler.send_header("Connection", "close")
        cookie = getattr(handler, "local_session_cookie", None)
        if cookie is not None:
            handler.send_header(
                "Set-Cookie",
                f"xedoc_host={cookie}; Path=/; HttpOnly; SameSite=Strict; "
                f"Max-Age={604800 if cookie else 0}"
                + ("; Secure" if handler.server.secure else ""),
            )
        handler.end_headers()
        handler.wfile.flush()
        try:
            for event in stream.events(handler.connection):
                handler.wfile.write(json.dumps(event).encode() + b"\n")
                handler.wfile.flush()
        except Exception as error:
            event = {"type": "error", "error": map_controller_error(error).message}
            handler.wfile.write(json.dumps(event).encode() + b"\n")
            handler.wfile.flush()
    except OSError:
        pass
    finally:
        stream.close()
