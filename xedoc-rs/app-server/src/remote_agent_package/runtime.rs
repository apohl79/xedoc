use std::ffi::OsString;
use std::fs;
use std::sync::Arc;

use super::REMOTE_AGENT_DIR;
use super::RemoteAgentPackage;
use super::copy_runtime_tree;
use super::hash_runtime;
use super::verified_runtime_dependencies;
use super::verified_runtime_interpreter;
use super::verified_runtime_root;

impl RemoteAgentPackage {
    #[tracing::instrument(skip_all)]
    pub(crate) async fn command_argv(self: &Arc<Self>) -> Result<Vec<OsString>, String> {
        let package = Arc::clone(self);
        let interpreter = tokio::task::spawn_blocking(move || {
            package
                .interpreter
                .get_or_init(|| {
                    let snapshot_dir = package
                        .snapshot
                        .path()
                        .join(REMOTE_AGENT_DIR)
                        .canonicalize()
                        .map_err(|_| "remote-agent snapshot is unavailable".to_string())?;
                    let runtime_destination = snapshot_dir.join("runtime/python");
                    fs::create_dir_all(&runtime_destination).map_err(|_| {
                        "remote-agent runtime snapshot could not be created".to_string()
                    })?;
                    let mut copied_bytes = 0_u64;
                    let mut copied_entries = 0_usize;
                    copy_runtime_tree(
                        &package.source_runtime,
                        &runtime_destination,
                        &package.source_runtime,
                        &mut copied_bytes,
                        &mut copied_entries,
                    )?;
                    let runtime_root =
                        verified_runtime_root(&snapshot_dir, &package.runtime_manifest)?;
                    verified_runtime_dependencies(&runtime_root, &package.runtime_manifest)?;
                    let interpreter = verified_runtime_interpreter(
                        &runtime_root,
                        &package.runtime_manifest.interpreter,
                    )?;
                    if hash_runtime(&runtime_root)? != package.runtime_hash {
                        return Err(
                            "remote-agent runtime hash does not match its manifest".to_string()
                        );
                    }
                    Ok(interpreter)
                })
                .clone()
        })
        .await
        .map_err(|_| "remote-agent runtime preparation failed".to_string())??;
        Ok(vec![
            interpreter.into_os_string(),
            OsString::from("-B"),
            OsString::from("-I"),
            self.payload.as_os_str().to_owned(),
            OsString::from("extension"),
        ])
    }
}
