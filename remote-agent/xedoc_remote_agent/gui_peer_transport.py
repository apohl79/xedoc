"""Carry signed broker requests over the paired Host GUI's HTTPS route."""

import base64
import http.client
import json
import os
from pathlib import Path
import secrets
import ssl
import stat
import tempfile
import threading
import time
from urllib.parse import urlsplit

from cryptography import x509
from cryptography.hazmat.primitives import serialization

from .errors import BrokerError
from .host_device_pairing import HostDevicePairing
from .host_gui_bridge import load_bridge_config
from .host_gui_config import HostGuiConfig
from .host_hostname import host_hostname
from .peer_identity import certificate_material, sign, verify
from .peer_protocol import PeerEndpoint, canonical


_LIMIT = 4 * 1024 * 1024
_HOST_LIMIT = 128


def _der(value):
    if not isinstance(value, str) or len(value) > 16_384:
        raise BrokerError.invalid_request()
    try:
        return base64.b64decode(value, validate=True)
    except ValueError as error:
        raise BrokerError.invalid_request() from error


def _trust(value):
    if not isinstance(value, dict) or set(value) != {
        "origin", "serverCA", "serverCertificate"
    }:
        raise BrokerError.invalid_request()
    endpoint = PeerEndpoint.parse(value["origin"])
    if endpoint.scheme != "https" or endpoint.value != value["origin"]:
        raise BrokerError.invalid_request()
    x509.load_der_x509_certificate(_der(value["serverCA"]))
    x509.load_der_x509_certificate(_der(value["serverCertificate"]))
    return dict(value)


class GuiPeerTransport:
    """Pin HTTPS routes while leaving identity, replay, and grants to peers."""

    def __init__(self, home, service):
        self.home = home
        self.service = service
        self.path = home / "remote-agent" / "gui-peers.json"
        self._lock = threading.RLock()
        if service is not None:
            service.state.pairing_scope_loader = self.pairing_scope
            service.state.pairing_workspaces = service.catalog.workspaces

    def _records(self):
        try:
            info = self.path.lstat()
        except FileNotFoundError:
            return {}
        if (
            not stat.S_ISREG(info.st_mode) or info.st_size > _LIMIT
            or (os.name != "nt" and (info.st_uid != os.getuid() or info.st_mode & 0o077))
        ):
            raise BrokerError.unauthorized()
        records = json.loads(self.path.read_bytes())
        if not isinstance(records, dict) or len(records) > _HOST_LIMIT:
            raise BrokerError.invalid_request()
        return records

    def _save(self, host_id, record):
        with self._lock:
            records = self._records()
            if host_id not in records and len(records) >= _HOST_LIMIT:
                raise BrokerError.limit_exceeded()
            existing = records.get(host_id, {})
            if "boundDevice" in existing and "boundDevice" not in record:
                record = {**record, "boundDevice": existing["boundDevice"]}
            records[host_id] = record
            content = json.dumps(records).encode()
            if len(content) > _LIMIT:
                raise BrokerError.limit_exceeded()
            descriptor, temporary = tempfile.mkstemp(dir=self.path.parent)
            try:
                with os.fdopen(descriptor, "wb") as stream:
                    stream.write(content)
                os.replace(temporary, self.path)
            finally:
                if os.path.exists(temporary):
                    os.unlink(temporary)

    def authorized(self, host_id):
        record = self._records().get(host_id)
        if record is None or "boundDevice" not in record:
            return True
        return HostDevicePairing(self.home).allowed(_der(record["boundDevice"]))

    def pairing_scope(self, host_id):
        record = self._records().get(host_id)
        if record is None or "boundDevice" not in record:
            return None
        try:
            return HostDevicePairing(self.home).scope(_der(record["boundDevice"]))
        except PermissionError as error:
            raise BrokerError.unauthorized() from error

    def _public_route(self, route):
        loaders = (
            (load_bridge_config, HostGuiConfig.load) if route == "bridge"
            else (HostGuiConfig.load, load_bridge_config)
        )
        config = None
        for load in loaders:
            candidate = load(self.home)
            if candidate is not None and candidate.origin.startswith("https://"):
                config = candidate
                break
        if config is None or config.tls_cert is None:
            return None
        ca_path = config.tls_cert.parent / "ca-cert.pem"
        if not ca_path.exists():
            raise BrokerError.unavailable("This host's HTTPS CA certificate is unavailable")
        return _trust({
            "origin": config.origin,
            "serverCA": base64.b64encode(
                x509.load_pem_x509_certificate(ca_path.read_bytes()).public_bytes(
                    serialization.Encoding.DER
                )
            ).decode(),
            "serverCertificate": base64.b64encode(
                x509.load_pem_x509_certificate(config.tls_cert.read_bytes()).public_bytes(
                    serialization.Encoding.DER
                )
            ).decode(),
        })

    def _offer(self, nonce, route="direct"):
        value = {
            "certificate": self.service.identity.certificate.pem.decode("ascii"),
            "gui": self._public_route(route),
            "hostname": host_hostname(),
            "nonce": nonce,
            "expiresAt": int(time.time()) + 120,
        }
        return {**value, "signature": sign(self.service.identity, canonical(value))}

    def _accept(self, offer, record):
        if not isinstance(offer, dict) or set(offer) != {
            "certificate", "gui", "hostname", "nonce", "expiresAt", "signature"
        }:
            raise BrokerError.invalid_request()
        if (
            not isinstance(offer["certificate"], str)
            or len(offer["certificate"]) > 16_384
            or not isinstance(offer["nonce"], str)
            or not 16 <= len(offer["nonce"]) <= 256
            or not isinstance(offer["hostname"], str)
            or not 1 <= len(offer["hostname"]) <= 255
            or any(ord(character) < 33 for character in offer["hostname"])
        ):
            raise BrokerError.invalid_request()
        certificate = certificate_material(offer["certificate"].encode("ascii"))
        verify(certificate, canonical({
            key: value for key, value in offer.items() if key != "signature"
        }), offer["signature"])
        if (
            certificate.host_id == self.service.host_id
            or not isinstance(offer["expiresAt"], int)
            or isinstance(offer["expiresAt"], bool)
            or not time.time() < offer["expiresAt"] <= time.time() + 125
        ):
            raise BrokerError.invalid_request()
        route_value = record.get("trust", offer["gui"])
        route = _trust(route_value) if route_value is not None else None
        existing = self.service.state.relationship(certificate.host_id)
        if existing is not None and existing.status in {"suspended", "revoked"}:
            raise BrokerError.unauthorized("Restore this peer locally before pairing again")
        endpoint = route["origin"] if route else f"device://{certificate.host_id}"
        relationship = self.service.state.accept_pair(
            peer_host_id=certificate.host_id,
            certificate=certificate,
            endpoint=endpoint,
            require_pending=False,
        )
        self._save(certificate.host_id, {
            **record, "trust": route, "hostname": offer["hostname"],
        })
        if not self.service.state.refresh_endpoint(
            relationship, endpoint, hostname=offer["hostname"]
        ):
            raise BrokerError.conflict()
        return self.service.state.relationship(certificate.host_id)

    def register(self, params):
        if (
            not isinstance(params, dict)
            or set(params) not in (
                {"trust", "certificate", "privateKey"},
                {"trust", "certificate", "privateKey", "route"},
            )
            or params.get("route", "direct") not in ("direct", "bridge")
        ):
            raise BrokerError.invalid_request()
        trust = _trust(params["trust"])
        credentials = {
            "trust": trust,
            "certificate": params["certificate"],
            "privateKey": params["privateKey"],
        }
        nonce = secrets.token_urlsafe(24)
        offer = self._offer(nonce, params.get("route", "direct"))
        response = self._request(credentials, "/api/agent/pair", offer, 30)
        if response.get("nonce") != nonce:
            raise BrokerError.unauthorized()
        # The invitation's pinned route, not a remote route suggestion, stays authoritative.
        relationship = self._accept(response, {"trust": trust})
        return relationship.public_dict()

    def accept_device(self, offer, device_certificate):
        if not HostDevicePairing(self.home).allowed(device_certificate):
            raise BrokerError.unauthorized()
        if not isinstance(offer, dict) or not isinstance(offer.get("nonce"), str):
            raise BrokerError.invalid_request()
        response = self._offer(offer["nonce"])
        self._accept(offer, {
            "boundDevice": base64.b64encode(device_certificate).decode(),
        })
        return response

    def receive(self, frame):
        if not isinstance(frame, dict) or not isinstance(frame.get("from"), dict):
            raise BrokerError.invalid_request()
        host_id = frame["from"].get("hostId")
        if not isinstance(host_id, str) or not self.authorized(host_id):
            raise BrokerError.unauthorized()
        relationship = self.service.state.relationship(host_id)
        if relationship is None:
            raise BrokerError.unauthorized()
        return self.service.handle_peer_request(frame, relationship.certificate)

    def exchange(self, peer, frame, *, timeout_seconds):
        record = self._records().get(peer.certificate.host_id)
        if record is None or record["trust"]["origin"] != peer.endpoint.value:
            raise BrokerError.unavailable("Pair this host through the desktop UI")
        return self._request(record, "/api/agent", frame, timeout_seconds)

    def _request(self, record, path, body, timeout):
        trust = _trust(record["trust"])
        origin = urlsplit(trust["origin"])
        context = ssl.create_default_context(cadata=ssl.DER_cert_to_PEM_cert(_der(trust["serverCA"])))
        context.minimum_version = ssl.TLSVersion.TLSv1_3
        with tempfile.TemporaryDirectory() as directory:
            if "certificate" in record:
                certificate = Path(directory) / "client.pem"
                key = Path(directory) / "key.pem"
                certificate.write_text(ssl.DER_cert_to_PEM_cert(_der(record["certificate"])))
                key.write_bytes(serialization.load_der_private_key(
                    _der(record["privateKey"]), password=None
                ).private_bytes(
                    serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8,
                    serialization.NoEncryption(),
                ))
                context.load_cert_chain(certificate, key)
            connection = http.client.HTTPSConnection(
                origin.hostname, origin.port or 443, context=context, timeout=timeout
            )
            try:
                connection.connect()
                if not secrets.compare_digest(
                    connection.sock.getpeercert(binary_form=True),
                    _der(trust["serverCertificate"]),
                ):
                    raise BrokerError.unauthorized("Host HTTPS identity changed; pair again")
                content = json.dumps(body).encode()
                if len(content) > _LIMIT:
                    raise BrokerError.limit_exceeded()
                connection.request("POST", path, content, {
                    "Origin": trust["origin"], "Content-Type": "application/json",
                })
                response = connection.getresponse()
                data = response.read(_LIMIT + 1)
                if len(data) > _LIMIT:
                    raise BrokerError.limit_exceeded()
                if response.status != 200:
                    raise BrokerError.unavailable("Paired host rejected the agent request")
                result = json.loads(data)
                if not isinstance(result, dict):
                    raise BrokerError.invalid_request()
                return result
            except (OSError, http.client.HTTPException) as error:
                raise BrokerError.unavailable() from error
            finally:
                connection.close()
