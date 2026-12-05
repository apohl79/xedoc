use std::io::Read;
use std::net::Shutdown;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use anyhow::bail;
use russh::client;
use russh::keys::Algorithm;
use russh::keys::PublicKey;
use russh::keys::PublicKeyOrCertificate;
use russh::keys::agent::AgentIdentity;
use russh::keys::agent::AgentSessionBinding;
use russh::keys::agent::client::AgentClient;
use russh::keys::agent::client::AgentStream;
use serde::Deserialize;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::net::TcpStream;
use tokio::task::JoinSet;
use tokio::time::timeout;

const IO_TIMEOUT: Duration = Duration::from_secs(/*secs*/ 15);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SshConfig {
    destination: String,
    port: u16,
    proxy_port: u16,
    agent_socket: PathBuf,
    known_hosts: PathBuf,
}

impl SshConfig {
    pub(super) fn validate(&self) -> anyhow::Result<()> {
        let (user, host) = self
            .destination
            .split_once('@')
            .context("bridge SSH destination must be user@hostname")?;
        if user.is_empty()
            || user.len() > 64
            || user.starts_with('-')
            || !user
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
            || host.is_empty()
            || host.len() > 253
            || host.split('.').any(|label| {
                label.is_empty()
                    || label.len() > 63
                    || label.starts_with('-')
                    || label.ends_with('-')
                    || !label
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            })
            || self.port == 0
            || self.proxy_port < 1024
            || (50001..=50010).contains(&self.proxy_port)
            || [&self.agent_socket, &self.known_hosts].iter().any(|path| {
                !path.is_absolute()
                    || path.as_os_str().as_encoded_bytes().len() > 16384
                    || path.as_os_str().as_encoded_bytes().contains(&0)
            })
        {
            bail!(
                "bridge SSH requires user@hostname, valid ports, and absolute agent/known-hosts paths"
            );
        }
        Ok(())
    }
}

struct VerifiedHost {
    keys: Vec<PublicKey>,
}

impl client::Handler for VerifiedHost {
    type Error = anyhow::Error;

    async fn check_server_key(
        &mut self,
        server_key: &PublicKeyOrCertificate,
    ) -> anyhow::Result<bool> {
        let PublicKeyOrCertificate::PublicKey { key, .. } = server_key else {
            bail!("bridge SSH host certificates are not supported");
        };
        if !self.keys.iter().any(|known| known == key) {
            bail!("bridge SSH host key is unknown or changed");
        }
        Ok(true)
    }
}

// Russh's Handle does not abort its session task on drop, including during startup.
struct SshSocket(std::net::TcpStream);

impl Drop for SshSocket {
    fn drop(&mut self) {
        let _ = self.0.shutdown(Shutdown::Both);
    }
}

pub(super) async fn run(config: &SshConfig, relay_host: &str) -> anyhow::Result<()> {
    let mut socket_guard = None;
    let mut session = None;
    let mut streams = JoinSet::new();
    let proxy = async {
        let (user, host) = config
            .destination
            .split_once('@')
            .context("bridge SSH destination must be user@hostname")?;
        let mut known_hosts = String::new();
        std::fs::File::open(&config.known_hosts)?
            .take(1024 * 1024 + 1)
            .read_to_string(&mut known_hosts)?;
        if known_hosts.len() > 1024 * 1024
            || known_hosts
                .lines()
                .any(|line| line.trim_start().starts_with('@'))
        {
            bail!("bridge SSH known_hosts exceeds 1 MiB or contains unsupported key markers");
        }
        let keys =
            russh::keys::known_hosts::known_host_keys_path(host, config.port, &config.known_hosts)?
                .into_iter()
                .map(|(_, key)| key)
                .collect::<Vec<_>>();
        if keys.is_empty() || keys.len() > 48 {
            bail!("bridge SSH needs 1–48 existing known-host keys for the destination");
        }
        let listener = TcpListener::bind(("127.0.0.1", config.proxy_port))
            .await
            .context("bridge SSH proxy port is unavailable")?;
        let mut settings = client::Config {
            window_size: 1024 * 1024,
            maximum_packet_size: 32768,
            channel_buffer_size: 16,
            keepalive_interval: Some(Duration::from_secs(/*secs*/ 20)),
            keepalive_max: 3,
            ..Default::default()
        };
        settings.preferred.key.to_mut().retain(|algorithm| {
            !matches!(algorithm, Algorithm::Rsa { hash: None })
                && keys.iter().any(|key| {
                    *algorithm == key.algorithm()
                        || (matches!(algorithm, Algorithm::Rsa { .. }) && key.algorithm().is_rsa())
                })
        });
        if settings.preferred.key.is_empty() {
            bail!("bridge SSH has no supported trusted host-key algorithm");
        }
        let settings = Arc::new(settings);
        eprintln!(
            "Bridge embedded SSH connecting to {}:{}",
            config.destination, config.port
        );
        let handle = timeout(IO_TIMEOUT, async {
            let socket = TcpStream::connect((host, config.port)).await?.into_std()?;
            socket_guard = Some(SshSocket(socket.try_clone()?));
            client::connect_stream(
                settings,
                TcpStream::from_std(socket)?,
                VerifiedHost { keys },
            )
            .await
        })
        .await
        .context("bridge SSH connection timed out")??;
        eprintln!(
            "Bridge SSH verified existing host key for {host}:{}",
            config.port
        );
        let handle = session.insert(Arc::new(handle));
        timeout(Duration::from_secs(/*secs*/ 90), async {
            let handle =
                Arc::get_mut(handle).context("bridge SSH authentication state is shared")?;
            #[cfg(unix)]
            let agent = AgentClient::connect_uds(&config.agent_socket).await?;
            #[cfg(windows)]
            let agent = AgentClient::connect_named_pipe(&config.agent_socket).await?;
            let mut agent_stream = agent.into_inner();
            bind_agent(
                &mut agent_stream,
                handle
                    .agent_session_binding()
                    .context("missing SSH session binding")?,
            )
            .await?;
            let mut agent = AgentClient::connect(agent_stream);
            let identities = agent.request_identities().await?;
            if identities.is_empty() || identities.len() > 48 {
                bail!("bridge SSH agent must offer 1–48 identities");
            }
            let rsa_hash = handle.best_supported_rsa_hash().await?.flatten();
            for identity in identities {
                if let AgentIdentity::PublicKey { key, .. } = identity
                    && (!key.algorithm().is_rsa() || rsa_hash.is_some())
                    && handle
                        .authenticate_publickey_with(user, key, rsa_hash, &mut agent)
                        .await?
                        .success()
                {
                    return Ok::<_, anyhow::Error>(());
                }
            }
            bail!("bridge SSH agent authentication was rejected");
        })
        .await
        .context("bridge SSH agent authorization timed out")??;
        eprintln!(
            "Bridge SSH authenticated; relay-only proxy on 127.0.0.1:{}",
            config.proxy_port
        );
        let relay_host: Arc<str> = relay_host.into();
        let mut health = tokio::time::interval(Duration::from_millis(/*millis*/ 250));
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    let (stream, peer) = accepted?;
                    if streams.len() < 48 {
                        streams.spawn(forward(stream, peer, Arc::clone(handle), Arc::clone(&relay_host)));
                    }
                }
                result = streams.join_next(), if !streams.is_empty() => {
                    if !matches!(result, Some(Ok(Ok(())))) {
                        eprintln!("Bridge SSH stream closed with a transport or policy error");
                    }
                }
                _ = health.tick() => {
                    if handle.is_closed() {
                        bail!("bridge SSH session closed");
                    }
                }
            }
        }
    };
    let result = tokio::select! {
        biased;
        signal = stopped() => signal.map_err(Into::into),
        result = proxy => result,
    };
    streams.shutdown().await;
    drop(socket_guard.take());
    if let Some(session) = session {
        let session = Arc::try_unwrap(session)
            .map_err(|_| anyhow::anyhow!("bridge SSH streams did not stop"))?;
        let _ = timeout(IO_TIMEOUT, session)
            .await
            .context("bridge SSH session did not stop")?;
    }
    result
}

async fn bind_agent(
    stream: &mut (dyn AgentStream + Send + Unpin),
    binding: &AgentSessionBinding,
) -> anyhow::Result<()> {
    let mut request = vec![27];
    for field in [
        b"session-bind@openssh.com".as_slice(),
        binding.host_key(),
        binding.session_id().as_ref(),
        binding.signature(),
    ] {
        request.extend_from_slice(&u32::try_from(field.len())?.to_be_bytes());
        request.extend_from_slice(field);
    }
    request.push(0); // Authentication only; never forward the agent.
    stream.write_u32(u32::try_from(request.len())?).await?;
    stream.write_all(&request).await?;
    stream.flush().await?;
    // Russh conflates these replies. RFC 9987 §5.8 distinguishes unsupported (5)
    // from a supported extension that failed (28); only the former may continue.
    if stream.read_u32().await? != 1 {
        bail!("invalid bridge SSH agent session-binding response");
    }
    match stream.read_u8().await? {
        6 => Ok(()),
        5 => {
            eprintln!(
                "Bridge SSH agent does not support session binding; using non-forwarded agent authentication"
            );
            Ok(())
        }
        _ => bail!("bridge SSH agent rejected session binding"),
    }
}

async fn forward(
    mut stream: TcpStream,
    peer: SocketAddr,
    session: Arc<client::Handle<VerifiedHost>>,
    relay_host: Arc<str>,
) -> anyhow::Result<()> {
    let channel = timeout(IO_TIMEOUT, async {
        let mut bytes = [0; 257];
        stream.read_exact(&mut bytes[..2]).await?;
        if bytes[0] != 5 || bytes[1] == 0 {
            bail!("invalid bridge SSH SOCKS greeting");
        }
        let methods = usize::from(bytes[1]);
        stream.read_exact(&mut bytes[..methods]).await?;
        if !bytes[..methods].contains(&0) {
            stream.write_all(&[5, 255]).await?;
            bail!("bridge SSH SOCKS requires no-auth method");
        }
        stream.write_all(&[5, 0]).await?;
        stream.read_exact(&mut bytes[..4]).await?;
        if bytes[..4] != [5, 1, 0, 3] {
            stream.write_all(&[5, 8, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
            bail!("bridge SSH SOCKS only supports domain CONNECT");
        }
        let host_len = usize::from(stream.read_u8().await?);
        stream.read_exact(&mut bytes[..host_len + 2]).await?;
        let port = u16::from_be_bytes([bytes[host_len], bytes[host_len + 1]]);
        if !bytes[..host_len].eq_ignore_ascii_case(relay_host.as_bytes())
            || !(port == 443 || (50001..=50010).contains(&port))
        {
            stream.write_all(&[5, 2, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
            bail!("bridge SSH SOCKS target is not an allowed relay endpoint");
        }
        let channel = match session
            .channel_open_direct_tcpip(
                relay_host.as_ref(),
                u32::from(port),
                peer.ip().to_string(),
                u32::from(peer.port()),
            )
            .await
        {
            Ok(channel) => channel,
            Err(error) => {
                stream.write_all(&[5, 1, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
                return Err(error.into());
            }
        };
        stream.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0]).await?;
        eprintln!("Bridge SSH route {relay_host}:{port}");
        Ok::<_, anyhow::Error>(channel)
    })
    .await??;
    tokio::io::copy_bidirectional(&mut stream, &mut channel.into_stream()).await?;
    Ok(())
}

pub(super) async fn connect(config: &SshConfig, relay_host: &str) -> anyhow::Result<TcpStream> {
    let mut stream = TcpStream::connect(("127.0.0.1", config.proxy_port)).await?;
    stream.write_all(&[5, 1, 0]).await?;
    let mut reply = [0; 257];
    stream.read_exact(&mut reply[..2]).await?;
    if reply[..2] != [5, 0] {
        bail!("bridge SSH SOCKS authentication failed");
    }
    let host_len = u8::try_from(relay_host.len()).context("bridge relay hostname is too long")?;
    let mut request = vec![5, 1, 0, 3, host_len];
    request.extend_from_slice(relay_host.as_bytes());
    request.extend_from_slice(&443_u16.to_be_bytes());
    stream.write_all(&request).await?;
    stream.read_exact(&mut reply[..4]).await?;
    if reply[..3] != [5, 0, 0] {
        bail!("bridge SSH SOCKS connection failed");
    }
    let address_len = match reply[3] {
        1 => 4,
        4 => 16,
        3 => {
            stream.read_exact(&mut reply[..1]).await?;
            if reply[0] == 0 {
                bail!("bridge SSH SOCKS returned an empty hostname");
            }
            usize::from(reply[0])
        }
        _ => bail!("bridge SSH SOCKS returned an invalid address"),
    };
    stream.read_exact(&mut reply[..address_len + 2]).await?;
    Ok(stream)
}

async fn stopped() -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::SignalKind;
        use tokio::signal::unix::signal;

        let mut interrupt = signal(SignalKind::interrupt())?;
        let mut terminate = signal(SignalKind::terminate())?;
        let mut hangup = signal(SignalKind::hangup())?;
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
            _ = hangup.recv() => {}
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c().await
    }
}
