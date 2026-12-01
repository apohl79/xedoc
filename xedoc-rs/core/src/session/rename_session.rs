use xedoc_protocol::protocol::EventMsg;
use xedoc_thread_store::ThreadMetadataPatch;

use crate::session::session::Session;
use crate::tools::registry::CoreToolRuntime;
use crate::util::normalize_thread_name;

use xedoc_core_tool_runtime::RenameSessionHandler;

impl xedoc_core_tool_runtime::RenameSessionHost for Session {
    async fn rename_session(&self, name: String) -> Result<String, String> {
        let name = normalize_thread_name(&name)
            .ok_or_else(|| "session name must not be empty".to_string())?;
        self.live_thread_for_persistence("rename session")
            .map_err(|error| error.to_string())?
            .update_metadata(
                ThreadMetadataPatch {
                    name: Some(Some(name.clone())),
                    title_source: Some(xedoc_state::ThreadTitleSource::Manual),
                    ..Default::default()
                },
                /*include_archived*/ false,
            )
            .await
            .map_err(|error| format!("failed to rename session: {error}"))?;
        self.state.lock().await.session_configuration.thread_name = Some(name.clone());
        self.send_event_raw(xedoc_protocol::protocol::Event {
            id: String::new(),
            msg: EventMsg::ThreadNameUpdated { name: name.clone() },
        })
        .await;
        Ok(name)
    }
}

impl CoreToolRuntime for RenameSessionHandler {}
