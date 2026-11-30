use std::io;
use std::path::Path;
use xedoc_protocol::protocol::RolloutItem;
use xedoc_protocol::protocol::RolloutLine;
use xedoc_protocol::protocol::SessionMetaLine;

/// Reads canonical head metadata, including an append-only deferred prompt supplement.
pub async fn read_session_meta_line(path: &Path) -> io::Result<SessionMetaLine> {
    let mut lines = crate::compression::open_rollout_line_reader(path).await?;
    let mut head: Option<SessionMetaLine> = None;
    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(rollout_line) = serde_json::from_str::<RolloutLine>(trimmed) else {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) {
                crate::recorder::reject_unknown_thread_history_mode(&value)?;
            }
            continue;
        };
        match rollout_line.item {
            RolloutItem::SessionMeta(meta) => {
                let canonical = head.get_or_insert_with(|| meta.clone());
                if canonical.meta.id == meta.meta.id && canonical.meta.base_instructions.is_none() {
                    canonical.meta.base_instructions = meta.meta.base_instructions;
                }
                if canonical.meta.base_instructions.is_some() {
                    break;
                }
            }
            RolloutItem::ResponseItem(_) | RolloutItem::InterAgentCommunication(_)
                if head.is_none() =>
            {
                return Err(io::Error::other(format!(
                    "rollout at {} does not start with session metadata",
                    path.display()
                )));
            }
            // Deferred instructions are resolved before model-visible context is written.
            // Older prompt-less histories need no scan through the rest of the conversation.
            RolloutItem::ResponseItem(_)
            | RolloutItem::InterAgentCommunication(_)
            | RolloutItem::TurnContext(_)
                if head.is_some() =>
            {
                break;
            }
            RolloutItem::ResponseItem(_)
            | RolloutItem::InterAgentCommunication(_)
            | RolloutItem::TurnContext(_)
            | RolloutItem::InterAgentCommunicationMetadata { .. }
            | RolloutItem::Compacted(_)
            | RolloutItem::WorldState(_)
            | RolloutItem::EventMsg(_) => {}
        }
    }
    head.ok_or_else(|| io::Error::other(format!("rollout at {} is empty", path.display())))
}
