"""Carry signed broker requests over the paired Host GUI's HTTPS route."""

import base64
import hashlib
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

from . import bridge_ssh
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


def _device_fingerprints(record):
    values = set(record.get("boundDevices", []))
    if "boundDevice" in record:
        values.add(hashlib.sha256(_der(record["boundDevice"])).hexdigest())
    return values


class GuiPeerTransport:
    """Pin HTTPS routes while leaving identity, replay, and grants to peers."""

    def __init__(self, home, service):
        self.home = home
        self.service = service
        self.path = home / "remote-agent" / "gui-peers.json"
        self._lock = threading.RLock()
        if service is not None:
            service.state.pairing_scope_loader = self.pairing_scope
            service.state.pairing_device_bound = lambda host_id: (
                "boundDevice" in self._records().get(host_id, {})
            )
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
            devices = _device_fingerprints(existing) | _device_fingerprints(record)
            origins = set(existing.get("origins", []))
            for value in (existing, record):
                if value.get("trust"):
                    origins.add(value["trust"]["origin"])
            if len(devices) > 128 or len(origins) > 16:
                raise BrokerError.limit_exceeded()
            record = {**record, "boundDevices": sorted(devices), "origins": sorted(origins)}
            records[host_id] = record
            self._write_records(records)

    def _write_records(self, records):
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

    def paired_hosts(self):
        records = self._records()
        return {"hosts": [
            {"hostId": peer.peer_host_id,
             "hostname": records.get(peer.peer_host_id, {}).get("hostname") or peer.peer_host_id,
             "origins": sorted(set(records.get(peer.peer_host_id, {}).get("origins", []))
                               | ({peer.endpoint} if peer.endpoint.startswith("https://") else set()))[:16]}
            for peer in self.service.state.relationships()
        ]}

    def revoke_bindings(self, host_id):
        pairing = HostDevicePairing(self.home)
        with self._lock:
            for fingerprint in _device_fingerprints(self._records().get(host_id, {})):
                pairing.revoke(fingerprint)

    def forget(self, host_id):
        with self._lock:
            records = self._records()
            records.pop(host_id, None)
            self._write_records(records)

    def unpair_device(self, certificate):
        pairing = HostDevicePairing(self.home)
        fingerprint = hashlib.sha256(certificate).hexdigest()
        with self._lock:
            if not pairing.allowed(certificate):
                raise BrokerError.unauthorized()
            hosts = [host_id for host_id, record in self._records().items()
                     if fingerprint in _device_fingerprints(record)]
            for host_id in hosts:
                self.service.remove_local(host_id)
            pairing.revoke(fingerprint)
        return {"status": "removed", "propagated": True}

    def authorized(self, host_id):
        record = self._records().get(host_id)
        if record is None or "boundDevice" not in record:
            return True
        return HostDevicePairing(self.home).allowed(_der(record["boundDevice"]))

    def authorize_device(self, certificate):
        fingerprint = hashlib.sha256(certificate).hexdigest()
        records = self._records()
        host_ids = [
            host_id for host_id, record in records.items()
            if fingerprint in _device_fingerprints(record)
        ]
        return all(
            (relationship := self.service.state.relationship(host_id)) is not None
            and relationship.status == "paired"
            for host_id in host_ids
        )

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
        if (
            existing is not None and existing.status == "paired"
            and existing.certificate.fingerprint != certificate.fingerprint
        ):
            raise BrokerError.conflict()
        endpoint = route["origin"] if route else f"device://{certificate.host_id}"
        self._save(certificate.host_id, {
            **record, "trust": route, "hostname": offer["hostname"],
        })
        relationship = self.service.state.accept_device_pair(
            peer_host_id=certificate.host_id,
            certificate=certificate,
            endpoint=endpoint,
        )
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
        with self._lock:
            relationship = self._accept(response, {"trust": trust})
        return relationship.public_dict()

    def accept_device(self, offer, device_certificate):
        if not isinstance(offer, dict) or not isinstance(offer.get("nonce"), str):
            raise BrokerError.invalid_request()
        response = self._offer(offer["nonce"])
        with self._lock:
            if not HostDevicePairing(self.home).allowed(device_certificate):
                raise BrokerError.unauthorized()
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
                proxy = bridge_ssh.proxy_port(self.home, origin.hostname, origin.port or 443)
                if proxy is None:
                    connection.connect()
                else:
                    with bridge_ssh.create_connection(
                        origin.hostname, origin.port or 443, timeout, proxy_port=proxy
                    ) as transport:
                        connection.sock = context.wrap_socket(transport, server_hostname=origin.hostname)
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
