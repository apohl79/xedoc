"""Mutually authenticated TLS transport and Stage 4 peer read plane."""

from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
from contextlib import nullcontext
from dataclasses import dataclass
import ipaddress
from pathlib import Path
import secrets
import socket
import ssl
import threading
import time
from typing import Any, Mapping

from .errors import BrokerError
from .discovery_settings import discovery_enabled
from .message_contract import (
    DELIVERY_INTERRUPT,
    MESSAGE_CAPABILITY,
    MESSAGE_OPERATION,
    MessageSource,
    MessageSubmission,
    peer_message_params,
    validate_message_receipt,
    validate_peer_message,
)
from .messages import MessageService
from .models import BrokerConfig, StaticPeerConfig
from .host_hostname import host_hostname
from .host_presence import PresenceTracker
from .peer_discovery import DiscoveryCandidate, PeerDiscovery
from .peer_identity import (
    CertificateMaterial,
    HostIdentity,
    certificate_material,
    load_certificate,
)
from .peer_protocol import (
    PROTOCOL,
    PROTOCOL_MAJOR,
    PROTOCOL_MINOR,
    PROTOCOL_VERSION,
    PeerEndpoint,
    PeerTarget,
    exact_fields as _exact_fields,
    fingerprint as _fingerprint,
    identifier as _identifier,
    optional_identifier as _optional_identifier,
    parse_request as _parse_request,
    payload as _payload,
    request_id_or_empty as _request_id_or_empty,
    signed_response as _signed_response,
)
from .peer_session_contract import (
    SESSION_OPERATIONS,
    validate_session_params,
    validate_session_result,
)
from .peer_sessions import PeerSessionOperations
from .peer_relocation import PeerRelocation
from .peer_state import (
    Grant,
    GrantPolicy,
    PeerState,
    ReadAdmission,
    Relationship,
)
from .peer_transport import (
    PEER_IO_TIMEOUT_SECONDS,
    PeerClient,
    PeerServer,
    bootstrap_server_tls_context,
    server_tls_context,
)
from .work_admission import WorkAdmissionGate


StaticPeer = PeerTarget
_MAX_PENDING_REVIEWS = 64
_PENDING_REVIEW_TTL_SECONDS = 3_600
_PAIRING_TTL_SECONDS = 300
_SESSION_START_TIMEOUT_SECONDS = 30.0
_HOST_REFRESH_INTERVAL_SECONDS = 30.0
_HOST_REFRESH_TIMEOUT_SECONDS = 3.0
_HOST_REFRESH_WORKERS = 8
_MAX_HOST_QUERY_BYTES = 128
_MAX_ANNOUNCED_HOSTS_PER_ADDRESS = 8


@dataclass(frozen=True)
class DiscoveredPeer:
    """A bounded discovery result, optionally usable for bootstrap pairing."""

    host_id: str
    hostname: str | None
    endpoint: str
    fingerprint: str
    protocol_major: int
    protocol_minor: int
    capabilities: frozenset[str]
    certificate: CertificateMaterial | None = None
    pairing_endpoint: PeerEndpoint | None = None

    def to_dict(self, status: str) -> dict[str, object]:
        return {
            "hostId": self.host_id,
            "hostname": self.hostname,
            "endpoint": self.endpoint,
            "fingerprint": self.fingerprint,
            "protocolVersion": self.protocol_major,
            "protocolMajor": self.protocol_major,
            "protocolMinor": self.protocol_minor,
            "capabilities": sorted(self.capabilities),
            "status": status,
        }


@dataclass(frozen=True)
class _PendingReview:
    request_id: str
    status: str
    created_at: int
    updated_at: int

    def public_dict(self) -> dict[str, object]:
        return {
            "requestId": self.request_id,
            "status": self.status,
            "createdAt": self.created_at,
            "updatedAt": self.updated_at,
        }


class _PendingReviewRegistry:
    """Keep bounded local-owner review decisions out of peer transport."""

    def __init__(self) -> None:
        self._reviews: dict[str, _PendingReview] = {}
        self._lock = threading.Lock()

    def review(self, request_id: str) -> dict[str, object]:
        with self._lock:
            self._prune()
            review = self._reviews.get(request_id)
            if review is None:
                if len(self._reviews) >= _MAX_PENDING_REVIEWS:
                    raise BrokerError.limit_exceeded()
                now = int(time.time())
                review = _PendingReview(request_id, "pending", now, now)
                self._reviews[request_id] = review
            return review.public_dict()

    def decide(self, request_id: str, status: str) -> dict[str, object]:
        with self._lock:
            self._prune()
            review = self._reviews.get(request_id)
            if review is None:
                raise BrokerError.not_found()
            if review.status != "pending":
                raise BrokerError.conflict()
            decided = _PendingReview(
                request_id, status, review.created_at, int(time.time())
            )
            self._reviews[request_id] = decided
            return decided.public_dict()

    def _prune(self) -> None:
        expires_at = int(time.time()) - _PENDING_REVIEW_TTL_SECONDS
        for request_id in [
            request_id
            for request_id, review in self._reviews.items()
            if review.updated_at <= expires_at
        ]:
            del self._reviews[request_id]


class PeerService:
    """Own local pairing controls plus the grant-checked remote read plane."""

    def __init__(
        self,
        *,
        identity: HostIdentity,
        home: Path,
        state: PeerState,
        config: BrokerConfig,
        catalog: Any,
        session_operations: PeerSessionOperations | None = None,
        message_service: MessageService | None = None,
        work_admission: WorkAdmissionGate | None = None,
    ) -> None:
        if not isinstance(identity, HostIdentity) or not isinstance(state, PeerState):
            raise BrokerError.invalid_request()
        self.identity = identity
        self._home = home
        self._discovery_lock = threading.Lock()
        self.state = state
        self.config = config
        self.catalog = catalog
        if session_operations is not None and not isinstance(
            session_operations, PeerSessionOperations
        ):
            raise BrokerError.invalid_request()
        self._session_operations = session_operations
        self._work_admission = work_admission or WorkAdmissionGate()
        if message_service is not None and not isinstance(message_service, MessageService):
            raise BrokerError.invalid_request()
        self._message_service = message_service
        self._pending_reviews = _PendingReviewRegistry()
        self._static_peers = _static_peers(config.static_peers)
        self._client = PeerClient(
            identity,
            state,
            max_request_bytes=config.limits.max_message_bytes,
            max_response_bytes=config.limits.max_result_bytes,
        )
        self._server: PeerServer | None = None
        self._pairing_server: PeerServer | None = None
        self._discovery: PeerDiscovery | None = None
        self._candidates: dict[str, DiscoveredPeer] = {}
        self._presence = PresenceTracker()
        self._relocation = PeerRelocation(state)
        self._refresh_stop = threading.Event()
        self._refresh_wake = threading.Event()
        self._refresh_thread: threading.Thread | None = None

    @property
    def host_id(self) -> str:
        return self.identity.host_id

    def start_listener(self) -> PeerServer | None:
        listener_config = self.config.peer_listener
        endpoint = (
            PeerEndpoint.parse(listener_config.endpoint)
            if listener_config is not None
            else PeerEndpoint(host="0.0.0.0", port=0)
        )
        pairing_endpoint = (
            PeerEndpoint.parse(listener_config.pairing_endpoint)
            if listener_config is not None
            and listener_config.pairing_endpoint is not None
            else PeerEndpoint(host=endpoint.host, port=0)
        )
        server = PeerServer(
            self,
            endpoint,
            max_request_bytes=self.config.limits.max_message_bytes,
            max_response_bytes=self.config.limits.max_result_bytes,
        )
        pairing_server = PeerServer(
            self,
            pairing_endpoint,
            max_request_bytes=self.config.limits.max_message_bytes,
            max_response_bytes=self.config.limits.max_result_bytes,
            bootstrap=True,
        )
        try:
            server.start()
            pairing_server.start()
            self._server = server
            self._pairing_server = pairing_server
            self.reload_discovery()
            self._start_host_refresh()
        except BaseException:
            self._stop_host_refresh()
            if self._discovery is not None:
                self._discovery.stop()
            pairing_server.stop()
            server.stop()
            self._server = None
            self._pairing_server = None
            self._discovery = None
            raise
        return server

    def reload_discovery(self) -> None:
        with self._discovery_lock:
            enabled = discovery_enabled(self._home)
            if not enabled and self._discovery is not None:
                self._discovery.stop()
                self._discovery = None
            elif enabled and self._discovery is None and self._server is not None:
                discovery = PeerDiscovery(
                    host_id=self.host_id,
                    hostname=_hostname(),
                    fingerprint_value=self.identity.certificate.fingerprint,
                    endpoints=self._discovery_endpoints,
                    capabilities=self._discovery_capabilities,
                    on_announce=self._on_announce,
                )
                discovery.start()
                self._discovery = discovery

    def stop_listener(self) -> None:
        self._stop_host_refresh()
        with self._discovery_lock:
            discovery, self._discovery = self._discovery, None
            pairing_server, self._pairing_server = self._pairing_server, None
            server, self._server = self._server, None
            if discovery is not None:
                discovery.stop()
        if pairing_server is not None:
            pairing_server.stop()
        if server is not None:
            server.stop()

    def server_tls_context(self) -> ssl.SSLContext:
        trusted = [
            *self._static_peers,
            *(
                StaticPeer(
                    endpoint=PeerEndpoint.parse(relationship.endpoint),
                    certificate=relationship.certificate,
                )
                for relationship in self.state.relationships()
                if relationship.status in {"pending", "paired", "suspended"}
            ),
        ]
        certificates = [
            *(peer.certificate for peer in trusted),
        ]
        return server_tls_context(self.state, certificates)

    def bootstrap_tls_context(self) -> ssl.SSLContext:
        return bootstrap_server_tls_context(self.state)

    def hosts_list(self, params: Mapping[str, Any]) -> dict[str, object]:
        """List known hosts from the local cache; this never touches the network."""

        _exact_fields(params, {"query"})
        query = params.get("query")
        if query is not None and (
            not isinstance(query, str)
            or len(query.encode("utf-8")) > _MAX_HOST_QUERY_BYTES
        ):
            raise BrokerError.invalid_request()
        needle = query.strip().casefold() if isinstance(query, str) else ""
        data: list[dict[str, object]] = []
        for relationship in self.state.relationships():
            host = relationship.public_dict()
            hostname = self._cached_hostname(relationship.peer_host_id)
            if hostname is not None:
                host["hostname"] = hostname
            presence = self._presence.get(relationship.peer_host_id)
            host["reachable"] = presence.reachable if presence is not None else None
            host["lastSeenAt"] = presence.last_seen_at if presence is not None else None
            if needle and not any(
                needle in str(host.get(field, "")).casefold()
                for field in ("hostId", "hostname", "status")
            ):
                continue
            data.append(host)
        return {"data": data}

    def resolve_host(self, value: str) -> str:
        """Map a host id or a unique paired hostname to a host id."""

        relationships = self.state.relationships()
        if any(relationship.peer_host_id == value for relationship in relationships):
            return value
        wanted = value.casefold()
        matches = [
            relationship.peer_host_id
            for relationship in relationships
            if (self._cached_hostname(relationship.peer_host_id) or "").casefold()
            == wanted
        ]
        return matches[0] if len(matches) == 1 else value

    def _cached_hostname(self, host_id: str) -> str | None:
        candidate = self._candidates.get(host_id)
        return (
            candidate.hostname
            if candidate is not None
            else self.state.verified_hostname(host_id)
        )

    def _on_announce(self, record: DiscoveryCandidate) -> None:
        """Fold one unauthenticated announcement into the presence cache.

        Paired address changes only wake the authenticated refresher. A spoofed
        announcement cannot rename, hide, revive, or redirect a paired host.
        """

        if self.state.relationship(record.host_id) is not None:
            if self._relocation.observe(record):
                self._refresh_wake.set()
            return
        existing = self._candidates.get(record.host_id)
        if record.ttl_seconds == 0:
            if existing is not None and existing.endpoint == record.endpoint.value:
                self._presence.forget(record.host_id)
                self._candidates.pop(record.host_id, None)
            return
        if not self._lan_record_may_replace(record.host_id):
            return
        if existing is None and (
            sum(
                1
                for candidate in tuple(self._candidates.values())
                if candidate.certificate is None
                and PeerEndpoint.parse(candidate.endpoint).host == record.endpoint.host
            )
            >= _MAX_ANNOUNCED_HOSTS_PER_ADDRESS
        ):
            return
        if not self._presence.seen(record.host_id, ttl_seconds=float(record.ttl_seconds)):
            return
        self._candidates[record.host_id] = _discovered_lan_peer(record)

    def _prune_announced(self) -> None:
        announced = {
            host_id
            for host_id, candidate in tuple(self._candidates.items())
            if candidate.certificate is None
        }
        for host_id in self._presence.expired(announced):
            self._candidates.pop(host_id, None)

    def _lan_record_may_replace(self, host_id: str) -> bool:
        """Whether an unauthenticated LAN record may replace the cached candidate.

        A describe-verified candidate is only kept while its host is paired or
        statically configured. After an unpair it is stale: it lacks the
        pairing endpoint a fresh LAN record carries.
        """

        existing = self._candidates.get(host_id)
        return (
            existing is None
            or existing.certificate is None
            or (
                self.state.relationship(host_id) is None
                and all(peer.certificate.host_id != host_id for peer in self._static_peers)
            )
        )

    def _start_host_refresh(self) -> None:
        self._refresh_stop = threading.Event()
        self._refresh_wake.clear()
        thread = threading.Thread(
            target=self._refresh_loop,
            name="xedoc-remote-agent-host-refresh",
            args=(self._refresh_stop,),
            daemon=True,
        )
        self._refresh_thread = thread
        thread.start()

    def _stop_host_refresh(self) -> None:
        self._refresh_stop.set()
        self._refresh_wake.set()
        thread, self._refresh_thread = self._refresh_thread, None
        if thread is not None and thread is not threading.current_thread():
            thread.join(timeout=1.0)

    def _refresh_loop(self, stop: threading.Event) -> None:
        while not stop.is_set():
            self._refresh_wake.clear()
            try:
                self._refresh_hosts()
            except Exception:  # noqa: BLE001 - a refresh failure must not stop the loop
                pass
            if stop.wait(_HOST_REFRESH_TIMEOUT_SECONDS):
                return
            self._refresh_wake.wait(
                _HOST_REFRESH_INTERVAL_SECONDS - _HOST_REFRESH_TIMEOUT_SECONDS
            )

    def _refresh_hosts(self) -> None:
        """Describe every paired and statically configured host in parallel."""

        targets: list[tuple[Relationship | None, StaticPeer]] = [
            (relationship, _peer_from_relationship(relationship))
            for relationship in self.state.relationships()
            if relationship.status != "revoked"
        ]
        targets.extend((None, peer) for peer in self._static_peers)
        if not targets:
            return

        def describe(
            target: tuple[Relationship | None, StaticPeer],
        ) -> tuple[Relationship | None, DiscoveredPeer | None]:
            relationship, peer = target
            destinations = (
                self._relocation.targets(relationship)
                if relationship is not None
                else (peer,)
            )
            for destination in destinations:
                try:
                    response = self._client.operation(
                        destination,
                        "host/describe",
                        {},
                        timeout_seconds=_HOST_REFRESH_TIMEOUT_SECONDS,
                    )
                    candidate = _discovered_peer(response, destination)
                    return relationship, candidate
                except BrokerError:
                    continue
            return relationship, None

        with ThreadPoolExecutor(max_workers=_HOST_REFRESH_WORKERS) as pool:
            for relationship, candidate in pool.map(describe, targets):
                if candidate is None:
                    if relationship is not None:
                        self._presence.unreachable(relationship.peer_host_id)
                    continue
                if (
                    relationship is not None
                    and relationship.status in {"paired", "suspended"}
                    and not self.state.refresh_endpoint(
                        relationship, candidate.endpoint, hostname=candidate.hostname
                    )
                ):
                    continue
                self._candidates[candidate.host_id] = candidate
                self._presence.seen(candidate.host_id, ttl_seconds=None)

    def pairing_requests(self, params: Mapping[str, Any]) -> dict[str, object]:
        _exact_fields(params, set())
        return {
            "data": [
                relationship.public_dict()
                for relationship in self.state.pending_pairing_requests()
            ]
        }

    def pairing_approve(self, params: Mapping[str, Any]) -> dict[str, object]:
        _exact_fields(params, {"hostId"}, {"hostId"})
        peer_host_id = _identifier(params["hostId"])
        relationship = self.state.relationship(peer_host_id)
        pending = self.state.pending_pairing(peer_host_id)
        if (
            relationship is None
            or pending is None
            or pending.direction != "inbound"
            or relationship.status != "pending"
        ):
            raise BrokerError.not_found()
        response = self._client.control(
            _peer_from_relationship(relationship),
            "pairing",
            {
                "action": "accept",
                "targetHostId": peer_host_id,
                "pairingId": pending.pairing_id,
            },
            timeout_seconds=PEER_IO_TIMEOUT_SECONDS,
        )
        if response.get("status") != "paired":
            raise BrokerError.conflict()
        completed = self.state.complete_pair(
            peer_host_id=peer_host_id,
            certificate=relationship.certificate,
            pairing_id=pending.pairing_id,
        )
        return {"status": "paired", "relationship": completed.public_dict()}

    def pairing_reject(self, params: Mapping[str, Any]) -> dict[str, object]:
        _exact_fields(params, {"hostId"}, {"hostId"})
        peer_host_id = _identifier(params["hostId"])
        relationship = self.state.relationship(peer_host_id)
        pending = self.state.pending_pairing(peer_host_id)
        if (
            relationship is None
            or pending is None
            or pending.direction != "inbound"
            or relationship.status != "pending"
        ):
            raise BrokerError.not_found()
        propagated = False
        try:
            response = self._client.control(
                _peer_from_relationship(relationship),
                "pairing",
                {
                    "action": "reject",
                    "targetHostId": peer_host_id,
                    "pairingId": pending.pairing_id,
                },
                timeout_seconds=PEER_IO_TIMEOUT_SECONDS,
            )
            propagated = response.get("status") == "rejected"
        except BrokerError:
            pass
        self.state.discard_pending_pairing(
            peer_host_id=peer_host_id, pairing_id=pending.pairing_id
        )
        return {"hostId": peer_host_id, "status": "rejected", "propagated": propagated}

    def request_review(self, params: Mapping[str, Any]) -> dict[str, object]:
        _exact_fields(params, {"requestId"}, {"requestId"})
        result = self._pending_reviews.review(_identifier(params["requestId"]))
        self._record_local_review("request.review", "pending")
        return result

    def request_approve(self, params: Mapping[str, Any]) -> dict[str, object]:
        _exact_fields(params, {"requestId", "reason"}, {"requestId"})
        _optional_review_reason(params.get("reason"))
        result = self._pending_reviews.decide(
            _identifier(params["requestId"]), "approved"
        )
        self._record_local_review("request.approve", "approved")
        return result

    def request_reject(self, params: Mapping[str, Any]) -> dict[str, object]:
        _exact_fields(params, {"requestId", "reason"}, {"requestId"})
        _optional_review_reason(params.get("reason"))
        result = self._pending_reviews.decide(
            _identifier(params["requestId"]), "rejected"
        )
        self._record_local_review("request.reject", "rejected")
        return result

    def discover(self, params: Mapping[str, Any]) -> dict[str, object]:
        """Return hosts from the passive presence cache, optionally scanning actively.

        ``timeoutSeconds`` defaults to 0: the call answers immediately from
        announcements and refreshed paired hosts. A positive value adds an
        active multicast scan that waits up to that many seconds.
        """

        _exact_fields(params, {"timeoutSeconds", "endpoints"})
        timeout_seconds = params.get("timeoutSeconds", 0)
        if (
            not isinstance(timeout_seconds, int)
            or isinstance(timeout_seconds, bool)
            or timeout_seconds < 0
            or timeout_seconds > self.config.limits.max_discovery_seconds
        ):
            raise BrokerError.limit_exceeded()
        direct_endpoints = params.get("endpoints", [])
        if not isinstance(direct_endpoints, list):
            raise BrokerError.invalid_request()
        deadline = time.monotonic() + timeout_seconds
        for peer in self._static_peers if timeout_seconds > 0 else ():
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                break
            try:
                response = self._client.operation(
                    peer,
                    "host/describe",
                    {},
                    timeout_seconds=min(PEER_IO_TIMEOUT_SECONDS, remaining),
                )
                candidate = _discovered_peer(response, peer)
            except BrokerError:
                continue
            self._candidates[candidate.host_id] = candidate
            self._presence.seen(candidate.host_id, ttl_seconds=None)
        with self._discovery_lock:
            discovery = self._discovery
            if timeout_seconds > 0 and discovery is not None:
                remaining = max(0, int(deadline - time.monotonic() + 0.999))
                for record in discovery.discover(remaining, direct_endpoints):
                    self._on_announce(record)
        self._prune_announced()
        candidates = sorted(
            self._candidates.values(), key=lambda candidate: candidate.host_id
        )
        seen = {candidate.host_id for candidate in candidates}
        for relationship in self.state.relationships():
            if relationship.peer_host_id in seen or relationship.status == "revoked":
                continue
            seen.add(relationship.peer_host_id)
            candidates.append(
                DiscoveredPeer(
                    host_id=relationship.peer_host_id,
                    hostname=None,
                    endpoint=relationship.endpoint,
                    fingerprint=relationship.certificate.fingerprint,
                    protocol_major=PROTOCOL_MAJOR,
                    protocol_minor=PROTOCOL_MINOR,
                    capabilities=frozenset(),
                    certificate=relationship.certificate,
                )
            )
        data: list[dict[str, object]] = []
        for candidate in candidates:
            entry = candidate.to_dict(_candidate_status(candidate, self.state))
            presence = self._presence.get(candidate.host_id)
            entry["reachable"] = presence.reachable if presence is not None else None
            entry["lastSeenAt"] = presence.last_seen_at if presence is not None else None
            data.append(entry)
        return {"data": data, "timedOut": timeout_seconds > 0}

    def pair(self, params: Mapping[str, Any]) -> dict[str, object]:
        _exact_fields(params, {"hostId", "fingerprint"}, {"hostId"})
        if self._server is None:
            raise BrokerError.unavailable()
        peer_host_id = _identifier(params["hostId"])
        fingerprint = params.get("fingerprint")
        if fingerprint is not None and not _fingerprint(fingerprint):
            raise BrokerError.invalid_request()
        candidate = self._find_candidate(
            peer_host_id,
            fingerprint=fingerprint,
        )
        pairing_id = f"pair_{secrets.token_urlsafe(18)}"
        expires_at = int(time.time()) + _PAIRING_TTL_SECONDS
        source_endpoint = self._source_endpoint_for(PeerEndpoint.parse(candidate.endpoint))
        payload: dict[str, object] = {
            "action": "pair",
            "targetHostId": candidate.host_id,
            "sourceEndpoint": source_endpoint,
            "pairingId": pairing_id,
            "expiresAt": expires_at,
        }
        if candidate.pairing_endpoint is not None:
            payload["sourceCertificate"] = self.identity.certificate.pem.decode("ascii")
            enrollment_code = self.state.pairing_code(
                peer_host_id=candidate.host_id,
                fingerprint=candidate.fingerprint,
            )
            if enrollment_code is not None:
                payload["enrollmentCode"] = enrollment_code
            response, certificate = self._client.bootstrap_pairing(
                candidate.pairing_endpoint,
                host_id=candidate.host_id,
                fingerprint=candidate.fingerprint,
                payload=payload,
                timeout_seconds=PEER_IO_TIMEOUT_SECONDS,
            )
        else:
            certificate = self._certificate_for_candidate(candidate)
            response = self._client.control(
                self._peer_for_candidate(candidate),
                "pairing",
                payload,
                timeout_seconds=PEER_IO_TIMEOUT_SECONDS,
            )
        relationship = self.state.begin_pair(
            peer_host_id=candidate.host_id,
            certificate=certificate,
            endpoint=candidate.endpoint,
            direction="outbound",
            pairing_id=pairing_id,
            expires_at=expires_at,
        )
        if response.get("status") == "pending":
            return {
                "hostId": candidate.host_id,
                "status": "pending",
                "relationship": relationship.public_dict(),
            }
        if response.get("status") != "paired":
            raise BrokerError.conflict()
        relationship = self.state.complete_pair(
            peer_host_id=candidate.host_id,
            certificate=certificate,
            pairing_id=pairing_id,
        )
        self.state.forget_pairing_code(
            peer_host_id=candidate.host_id,
            fingerprint=candidate.fingerprint,
        )
        return relationship.public_dict()

    def enrollment_create(self, params: Mapping[str, Any]) -> dict[str, object]:
        """Create a one-time credential for a peer's next pairing.

        The result also names this host so a caller that received the code over
        an authenticated side channel (SSH) can confirm which host issued it.
        """

        _exact_fields(params, {"ttlSeconds"})
        ttl_seconds = params.get("ttlSeconds")
        if ttl_seconds is None:
            code, expires_at = self.state.create_pairing_code()
        else:
            code, expires_at = self.state.create_pairing_code(ttl_seconds)
        return {
            "code": code,
            "expiresAt": expires_at,
            "hostId": self.host_id,
            "fingerprint": self.identity.certificate.fingerprint,
        }

    def enrollment_remember(self, params: Mapping[str, Any]) -> dict[str, object]:
        """Store a peer's one-time credential only in local broker state."""

        _exact_fields(params, {"hostId", "fingerprint", "code"}, {"hostId", "fingerprint", "code"})
        peer_host_id = _identifier(params["hostId"])
        fingerprint = params["fingerprint"]
        code = params["code"]
        if not _fingerprint(fingerprint) or not isinstance(code, str):
            raise BrokerError.invalid_request()
        candidate = self._find_candidate(
            peer_host_id,
            fingerprint=fingerprint,
        )
        self.state.remember_pairing_code(
            peer_host_id=candidate.host_id,
            fingerprint=candidate.fingerprint,
            code=code,
        )
        return {
            "hostId": candidate.host_id,
            "fingerprint": candidate.fingerprint,
            "status": "ready",
        }

    def grants_list(self, params: Mapping[str, Any]) -> dict[str, object]:
        _exact_fields(params, {"hostId"}, {"hostId"})
        peer_host_id = _identifier(params["hostId"])
        if self.state.pairing_device_bound(peer_host_id):
            raise BrokerError.conflict("Device pairing scope controls access for this host")
        relationship = self.state.relationship(peer_host_id)
        if relationship is None:
            raise BrokerError.not_found()
        return {
            "hostId": peer_host_id,
            "revision": relationship.grant_revision,
            "data": [grant.public_dict() for grant in self.state.current_grants(peer_host_id)],
        }

    def grant_set(self, params: Mapping[str, Any]) -> dict[str, object]:
        """Set owner-authorized inbound grants locally, never on the other peer."""

        _exact_fields(
            params,
            {"hostId", "scopes", "workspaceId", "threadId", "expiresAt"},
            {"hostId", "scopes"},
        )
        peer_host_id = _identifier(params["hostId"])
        if self.state.pairing_device_bound(peer_host_id):
            raise BrokerError.conflict("Device pairing scope controls access for this host")
        self._paired_relationship(peer_host_id)
        scopes = params["scopes"]
        if (
            not isinstance(scopes, list)
            or not scopes
            or len(scopes) > 5
            or any(
                scope
                not in {
                    "discovery",
                    "workspaceRead",
                    "sessionRead",
                    "sessionWrite",
                    "cancellation",
                }
                for scope in scopes
            )
        ):
            raise BrokerError.invalid_request()
        workspace_id = _optional_identifier(params.get("workspaceId"))
        thread_id = _optional_identifier(params.get("threadId"))
        expires_at = params.get("expiresAt")
        if expires_at is not None and (
            not isinstance(expires_at, int) or isinstance(expires_at, bool)
        ):
            raise BrokerError.invalid_request()
        grants = tuple(
            Grant(
                scope=scope,
                workspace_id=workspace_id,
                thread_id=thread_id,
                expires_at=expires_at,
            )
            for scope in sorted(set(scopes))
        )
        revision = self.state.next_grant_revision(peer_host_id)
        self.state.replace_grants(
            peer_host_id=peer_host_id,
            revision=revision,
            grants=grants,
            actor_host_id=self.identity.host_id,
        )
        return {
            "hostId": peer_host_id,
            "revision": revision,
            "data": [grant.public_dict() for grant in grants],
        }

    def suspend(self, params: Mapping[str, Any]) -> dict[str, object]:
        return self._lifecycle(params, action="suspend")

    def revoke(self, params: Mapping[str, Any]) -> dict[str, object]:
        return self._lifecycle(params, action="revoke")

    def remove(self, params: Mapping[str, Any]) -> dict[str, object]:
        transport = self._client.gui_transport
        with transport._lock if transport is not None else nullcontext():
            return self._lifecycle(params, action="remove")

    def rotate(self, params: Mapping[str, Any]) -> dict[str, object]:
        return self._lifecycle(params, action="rotate")

    def peer_read(self, method: str, params: Mapping[str, Any]) -> dict[str, Any]:
        """Route only Stage 4 read methods to a selected paired peer."""

        if method not in {"workspace/list", "session/list", "session/search"}:
            raise BrokerError.not_found()
        if not isinstance(params, Mapping) or "hostId" not in params:
            raise BrokerError.invalid_request()
        peer_host_id = _identifier(params["hostId"])
        peer_params = dict(params)
        peer_params.pop("hostId")
        if peer_host_id == self.host_id:
            raise BrokerError.conflict()
        relationship = self._paired_relationship(peer_host_id)
        response = self._client.operation(
            _peer_from_relationship(relationship),
            method,
            peer_params,
            timeout_seconds=PEER_IO_TIMEOUT_SECONDS,
        )
        _assert_peer_projection(response)
        return dict(response)

    def peer_session(
        self, method: str, peer_host_id: str, params: Mapping[str, Any]
    ) -> dict[str, Any]:
        """Route one fixed Stage 5 operation without forwarding host selectors."""

        if method not in SESSION_OPERATIONS:
            raise BrokerError.not_found()
        peer_host_id = _identifier(peer_host_id)
        peer_params = validate_session_params(method, params)
        relationship = self._paired_relationship(peer_host_id)
        timeout_seconds = PEER_IO_TIMEOUT_SECONDS
        if method == "session/start":
            timeout_seconds = _SESSION_START_TIMEOUT_SECONDS
        elif method == "session/wait":
            timeout_seconds = float(peer_params["timeoutSeconds"]) + 5.0
        response = self._client.operation(
            _peer_from_relationship(relationship),
            method,
            peer_params,
            timeout_seconds=timeout_seconds,
        )
        result = validate_session_result(
            method,
            response,
            self.config.limits.max_result_bytes,
        )
        hostname = self._peer_hostname(relationship)
        if hostname is not None:
            result["hostName"] = hostname
        return result

    def _peer_hostname(self, relationship: Relationship) -> str | None:
        return self._cached_hostname(relationship.peer_host_id)

    def peer_message(
        self, source: MessageSource, submission: MessageSubmission
    ) -> dict[str, Any]:
        """Route a message only after fixed peer capability negotiation."""

        if (
            source.host_id != self.host_id
            or submission.target.host_id == self.host_id
            or submission.message_id is None
            or submission.correlation_id is None
        ):
            raise BrokerError.invalid_request()
        relationship = self._paired_relationship(submission.target.host_id)
        peer = _peer_from_relationship(relationship)
        self._negotiate_message(peer, relationship)
        response = self._client.operation(
            peer,
            MESSAGE_OPERATION,
            peer_message_params(source, submission),
            timeout_seconds=PEER_IO_TIMEOUT_SECONDS,
        )
        return validate_message_receipt(
            response, self.config.limits.max_result_bytes
        )

    def handle_peer_request(
        self, frame: Mapping[str, Any], certificate: CertificateMaterial
    ) -> dict[str, Any]:
        """Verify a TLS-pinned signed frame before dispatching a peer request."""

        try:
            request = _parse_request(frame, certificate, self.state)
        except BrokerError as error:
            try:
                self.state.record_audit(
                    actor_host_id=certificate.host_id,
                    peer_host_id=certificate.host_id,
                    action="peer.invalid",
                    scope=None,
                    result="denied",
                    reason=error.code.value,
                )
            except BrokerError:
                pass
            return self.error_response(
                request_id=_request_id_or_empty(
                    frame.get("requestId") if isinstance(frame, Mapping) else None
                ),
                error=error,
            )
        source = request["from"]
        source_host_id = source["hostId"]
        try:
            if not self._certificate_allowed(certificate):
                raise BrokerError.unauthorized()
            kind = request["kind"]
            admission: ReadAdmission | None = None
            if kind == "operation":
                result, admission = self._handle_operation(request, certificate)
            elif kind == "pairing":
                result = self._handle_pairing(request, certificate)
            elif kind == "grant":
                result = self._handle_grant(request, certificate)
            elif kind == "lifecycle":
                result = self._handle_lifecycle(request, certificate)
            else:
                raise BrokerError.invalid_request()
            if admission is not None:
                return self.state.finalize_admission(
                    admission,
                    action=f"peer.{kind}",
                    response_factory=lambda: _signed_response(
                        self.identity,
                        request_id=request["requestId"],
                        result={"status": "ok", "data": result},
                    ),
                )
            self.state.record_audit(
                actor_host_id=source_host_id,
                peer_host_id=source_host_id,
                action=f"peer.{kind}",
                scope=_request_scope(request),
                result="ok",
                reason=None,
            )
            return _signed_response(
                self.identity,
                request_id=request["requestId"],
                result={"status": "ok", "data": result},
            )
        except BrokerError as error:
            self._record_denial(source_host_id, request, error)
            return self.error_response(request_id=request["requestId"], error=error)

    def handle_bootstrap_pairing_request(
        self, frame: Mapping[str, Any]
    ) -> dict[str, Any]:
        """Accept one pairing request from an unpaired peer."""

        request_id = _request_id_or_empty(
            frame.get("requestId") if isinstance(frame, Mapping) else None
        )
        try:
            payload = frame.get("payload") if isinstance(frame, Mapping) else None
            if not isinstance(payload, Mapping):
                raise BrokerError.invalid_request()
            source_certificate = payload.get("sourceCertificate")
            if not isinstance(source_certificate, str):
                raise BrokerError.invalid_request()
            certificate = certificate_material(source_certificate.encode("ascii"))
            request = _parse_request(frame, certificate, self.state)
            if request["kind"] != "pairing":
                raise BrokerError.invalid_request()
            source_host_id = request["from"]["hostId"]
            result = self._handle_pairing(request, certificate, bootstrap=True)
            self.state.record_audit(
                actor_host_id=source_host_id,
                peer_host_id=source_host_id,
                action="peer.pairing.bootstrap",
                scope=None,
                result="ok",
                reason=None,
            )
            return _signed_response(
                self.identity,
                request_id=request["requestId"],
                result={"status": "ok", "data": result},
            )
        except (BrokerError, UnicodeError) as error:
            broker_error = (
                error if isinstance(error, BrokerError) else BrokerError.invalid_request()
            )
            return self.error_response(request_id=request_id, error=broker_error)

    def error_response(self, *, request_id: str, error: BrokerError) -> dict[str, Any]:
        return _signed_response(
            self.identity,
            request_id=request_id or "req_error",
            result={
                "status": "error",
                "error": {
                    "code": error.code.value,
                    "retryable": error.retryable,
                },
            },
        )

    def _handle_operation(
        self, request: Mapping[str, Any], certificate: CertificateMaterial
    ) -> tuple[dict[str, Any], ReadAdmission | None]:
        operation = request["operation"]
        params = request["params"]
        source = request["from"]
        source_host_id = source["hostId"]
        if operation == "host/describe":
            _exact_fields(params, set())
            return self._describe(), None
        if operation == MESSAGE_OPERATION:
            with self._work_admission.admit():
                messages = self._message_service
                if messages is None:
                    raise BrokerError.unavailable()
                message_source, message = validate_peer_message(
                    params, self.config.limits.max_message_bytes
                )
                if message_source.host_id != source_host_id:
                    raise BrokerError.unauthorized()
                scope = (
                    "cancellation"
                    if message.delivery == DELIVERY_INTERRUPT
                    else "sessionWrite"
                )
                admission = self.state.admit_write(
                    peer_host_id=source_host_id,
                    certificate_fingerprint=certificate.fingerprint,
                    scope=scope,
                )
                return (
                    messages.receive_peer(
                        source_host_id,
                        params,
                        admission.policy,
                        lambda: self.state.validate_admission(admission),
                    ),
                    admission,
                )
        if operation in SESSION_OPERATIONS:
            with self._work_admission.admit():
                sessions = self._session_operations
                if sessions is None:
                    raise BrokerError.unavailable()
                peer_params = validate_session_params(operation, params)
                if operation in {
                    "session/attach",
                    "session/read",
                    "session/status",
                    "session/wait",
                }:
                    admission = self.state.admit_read(
                        peer_host_id=source_host_id,
                        certificate_fingerprint=certificate.fingerprint,
                        scope="sessionRead",
                    )
                else:
                    scope = (
                        "cancellation"
                        if operation == "session/cancel"
                        else "sessionWrite"
                    )
                    admission = self.state.admit_write(
                        peer_host_id=source_host_id,
                        certificate_fingerprint=certificate.fingerprint,
                        scope=scope,
                    )
                return (
                    sessions.handle(
                        source_host_id,
                        operation,
                        peer_params,
                        admission.policy,
                        lambda: self.state.validate_admission(admission),
                    ),
                    admission,
                )
        if operation not in {"workspace/list", "session/list", "session/search"}:
            raise BrokerError.not_found()
        scope = "workspaceRead" if operation == "workspace/list" else "sessionRead"
        admission = self.state.admit_read(
            peer_host_id=source_host_id,
            certificate_fingerprint=certificate.fingerprint,
            scope=scope,
        )
        if operation == "workspace/list":
            _exact_fields(params, set())
            return self._peer_workspace_list(admission.policy), admission
        if operation == "session/list":
            _exact_fields(params, {"cursor", "limit"})
            return self._peer_sessions_list(admission.policy, params), admission
        _exact_fields(params, {"query", "cursor", "limit"}, {"query"})
        return self._peer_sessions_search(admission.policy, params), admission

    def _handle_pairing(
        self,
        request: Mapping[str, Any],
        certificate: CertificateMaterial,
        *,
        bootstrap: bool = False,
    ) -> dict[str, Any]:
        source = request["from"]
        source_host_id = source["hostId"]

        request_payload = request.get("payload")
        if not isinstance(request_payload, Mapping):
            raise BrokerError.invalid_request()
        action = request_payload.get("action")
        if action == "pair":
            fields = {
                "action",
                "targetHostId",
                "sourceEndpoint",
                "pairingId",
                "expiresAt",
            }
            if bootstrap:
                fields |= {"sourceCertificate"}
                if "enrollmentCode" in request_payload:
                    fields.add("enrollmentCode")
            payload = _payload(request, fields)
            if payload["targetHostId"] != self.host_id:
                raise BrokerError.invalid_request()
            pairing_id, expires_at = _pairing_metadata(payload)
            source_endpoint = PeerEndpoint.parse(payload["sourceEndpoint"]).value
            if bootstrap and "enrollmentCode" in payload:
                relationship = self.state.accept_pair_with_code(
                    peer_host_id=source_host_id,
                    certificate=certificate,
                    endpoint=source_endpoint,
                    code=payload["enrollmentCode"],
                )
                return {"status": "paired", "relationship": relationship.public_dict()}
            relationship = self.state.begin_pair(
                peer_host_id=source_host_id,
                certificate=certificate,
                endpoint=source_endpoint,
                direction="inbound",
                pairing_id=pairing_id,
                expires_at=expires_at,
            )
            return {"status": "pending", "relationship": relationship.public_dict()}

        if bootstrap:
            raise BrokerError.invalid_request()
        payload = _payload(
            request,
            {"action", "targetHostId", "pairingId"},
        )
        if payload["targetHostId"] != self.host_id:
            raise BrokerError.invalid_request()
        pairing_id = _pairing_id(payload["pairingId"])
        if action == "accept":
            relationship = self.state.complete_pair(
                peer_host_id=source_host_id,
                certificate=certificate,
                pairing_id=pairing_id,
            )
            return {"status": "paired", "relationship": relationship.public_dict()}
        if action == "reject":
            self.state.discard_pending_pairing(
                peer_host_id=source_host_id, pairing_id=pairing_id
            )
            return {"status": "rejected"}
        raise BrokerError.invalid_request()

    def _handle_grant(
        self, request: Mapping[str, Any], certificate: CertificateMaterial
    ) -> dict[str, Any]:
        raise BrokerError.unauthorized()

    def _handle_lifecycle(
        self, request: Mapping[str, Any], certificate: CertificateMaterial
    ) -> dict[str, Any]:
        payload = _payload(request, {"action", "targetHostId"})
        if payload["targetHostId"] != self.host_id:
            raise BrokerError.invalid_request()
        source = request["from"]
        source_host_id = source["hostId"]
        self._authorize_lifecycle_source(source_host_id, certificate)
        action = payload["action"]
        if action == "suspend":
            relationship = self.state.set_status(
                peer_host_id=source_host_id,
                status="suspended",
                actor_host_id=source_host_id,
            )
            self._detach_peer(source_host_id)
            return {"status": relationship.status}
        if action in {"revoke", "rotate"}:
            relationship = self.state.set_status(
                peer_host_id=source_host_id,
                status="revoked" if action == "revoke" else "suspended",
                actor_host_id=source_host_id,
            )
            self._detach_peer(source_host_id)
            return {"status": relationship.status}
        if action == "remove":
            self.remove_local(source_host_id)
            return {"status": "removed"}
        raise BrokerError.invalid_request()

    def _describe(self) -> dict[str, Any]:
        value: dict[str, Any] = {
            "hostId": self.host_id,
            "hostname": _hostname(),
            "protocol": PROTOCOL,
            "protocolVersion": PROTOCOL_VERSION,
            "protocolMajor": PROTOCOL_MAJOR,
            "protocolMinor": PROTOCOL_MINOR,
            "fingerprint": self.identity.certificate.fingerprint,
            "capabilities": [
                "workspaceRead",
                "sessionRead",
                "sessionWrite",
                "cancellation",
                MESSAGE_CAPABILITY,
            ],
        }
        if self._server is not None:
            value["endpoint"] = self._server.endpoint
        return value

    def _peer_workspace_list(self, policy: GrantPolicy) -> dict[str, Any]:
        workspaces = self.catalog.workspaces.snapshot()
        data = [
            {
                **item,
                "projects": [
                    name for name in item.get("projects", [])
                    if policy.permits_project(item["workspaceId"], name)
                    and policy.permits_path(
                        workspaces.get(item["workspaceId"]).root / name
                    )
                ],
            }
            for item in self.catalog.workspace_list()
            if isinstance(item, Mapping)
            and isinstance(item.get("workspaceId"), str)
            and policy.permits_workspace(item["workspaceId"])
        ]
        return {"data": data}

    def _peer_sessions_list(
        self, policy: GrantPolicy, params: Mapping[str, Any]
    ) -> dict[str, Any]:
        page = self.catalog.list_sessions(
            cursor=params.get("cursor"),
            limit=params.get("limit"),
        ).to_dict()
        return _project_session_page(page, self.catalog.workspaces.snapshot(), policy)

    def _peer_sessions_search(
        self, policy: GrantPolicy, params: Mapping[str, Any]
    ) -> dict[str, Any]:
        page = self.catalog.search_sessions(
            params["query"],
            cursor=params.get("cursor"),
            limit=params.get("limit"),
        ).to_dict()
        return _project_search_page(page, self.catalog.workspaces.snapshot(), policy)

    def _find_candidate(
        self,
        host_id: str,
        *,
        fingerprint: str | None,
    ) -> DiscoveredPeer:
        candidate = self._candidates.get(host_id)
        if (
            candidate is None
            or (fingerprint is not None and candidate.fingerprint != fingerprint)
        ):
            raise BrokerError.not_found()
        return candidate

    def _certificate_for_candidate(self, candidate: DiscoveredPeer) -> CertificateMaterial:
        if candidate.certificate is None:
            raise BrokerError.not_found()
        return candidate.certificate

    def _peer_for_candidate(self, candidate: DiscoveredPeer) -> StaticPeer:
        return StaticPeer(
            endpoint=PeerEndpoint.parse(candidate.endpoint),
            certificate=self._certificate_for_candidate(candidate),
        )

    def _paired_relationship(self, peer_host_id: str) -> Relationship:
        relationship = self.state.relationship(peer_host_id)
        if relationship is None:
            raise BrokerError.not_found()
        if relationship.status != "paired":
            raise BrokerError.conflict()
        return relationship

    def _source_endpoint_for(self, target: PeerEndpoint) -> str:
        if self._server is None:
            raise BrokerError.unavailable()
        listener_config = self.config.peer_listener
        if listener_config is not None and listener_config.advertised_endpoint is not None:
            return PeerEndpoint.parse(listener_config.advertised_endpoint).value
        listener = PeerEndpoint.parse(self._server.endpoint)
        family = socket.AF_INET6 if ":" in target.host else socket.AF_INET
        try:
            with socket.socket(family, socket.SOCK_DGRAM) as probe:
                probe.connect((target.host, target.port))
                source_host = probe.getsockname()[0]
        except OSError as error:
            raise BrokerError.unavailable() from error
        try:
            source_address = ipaddress.ip_address(source_host)
        except ValueError as error:
            raise BrokerError.unavailable() from error
        if source_address.is_unspecified:
            raise BrokerError.unavailable()
        if source_address.is_loopback:
            try:
                target_address = ipaddress.ip_address(target.host)
            except ValueError as error:
                raise BrokerError.unavailable() from error
            if not target_address.is_loopback:
                raise BrokerError.unavailable()
        return PeerEndpoint(host=source_host, port=listener.port).value

    def _discovery_endpoints(
        self, query_host: str
    ) -> tuple[PeerEndpoint, PeerEndpoint] | None:
        if self._server is None or self._pairing_server is None:
            return None
        listener_config = self.config.peer_listener
        if listener_config is not None and listener_config.advertised_endpoint is not None:
            advertised_pairing_endpoint = (
                listener_config.advertised_pairing_endpoint
            )
            if advertised_pairing_endpoint is None:
                raise BrokerError.invalid_request()
            return (
                PeerEndpoint.parse(listener_config.advertised_endpoint),
                PeerEndpoint.parse(advertised_pairing_endpoint),
            )
        endpoint = PeerEndpoint.parse(self._server.endpoint)
        pairing_endpoint = PeerEndpoint.parse(self._pairing_server.endpoint)
        try:
            source_host = PeerEndpoint.parse(
                self._source_endpoint_for(
                    PeerEndpoint(host=query_host, port=endpoint.port)
                )
            ).host
        except BrokerError:
            return None
        return (
            PeerEndpoint(host=source_host, port=endpoint.port),
            PeerEndpoint(host=source_host, port=pairing_endpoint.port),
        )

    def _discovery_capabilities(self) -> frozenset[str]:
        return frozenset(
            {
                "workspaceRead",
                "sessionRead",
                "sessionWrite",
                "cancellation",
                MESSAGE_CAPABILITY,
            }
        )


    def _certificate_allowed(self, certificate: CertificateMaterial) -> bool:
        if self.state.is_credential_tombstoned(certificate):
            return False
        transport = self._client.gui_transport
        if transport is not None and not transport.authorized(certificate.host_id):
            return False
        if any(
            peer.certificate.fingerprint == certificate.fingerprint
            for peer in self._static_peers
        ):
            return True
        return any(
            relationship.certificate.fingerprint == certificate.fingerprint
            for relationship in self.state.relationships()
            if relationship.status in {"pending", "paired", "suspended"}
        )

    def _authorize_lifecycle_source(
        self, source_host_id: str, certificate: CertificateMaterial
    ) -> None:
        relationship = self.state.relationship(source_host_id)
        if (
            relationship is None
            or relationship.status not in {"paired", "suspended", "revoked"}
            or not secrets.compare_digest(
                relationship.certificate.fingerprint, certificate.fingerprint
            )
        ):
            raise BrokerError.unauthorized()

    def _lifecycle(self, params: Mapping[str, Any], *, action: str) -> dict[str, object]:
        _exact_fields(params, {"hostId"}, {"hostId"})
        peer_host_id = _identifier(params["hostId"])
        relationship = self.state.relationship(peer_host_id)
        if relationship is None:
            if action == "remove":
                self.remove_local(peer_host_id)
                return {"hostId": peer_host_id, "status": "removed", "propagated": False}
            raise BrokerError.not_found()
        if action == "remove":
            self.state.remove(peer_host_id=peer_host_id, actor_host_id=self.host_id)
            # The describe-verified entry has no pairing endpoint, so it cannot
            # be paired again; the next announcement or scan repopulates it.
            self._candidates.pop(peer_host_id, None)
            self._presence.forget(peer_host_id)
            if self._client.gui_transport is not None:
                self._client.gui_transport.revoke_bindings(peer_host_id)
        else:
            status = "revoked" if action == "revoke" else "suspended"
            self.state.set_status(
                peer_host_id=peer_host_id,
                status=status,
                actor_host_id=self.host_id,
            )
        self._detach_peer(peer_host_id)
        propagated = False
        try:
            self._client.control(
                _peer_from_relationship(relationship),
                "lifecycle",
                {"action": action, "targetHostId": peer_host_id},
                timeout_seconds=PEER_IO_TIMEOUT_SECONDS,
            )
            propagated = True
        except BrokerError:
            pass
        finally:
            if action == "remove" and self._client.gui_transport is not None:
                self._client.gui_transport.forget(peer_host_id)
        return {
            "hostId": peer_host_id,
            "status": "removed" if action == "remove" else status,
            "propagated": propagated,
        }

    def remove_local(self, peer_host_id: str) -> None:
        transport = self._client.gui_transport
        with transport._lock if transport is not None else nullcontext():
            if self.state.relationship(peer_host_id) is not None:
                self.state.remove(peer_host_id=peer_host_id, actor_host_id=self.host_id)
            self._detach_peer(peer_host_id)
            self._candidates.pop(peer_host_id, None)
            self._presence.forget(peer_host_id)
            if transport is not None:
                transport.revoke_bindings(peer_host_id)
                transport.forget(peer_host_id)

    def _detach_peer(self, peer_host_id: str) -> None:
        sessions = self._session_operations
        if sessions is not None:
            sessions.detach_peer(peer_host_id)

    def _negotiate_message(
        self, peer: StaticPeer, relationship: Relationship
    ) -> None:
        response = self._client.operation(
            peer,
            "host/describe",
            {},
            timeout_seconds=PEER_IO_TIMEOUT_SECONDS,
        )
        candidate = _discovered_peer(response, peer)
        if (
            candidate.host_id != relationship.peer_host_id
            or candidate.protocol_major != PROTOCOL_MAJOR
        ):
            raise BrokerError.unauthorized()
        if (
            candidate.protocol_minor < PROTOCOL_MINOR
            or MESSAGE_CAPABILITY not in candidate.capabilities
        ):
            raise BrokerError.unavailable()

    def _record_denial(
        self, source_host_id: str, request: Mapping[str, Any], error: BrokerError
    ) -> None:
        try:
            self.state.record_audit(
                actor_host_id=source_host_id,
                peer_host_id=source_host_id,
                action=f"peer.{request.get('kind', 'invalid')}",
                scope=_request_scope(request),
                result="denied",
                reason=error.code.value,
            )
        except BrokerError:
            return

    def _record_local_review(self, action: str, result: str) -> None:
        self.state.record_audit(
            actor_host_id=self.host_id,
            peer_host_id=None,
            action=action,
            scope=None,
            result=result,
            reason=None,
        )


def _static_peers(values: tuple[StaticPeerConfig, ...]) -> tuple[StaticPeer, ...]:
    peers: list[StaticPeer] = []
    seen: set[tuple[str, str]] = set()
    for value in values:
        peer = StaticPeer(
            endpoint=PeerEndpoint.parse(value.endpoint),
            certificate=load_certificate(value.certificate_path),
        )
        key = (peer.endpoint.value, peer.certificate.fingerprint)
        if key in seen:
            raise BrokerError.invalid_request()
        seen.add(key)
        peers.append(peer)
    return tuple(peers)


def _optional_review_reason(value: Any) -> None:
    if value is not None and (
        not isinstance(value, str) or len(value.encode("utf-8")) > 1_024
    ):
        raise BrokerError.invalid_request()


def _project_session_page(
    page: Mapping[str, Any],
    workspaces: Any,
    policy: GrantPolicy,
) -> dict[str, Any]:
    data = page.get("data")
    if not isinstance(data, list):
        raise BrokerError.internal()
    projected: list[dict[str, Any]] = []
    for item in data:
        projection = _project_session(item, workspaces, policy)
        if projection is not None:
            projected.append(projection)
    return {"data": projected, "nextCursor": page.get("nextCursor")}


def _project_search_page(
    page: Mapping[str, Any],
    workspaces: Any,
    policy: GrantPolicy,
) -> dict[str, Any]:
    data = page.get("data")
    if not isinstance(data, list):
        raise BrokerError.internal()
    projected: list[dict[str, Any]] = []
    for item in data:
        if not isinstance(item, Mapping):
            continue
        thread = _project_session(item.get("thread"), workspaces, policy)
        if thread is None:
            continue
        snippet = item.get("snippet", "")
        if not isinstance(snippet, str):
            snippet = ""
        projected.append({"thread": thread, "snippet": snippet})
    return {"data": projected, "nextCursor": page.get("nextCursor")}


def _project_session(
    value: Any,
    workspaces: Any,
    policy: GrantPolicy,
) -> dict[str, Any] | None:
    if not isinstance(value, Mapping):
        return None
    thread_id = value.get("threadId")
    cwd = value.get("cwd")
    if not isinstance(thread_id, str) or not isinstance(cwd, str):
        return None
    workspace = workspaces.workspace_for_path(cwd)
    if (
        workspace is None
        or not policy.permits_session(workspace.workspace_id, thread_id)
        or not policy.permits_path(cwd)
    ):
        return None
    return {
        key: item
        for key, item in value.items()
        if key in {"hostId", "threadId", "isRunning", "lastActivity", "summary"}
    }


def _assert_peer_projection(value: Mapping[str, Any]) -> None:
    def visit(item: Any) -> None:
        if isinstance(item, Mapping):
            for key, child in item.items():
                if key in {"cwd", "path", "root", "certificate", "certificatePath"}:
                    raise BrokerError.internal()
                visit(child)
        elif isinstance(item, list):
            for child in item:
                visit(child)

    visit(value)


def _discovered_peer(response: Mapping[str, Any], peer: StaticPeer) -> DiscoveredPeer:
    required = {
        "hostId",
        "hostname",
        "protocol",
        "protocolVersion",
        "fingerprint",
        "capabilities",
    }
    allowed = required | {"endpoint", "protocolMajor", "protocolMinor"}
    if not required.issubset(response) or set(response) - allowed:
        raise BrokerError.invalid_request()
    protocol_major = response.get("protocolMajor", response["protocolVersion"])
    protocol_minor = response.get("protocolMinor", 0)
    if (
        response["protocol"] != PROTOCOL
        or response["protocolVersion"] != protocol_major
        or not isinstance(protocol_major, int)
        or isinstance(protocol_major, bool)
        or protocol_major != PROTOCOL_MAJOR
        or not isinstance(protocol_minor, int)
        or isinstance(protocol_minor, bool)
        or protocol_minor < 0
    ):
        raise BrokerError.invalid_request()
    host_id = _identifier(response["hostId"])
    hostname = response["hostname"]
    if not _hostname_is_valid(hostname):
        raise BrokerError.invalid_request()
    if host_id != peer.certificate.host_id:
        raise BrokerError.unauthorized()
    fingerprint = response["fingerprint"]
    if (
        not _fingerprint(fingerprint)
        or not secrets.compare_digest(fingerprint, peer.certificate.fingerprint)
    ):
        raise BrokerError.unauthorized()
    # The host reports the address it is bound to, which is a wildcard such as
    # 0.0.0.0 behind a port mapping. The endpoint we reached it on is the one
    # that works.
    endpoint = peer.endpoint.value
    capabilities = response["capabilities"]
    if (
        not isinstance(capabilities, list)
        or len(capabilities) > 32
        or any(not isinstance(capability, str) for capability in capabilities)
    ):
        raise BrokerError.invalid_request()
    capability_names = frozenset(capabilities)
    if any(
        not capability
        or len(capability) > 64
        or any(character.isspace() or ord(character) < 33 for character in capability)
        for capability in capability_names
    ):
        raise BrokerError.invalid_request()
    return DiscoveredPeer(
        host_id=host_id,
        hostname=hostname,
        endpoint=endpoint,
        fingerprint=fingerprint,
        protocol_major=protocol_major,
        protocol_minor=protocol_minor,
        capabilities=capability_names,
        certificate=peer.certificate,
    )


def _discovered_lan_peer(record: DiscoveryCandidate) -> DiscoveredPeer:
    return DiscoveredPeer(
        host_id=record.host_id,
        hostname=record.hostname,
        endpoint=record.endpoint.value,
        fingerprint=record.fingerprint,
        protocol_major=record.protocol_major,
        protocol_minor=record.protocol_minor,
        capabilities=record.capabilities,
        pairing_endpoint=record.pairing_endpoint,
    )


def _hostname() -> str:
    hostname = host_hostname()
    if not _hostname_is_valid(hostname):
        raise BrokerError.unavailable()
    return hostname


def _hostname_is_valid(value: object) -> bool:
    return (
        isinstance(value, str)
        and bool(value)
        and len(value.encode("utf-8")) <= 255
        and not any(character.isspace() for character in value)
    )


def _candidate_status(candidate: DiscoveredPeer, state: PeerState) -> str:
    relationship = state.relationship(candidate.host_id)
    if (
        relationship is None
        or relationship.certificate.fingerprint != candidate.fingerprint
    ):
        return "unpaired"
    return relationship.status


def _pairing_metadata(payload: Mapping[str, Any]) -> tuple[str, int]:
    pairing_id = _pairing_id(payload["pairingId"])
    expires_at = payload["expiresAt"]
    now = int(time.time())
    if (
        not isinstance(expires_at, int)
        or isinstance(expires_at, bool)
        or not now < expires_at <= now + 600
    ):
        raise BrokerError.invalid_request()
    return pairing_id, expires_at


def _pairing_id(value: object) -> str:
    if (
        not isinstance(value, str)
        or not 16 <= len(value) <= 256
        or any(character.isspace() or ord(character) < 33 for character in value)
    ):
        raise BrokerError.invalid_request()
    return value


def _peer_from_relationship(relationship: Relationship) -> StaticPeer:
    return StaticPeer(
        endpoint=PeerEndpoint.parse(relationship.endpoint),
        certificate=relationship.certificate,
    )


def _request_scope(request: Mapping[str, Any]) -> str | None:
    operation = request.get("operation")
    if operation == "workspace/list":
        return "workspaceRead"
    if operation in {
        "session/list",
        "session/search",
        "session/attach",
        "session/read",
        "session/status",
        "session/wait",
    }:
        return "sessionRead"
    if operation == "session/cancel":
        return "cancellation"
    if operation == MESSAGE_OPERATION:
        params = request.get("params")
        if isinstance(params, Mapping) and params.get("delivery") == DELIVERY_INTERRUPT:
            return "cancellation"
        return "sessionWrite"
    if operation in SESSION_OPERATIONS:
        return "sessionWrite"
    return None
