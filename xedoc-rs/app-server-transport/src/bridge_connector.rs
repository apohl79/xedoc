//! Outbound HTTPS bridge. Only the configured loopback TLS listener is reachable.

use std::io::Read;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use anyhow::bail;
use futures::SinkExt;
use futures::StreamExt;
use rustls::ClientConfig;
use rustls::RootCertStore;
use rustls::pki_types::CertificateDer;
use rustls::pki_types::PrivateKeyDer;
use rustls::pki_types::ServerName;
use rustls::pki_types::pem::PemObject;
use serde::Deserialize;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::task::JoinSet;
use tokio::time::sleep;
use tokio::time::timeout;
use tokio_tungstenite::Connector;
use tokio_tungstenite::MaybeTlsStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::client_async_tls_with_config;
use tokio_tungstenite::connect_async_tls_with_config;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

const IO_TIMEOUT: Duration = Duration::from_secs(/*secs*/ 15);
type BridgeSocket = WebSocketStream<MaybeTlsStream<TcpStream>>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BridgeConfig {
    relay_host: String,
    remote_port: u16,
    local_port: u16,
    ca_file: PathBuf,
    cert_file: PathBuf,
    key_file: PathBuf,
    ssh: Option<crate::bridge_ssh::SshConfig>,
}

fn read_bounded(path: &Path) -> anyhow::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(64 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 64 * 1024 {
        bail!("bridge configuration or credential exceeds 64 KiB");
    }
    Ok(bytes)
}

/// Runs the app-server's outbound bridge mode until the process is stopped.
///
/// The relay carries opaque host TLS, never app-server RPC or device credentials.
pub async fn run_bridge_connector(path: &Path) -> anyhow::Result<()> {
    let config: BridgeConfig =
        serde_json::from_slice(&read_bounded(path)?).context("invalid bridge configuration")?;
    if let Some(ssh) = &config.ssh {
        ssh.validate()?;
    }
    if !(50001..=50010).contains(&config.remote_port)
        || !(50001..=50010).contains(&config.local_port)
        || config.relay_host.contains(['/', ':', '@', '?', '#'])
        || ServerName::try_from(config.relay_host.clone()).is_err()
        || [&config.ca_file, &config.cert_file, &config.key_file]
            .iter()
            .any(|path| !path.is_absolute())
    {
        bail!("bridge requires a relay hostname, ports 50001–50010, and absolute credential paths");
    }
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    roots.add(CertificateDer::from_pem_slice(&read_bounded(
        &config.ca_file,
    )?)?)?;
    let tls = ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_root_certificates(roots)
    .with_client_auth_cert(
        vec![CertificateDer::from_pem_slice(&read_bounded(
            &config.cert_file,
        )?)?],
        PrivateKeyDer::from_pem_slice(&read_bounded(&config.key_file)?)?,
    )?;
    let tls = Arc::new(tls);
    let config = Arc::new(config);
    let control = async {
        loop {
            if let Err(error) = serve_control(Arc::clone(&config), Arc::clone(&tls)).await {
                // Do not log request URLs: data URLs contain single-use attachment capabilities.
                eprintln!(
                    "Bridge disconnected ({}); retrying in 5s",
                    error.root_cause()
                );
            }
            sleep(Duration::from_secs(/*secs*/ 5)).await;
        }
    };
    match &config.ssh {
        Some(ssh) => tokio::select! {
            result = crate::bridge_ssh::run(ssh, &config.relay_host) => result,
            result = control => result,
        },
        None => control.await,
    }
}

async fn connect(
    config: &BridgeConfig,
    tls: Arc<ClientConfig>,
    endpoint: &str,
) -> anyhow::Result<BridgeSocket> {
    let url = format!(
        "wss://{}:443/v1/bridge/{}/{}",
        config.relay_host, config.remote_port, endpoint
    );
    let mut limits = WebSocketConfig::default();
    limits.max_message_size = Some(64 * 1024);
    limits.max_frame_size = Some(64 * 1024);
    let (socket, _) = timeout(IO_TIMEOUT, async {
        let connector = Some(Connector::Rustls(tls));
        Ok::<_, anyhow::Error>(match &config.ssh {
            Some(ssh) => {
                let stream = crate::bridge_ssh::connect(ssh, &config.relay_host).await?;
                client_async_tls_with_config(url, stream, Some(limits), connector).await?
            }
            None => {
                connect_async_tls_with_config(
                    url,
                    Some(limits),
                    /*disable_nagle*/ false,
                    connector,
                )
                .await?
            }
        })
    })
    .await??;
    Ok(socket)
}

async fn serve_control(config: Arc<BridgeConfig>, tls: Arc<ClientConfig>) -> anyhow::Result<()> {
    let mut socket = connect(&config, Arc::clone(&tls), "control").await?;
    let mut streams = JoinSet::new();
    let mut ready = false;
    loop {
        tokio::select! {
            message = timeout(Duration::from_secs(/*secs*/ 75), socket.next()) => {
                match message?.transpose()? {
                    Some(Message::Text(text)) if !ready && text == "ready" => {
                        ready = true;
                        eprintln!("Bridge connected over HTTPS:443");
                    }
                    Some(Message::Text(text)) if ready
                        && text.len() == 32
                        && text.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) => {
                        if streams.len() >= 48 {
                            bail!("bridge connection limit exceeded");
                        }
                        let config = Arc::clone(&config);
                        let tls = Arc::clone(&tls);
                        streams.spawn(async move {
                            forward(&config, tls, &text).await
                        });
                    }
                    Some(Message::Ping(_)) => {
                        timeout(IO_TIMEOUT, socket.flush()).await??;
                    }
                    Some(Message::Pong(_)) => {}
                    Some(Message::Close(_)) | None => bail!("relay closed the bridge"),
                    Some(Message::Text(_) | Message::Binary(_) | Message::Frame(_)) => {
                        bail!("invalid bridge control message");
                    }
                }
            }
            result = streams.join_next(), if !streams.is_empty() => {
                if !matches!(result, Some(Ok(Ok(())))) {
                    eprintln!("Bridge stream closed with a transport error");
                }
            }
        }
    }
    // Dropping JoinSet aborts all streams before a new control registration.
}

async fn forward(config: &BridgeConfig, tls: Arc<ClientConfig>, nonce: &str) -> anyhow::Result<()> {
    let mut socket = connect(config, tls, &format!("data/{nonce}")).await?;
    let mut local = timeout(
        IO_TIMEOUT,
        TcpStream::connect(("127.0.0.1", config.local_port)),
    )
    .await??;
    let mut bytes = [0; 16 * 1024];
    loop {
        tokio::select! {
            count = local.read(&mut bytes) => {
                let count = count?;
                if count == 0 {
                    break;
                }
                timeout(IO_TIMEOUT, socket.send(Message::Binary(bytes[..count].to_vec().into()))).await??;
            }
            message = timeout(Duration::from_secs(/*secs*/ 75), socket.next()) => {
                match message?.transpose()? {
                    Some(Message::Binary(bytes)) => {
                        timeout(IO_TIMEOUT, local.write_all(&bytes)).await??;
                    }
                    Some(Message::Ping(_)) => timeout(IO_TIMEOUT, socket.flush()).await??,
                    Some(Message::Pong(_)) => {}
                    Some(Message::Close(_)) | None => break,
                    Some(Message::Text(_) | Message::Frame(_)) => bail!("invalid bridge data message"),
                }
            }
        }
    }
    Ok(())
}
