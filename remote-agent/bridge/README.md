# Untrusted NAT bridge

```text
native app -- pinned host TLS + device certificate --> sendnix:50001
                                                       |
host:127.0.0.1:50001 <-- raw TCP <-- outbound WSS/mTLS :443 --+
                                              nginx -- private Unix socket -- relay
```

The relay forwards bytes; it never terminates the app's TLS. Pair the app
with the real host over a trusted out-of-band channel before using the relay.
The app generates its own identity in Keychain; no iOS/macOS trust profile is
needed. Pairing must bind the host certificate pin, bridge URL and device
enrollment permission. Ordinary browsers are not supported by this pairing flow.

There are two independent identities: the connector's transport certificate
admits a host to the relay; the app's paired device certificate authorizes access at
the real Host GUI. Outer mTLS alone does **not** protect content from sendnix.
Only pinned, end-to-end host TLS and host-side device authorization do.
Never terminate the native app's host TLS or add proxy-protocol headers.
The outer connector mTLS may terminate at the restricted nginx route below;
the native app's inner TLS remains opaque.

## Transport certificates (trusted offline machine)

Use OpenSSL 3. Keep the signing key off sendnix. These certificates are only
for bridge transport, not Host GUI TLS or device enrollment.
The `server.crt`/`server.key` steps are needed only for direct relay mTLS;
nginx uses its existing public HTTPS certificate.

```sh
umask 077
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
  -keyout bridge-ca.key -out bridge-ca.crt -days 3650 \
  -subj '/CN=Xedoc bridge transport CA' \
  -addext 'basicConstraints=critical,CA:TRUE' \
  -addext 'keyUsage=critical,keyCertSign,cRLSign'
openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
  -keyout server.key -out server.csr -subj '/CN=sendnix.de'
printf '%s\n' 'basicConstraints=critical,CA:FALSE' \
  'keyUsage=critical,digitalSignature' 'extendedKeyUsage=serverAuth' \
  'subjectAltName=DNS:sendnix.de' > server.ext
openssl x509 -req -in server.csr -CA bridge-ca.crt -CAkey bridge-ca.key \
  -CAcreateserial -out server.crt -days 90 -extfile server.ext
openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
  -keyout host.key -out host.csr -subj '/CN=xedoc-host-1'
printf '%s\n' 'basicConstraints=critical,CA:FALSE' \
  'keyUsage=critical,digitalSignature' 'extendedKeyUsage=clientAuth' > host.ext
openssl x509 -req -in host.csr -CA bridge-ca.crt -CAkey bridge-ca.key \
  -CAcreateserial -out host.crt -days 90 -extfile host.ext
```

For additional hosts, issue separate clientAuth certificates and keys.
Possession of any admitted connector certificate permits claiming any free port
in the allowed range; this is not per-host port authorization. Endpoint pinning
prevents a substituted host from impersonating the paired host.

## Relay deployment

The production compose configuration shares the existing nginx listener on
443; it does not bind or replace that listener or other websites. Copy
`compose.yaml`, `Dockerfile`, and `relay.py` to the relay deployment directory.
Copy only the public transport CA to
`/etc/nginx/certs/xedoc-bridge-ca.crt`. Never copy `bridge-ca.key`, `host.key`,
Host GUI TLS keys, app identity keys or pairing invites to sendnix.
The relay container needs no certificates or private keys in this mode.

The existing nginx container must have its host paths `/etc/nginx/vhost.d`
and `/etc/nginx/certs` mounted at the same paths and run with group 101.
Provision the shared socket directory for relay UID 65532 and nginx GID 101:

```sh
sudo install -d -o 65532 -g 101 -m 750 /etc/nginx/vhost.d/xedoc-bridge-run
sudo chmod 644 /etc/nginx/certs/xedoc-bridge-ca.crt
docker compose up -d --build
```

Inspect and back up the existing `/etc/nginx/vhost.d/sendnix.de` include
before appending `nginx.conf` in its HTTPS server context. Preserve existing
locations. Check nginx configuration before reloading it. `ssl_verify_client
optional` leaves ordinary clients without certificates able to use existing
websites; `/v1/bridge/` alone requires successful certificate verification.
nginx overwrites the forwarded certificate header with its verified TLS peer
certificate. The relay trusts that header **only over Unix sockets**, never
TCP. The socket is created mode 660 (umask 117) under the private directory;
only the relay and nginx identities may access it. Do not mount that directory
into unrelated containers or expose its socket via another proxy.

Allow incoming TCP 443 and the allocated ports 50001–50010 in the firewall.
There is no dashboard. The Python relay pins `aiohttp` to 3.14.5. Review
dependency and base-image upgrades explicitly.

This deployment replaces the old frps service; an unchanged frps relay cannot
accept this protocol. Deployment is a separate administrator action, not an
automatic host upgrade. Retain the existing transport CA and host credentials.
Close the obsolete inbound port 7000 after migration.

For a standalone relay without nginx, run `python -B relay.py` with
`server.crt`, `server.key`, and `bridge-ca.crt` readable under
`/etc/xedoc-bridge/`. It requires direct mTLS on 8443 (map public 443 to it).
Do not pass `--unix-socket` or publish an unencrypted TCP HTTP listener.

The host opens `wss://sendnix.de/v1/bridge/{port}/control` using its
transport certificate. After binding the public TCP port, the relay sends
`ready`. Each accepted TCP connection produces a single-use random nonce;
the host attaches at `/v1/bridge/{port}/data/{nonce}` using the same certificate.
Binary WebSocket frames carry only opaque TCP bytes. Identity comes from the
verified TLS peer certificate, either directly or asserted by the authorized
nginx process over its private socket. Only one public port may
be registered per certificate, and only one control connection per port.
The relay caps each port at 48 pending/active connections, expires unattached
connections after 15 seconds, and closes all streams when control disconnects.
Messages are capped at 64 KiB, TCP reads at 16 KiB, writes at 15 seconds,
and WebSocket heartbeats run every 20 seconds. Compression is disabled.

## NAT host

On macOS or Linux, provision the host's **own** transport certificate and key
and the public bridge CA through a trusted channel. The default paths are
`$XEDOC_HOME/bridge/transport/host.crt`, `host.key`, and `bridge-ca.crt`
(`XEDOC_HOME` defaults to `~/.xedoc`). Keep the transport CA signing key off the
host and relay. Do not reuse another host's private key.

Run setup on the host:

```sh
xedoc-remote-agentd device-pairing setup --bridge-origin https://sendnix.de:50002
```

Use `--transport-ca`, `--transport-cert`, and `--transport-key` for other
credential paths. Without `--bridge-origin`, setup keeps the host's configured
origin, or selects an apparently unused port for first-time setup.
Setup replaces legacy connector configuration with the built-in connector.

Setup activates the loopback-only Host GUI bridge and configures the app-server's
built-in HTTPS WebSocket connector. No separate `frpc` installation or service
is needed. It checks the public host certificate before reporting
ready. Missing credentials or a failed tunnel are an incomplete setup, not a
successful invitation. A persistent user service runs the app-server in
connector-only mode (LaunchAgent on macOS, systemd user service on Linux).
User services start at login; boot without login needs separate
administrator-managed daemon or systemd linger configuration.
The installer runs this setup for configured bridges and offers it as an
opt-in for first-time NAT access. Directly reachable hosts do not need it.
No inbound NAT port is required; the connector opens outbound HTTPS WebSockets
on TCP 443. This is still a reverse tunnel and requires IT approval; HTTPS
transport does not exempt it from network policy. Native apps continue to use
the existing public 50001–50010 ports.

### Optional SSH workaround for TLS inspection

TLS inspection breaks the connector's mTLS authentication and the paired
clients' certificate pins. Prefer an IT-managed **Do Not Inspect** exception for
the relay on TCP 443 and 50001–50010. Importing an inspection CA cannot repair
either authentication mechanism.

If company policy permits SSH forwarding, an explicitly enabled workaround
carries the existing TLS connections through SSH instead. It is **off by
default** and never activates automatically after a TLS failure:

```sh
xedoc-remote-agentd device-pairing setup \
  --bridge-origin https://sendnix.de:50001 \
  --ssh-destination root@sendnix.de \
  --ssh-agent-socket "$SSH_AUTH_SOCK"
```

Use this host's existing bridge origin, not another host's port. The connector
owns a loopback-only SOCKS5 listener on `127.0.0.1:17443`; use
`--ssh-proxy-port` with `--ssh-destination` if that port is occupied.
SSH runs inside the connector, not through an OS SSH subprocess. Specify a
resolved `user@hostname`; OpenSSH aliases, config files, and proxy commands are
not evaluated. The account must allow TCP forwarding. Authentication uses the
existing SSH agent, which may require its normal approval; private keys are
not copied. The socket defaults to `SSH_AUTH_SOCK` at setup time. For 1Password,
pass its agent socket path explicitly if that variable points elsewhere.
Use `--ssh-port` for a nonstandard SSH port and `--ssh-known-hosts` for a
nonstandard known-hosts file (default `~/.ssh/known_hosts`). The host key must
already be trusted in that file; unknown or changed keys fail closed.
Passwords, accepting new host keys, and executing remote shell commands are
not supported. The connector logs the SSH destination and proxy activation.
This is an auditable tunnel, not a way to hide traffic from endpoint controls.

The connector, desktop app, agent broker, and bridge readiness checks sharing
this `XEDOC_HOME` use the tunnel only for the configured relay's TCP 443 and
50001–50010. The public origins, TLS names, paired pins, device certificates,
and relay mTLS remain unchanged. Other destinations and direct LAN connections
are unaffected. The iOS app does not use this desktop-local SSH workaround.
An unavailable SSH tunnel fails closed; clients do not retry the intercepted
route. The SSH session ends when its owning connector stops.

Rerunning setup without SSH flags preserves the selected mode. To turn it off:

```sh
xedoc-remote-agentd device-pairing setup --disable-ssh-workaround
```

This restores the original transport; it will remain unavailable while TLS
inspection is incompatible. The workaround does not promise post-quantum
encryption: that depends on the negotiated algorithms.

Each public port is for one host, not shared by every host. In **File → Pair
Device…**, Xedoc checks `50001–50010` and suggests the first port that appears
unused. Use that port in the setup command; setup configures matching
local/remote ports. The check does not reserve a port: an
offline connector can look unused. If a configured route is unreachable,
rerun setup without changing its port first. Choose **Check again** after
setup reports ready, then create an invitation. The wizard verifies the
public route presents this host's certificate; it will not invite devices to
another host's route.

Bridge settings and host TLS material live under
`$XEDOC_HOME/bridge/host-gui/`; the bridge listener
requires paired-device certificates, while the direct listener retains account
login. Setup leaves the direct listener configuration unchanged. The private
bridge TLS key stays on the host, not sendnix.

Allocate a different port from the allowed range for each additional host,
changing the setup origin. The bridge port must differ
from the direct listener's port. Share pairing invites only over a trusted
channel, never a page served by sendnix.
To change an existing host's port on the same bridge hostname, rerun setup
with its new origin. Setup updates the listener and connector together.
Create fresh invitations for devices previously paired to the old port.

For subsequent invitations, run `xedoc-remote-agentd device-pairing invite` or
use **File → Pair Device…** on a trusted Mac. Add `--xedoc-home /path/to/home` if
needed. Transfer the
printed invitation directly to the macOS/iOS app's **Pair a host** dialog.
The invitation expires after ten minutes and works once; generate a separate
one for each device. The app creates a Keychain key and pins the host without
installing an OS profile. Existing account login remains required.
Use `xedoc-remote-agentd device-pairing list` and `device-pairing revoke <fingerprint>`
to remove access. Certificates expire after 90 days; pair again to renew.
Revocation blocks subsequent requests, not already-running streams.
Host TLS certificate replacement also requires a new trusted invitation.

The relay can still observe addresses, timing and volume, drop traffic, and
deny service. Protect both endpoints and the pairing channel. Rotate connector
certificates before expiry; removing a host requires replacing the relay's
trusted CA or another explicit revocation mechanism (none is configured here).
