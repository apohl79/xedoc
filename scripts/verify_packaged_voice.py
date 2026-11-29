"""Exercise a native package's speech runtime through app-server JSON-RPC."""

import argparse
import base64
from datetime import datetime, timezone
import io
import json
import os
from pathlib import Path
import queue
import subprocess
import tempfile
import threading
import wave


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("package_dir", type=Path)
    args = parser.parse_args()
    binary = (
        args.package_dir.resolve()
        / "bin"
        / ("xedoc.exe" if os.name == "nt" else "xedoc")
    )
    with tempfile.TemporaryDirectory(prefix="xedoc-voice-acceptance-") as temporary:
        home = Path(temporary)
        (home / "config.toml").write_text(
            'cli_auth_credentials_store = "file"\n', encoding="utf-8"
        )

        def claim(value):
            return (
                base64.urlsafe_b64encode(json.dumps(value).encode())
                .decode()
                .rstrip("=")
            )

        token = ".".join(
            (
                claim({"alg": "none"}),
                claim(
                    {
                        "email": "voice-acceptance@example.invalid",
                        "https://api.openai.com/auth": {
                            "chatgpt_account_id": "voice-acceptance",
                            "chatgpt_plan_type": "plus",
                        },
                    }
                ),
                "acceptance",
            )
        )
        (home / "auth.json").write_text(
            json.dumps(
                {
                    "auth_mode": "chatgpt",
                    "tokens": {
                        "id_token": token,
                        "access_token": token,
                        "refresh_token": "acceptance-only",
                        "account_id": "voice-acceptance",
                    },
                    "last_refresh": datetime.now(timezone.utc).isoformat(),
                }
            ),
            encoding="utf-8",
        )
        environment = {
            key: value
            for key, value in os.environ.items()
            if key not in ("OPENAI_API_KEY", "XEDOC_API_KEY")
        }
        environment["XEDOC_HOME"] = str(home)
        messages = queue.Queue()
        with (
            (home / "stderr.log").open("w", encoding="utf-8") as stderr,
            subprocess.Popen(
                [str(binary), "app-server", "--stdio"],
                cwd=home,
                env=environment,
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=stderr,
                text=True,
                encoding="utf-8",
            ) as server,
        ):

            def receive():
                for line in server.stdout:
                    messages.put(json.loads(line))
                messages.put(None)

            threading.Thread(target=receive, daemon=True).start()
            request_id = 0

            def request(method, params):
                nonlocal request_id
                request_id += 1
                server.stdin.write(
                    json.dumps(
                        {
                            "id": request_id,
                            "method": method,
                            "params": params,
                        }
                    )
                    + "\n"
                )
                server.stdin.flush()
                while True:
                    message = messages.get(timeout=300)
                    if message is None:
                        raise RuntimeError("App-server exited before responding")
                    if message.get("id") == request_id:
                        if "error" in message:
                            raise RuntimeError(message["error"])
                        return message["result"]

            try:
                request(
                    "initialize",
                    {
                        "clientInfo": {"name": "voice_acceptance", "version": "0.1.0"},
                        "capabilities": {"experimentalApi": True},
                    },
                )
                server.stdin.write('{"method":"initialized"}\n')
                server.stdin.flush()
                account = request("account/read", {"refreshToken": False})
                assert account["account"]["type"] == "chatgpt", account
                thread = request("thread/start", {"cwd": str(home), "ephemeral": True})
                thread_id = thread["thread"]["id"]
                params = {"threadId": thread_id}
                status = request("thread/voice/status", params)
                assert status == {
                    "available": True,
                    "unavailableReason": None,
                    "liveAvailable": False,
                    "liveUnavailableReason": (
                        "GPT-Live requires an OpenAI API key configured on the host; "
                        "OAuth alone is not supported."
                    ),
                    "voices": [
                        {
                            "id": "en_US-joe-medium",
                            "name": "Joe · English",
                            "provider": "local",
                        },
                        {
                            "id": "de_DE-thorsten-medium",
                            "name": "Thorsten · Deutsch",
                            "provider": "local",
                        },
                    ],
                }, status
                print("PASS: stored OAuth enables the packaged worker", flush=True)

                for locale, text, expected in (
                    ("en", "The quick brown fox jumps over the lazy dog.", "fox"),
                    ("de", "Guten Morgen. Heute ist ein schöner Tag.", "morgen"),
                ):
                    result = request(
                        "thread/voice/synthesize",
                        {
                            **params,
                            "locale": "en" if locale == "de" else "de",
                            "voice": "de_DE-thorsten-medium"
                            if locale == "de"
                            else "en_US-joe-medium",
                            "text": text,
                        },
                    )
                    with wave.open(
                        io.BytesIO(base64.b64decode(result["audioBase64"]))
                    ) as audio:
                        assert audio.getnchannels() == 1 and audio.getsampwidth() == 2
                        assert audio.getnframes() > 0
                        source_rate = audio.getframerate()
                        samples = memoryview(audio.readframes(audio.getnframes())).cast(
                            "h"
                        )
                    resampled = b"".join(
                        samples[
                            min(int(index * source_rate / 16000), len(samples) - 1)
                        ].to_bytes(2, "little", signed=True)
                        for index in range(int(len(samples) * 16000 / source_rate))
                    )
                    output = io.BytesIO()
                    with wave.open(output, "wb") as audio:
                        audio.setnchannels(1)
                        audio.setsampwidth(2)
                        audio.setframerate(16000)
                        audio.writeframes(resampled)
                    for recognition_locale in (locale, "auto", ""):
                        result = request(
                            "thread/voice/transcribe",
                            {
                                **params,
                                "locale": recognition_locale,
                                "audioBase64": base64.b64encode(
                                    output.getvalue()
                                ).decode(),
                            },
                        )
                        assert expected in result["text"].lower(), result
                        assert result["language"] == locale, result
                        print(
                            f"PASS: {locale} synthesis → {recognition_locale!r} transcription: {result}",
                            flush=True,
                        )
                    if locale == "en":
                        eou_params = {
                            **params,
                            "audioBase64": base64.b64encode(output.getvalue()).decode(),
                        }
                        decision = request("thread/voice/endOfUtterance", eou_params)
                        probability = decision["probability"]
                        assert 0 < probability < 1, decision
                        assert decision["endOfUtterance"] == (probability >= 0.95), (
                            decision
                        )
                        for threshold in (0, 1):
                            result = request(
                                "thread/voice/endOfUtterance",
                                {**eou_params, "confidenceThreshold": threshold},
                            )
                            assert result == {
                                "probability": probability,
                                "endOfUtterance": probability >= threshold,
                            }, result
                        print(
                            f"PASS: Smart Turn probability {probability:.6f}; default/0/1 thresholds",
                            flush=True,
                        )
                request("account/logout", {})
                status = request("thread/voice/status", params)
                assert status["available"], status
                assert status["unavailableReason"] is None, status
                assert not status["liveAvailable"], status
                assert "GPT-Live" in status["liveUnavailableReason"], status
                print("PASS: local speech remains available after logout", flush=True)
                request(
                    "account/login/start",
                    {
                        "type": "apiKey",
                        "apiKey": "sk-voice-acceptance-not-a-real-key",
                    },
                )
                status = request("thread/voice/status", params)
                assert status["liveAvailable"] is True, status
                assert any(
                    voice["id"] == "nuri" and voice["provider"] == "live"
                    for voice in status["voices"]
                ), status
                assert {
                    key: value for key, value in status.items() if key != "voices"
                } == {
                    "available": True,
                    "unavailableReason": None,
                    "liveAvailable": True,
                    "liveUnavailableReason": None,
                }, status
                print("PASS: configured API-key auth also enables voice", flush=True)
            finally:
                server.stdin.close()
                try:
                    server.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    server.terminate()
                    server.wait(timeout=10)


if __name__ == "__main__":
    main()
