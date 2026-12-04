use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use tokio::sync::OnceCell;

const CLAUDE_CODE_VERSION_URL: &str = "https://registry.npmjs.org/@anthropic-ai/claude-code/latest";
const DEFAULT_CLAUDE_CODE_VERSION: &str = "2.1.0";

#[derive(Clone)]
pub struct ClaudeCodeVersionCache {
    cache_path: PathBuf,
    version: Arc<Mutex<String>>,
    refresh: Arc<OnceCell<()>>,
}

impl ClaudeCodeVersionCache {
    pub fn new(cache_path: PathBuf) -> Self {
        let version = std::fs::read_to_string(&cache_path)
            .ok()
            .map(|version| version.trim().to_string())
            .filter(|version| is_valid_version(version))
            .unwrap_or_else(|| DEFAULT_CLAUDE_CODE_VERSION.to_string());
        Self {
            cache_path,
            version: Arc::new(Mutex::new(version)),
            refresh: Arc::new(OnceCell::new()),
        }
    }

    pub fn version(&self) -> String {
        self.version
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn refresh(&self) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let cache = self.clone();
        runtime.spawn(async move { cache.refresh_and_wait().await });
    }

    pub async fn refresh_and_wait(&self) {
        self.refresh
            .get_or_init(|| async {
                if let Err(error) = self.refresh_from_registry().await {
                    tracing::debug!(%error, "failed to refresh cached Claude Code version");
                }
            })
            .await;
    }

    async fn refresh_from_registry(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let version = reqwest::Client::new()
            .get(CLAUDE_CODE_VERSION_URL)
            .timeout(std::time::Duration::from_secs(5))
            .send()
            .await?
            .error_for_status()?
            .json::<serde_json::Value>()
            .await?
            .get("version")
            .and_then(serde_json::Value::as_str)
            .filter(|version| is_valid_version(version))
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "npm response did not contain a valid Claude Code version",
                )
            })?
            .to_string();
        if self.version() == version {
            return Ok(());
        }
        let cache_path = self.cache_path.clone();
        let cache_version = version.clone();
        tokio::task::spawn_blocking(move || {
            xedoc_utils_path::write_atomically(&cache_path, &cache_version)
        })
        .await??;
        *self
            .version
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = version;
        Ok(())
    }
}

fn is_valid_version(version: &str) -> bool {
    let mut parts = version.split('.');
    parts.clone().count() >= 2
        && parts.all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}
