//! Session naming through the host's persisted metadata boundary.

use serde::Deserialize;
use std::collections::BTreeMap;
use xedoc_tools::FunctionCallError;
use xedoc_tools::JsonSchema;
use xedoc_tools::ResponsesApiTool;
use xedoc_tools::ToolExecutor;
use xedoc_tools::ToolName;
use xedoc_tools::ToolSpec;

use crate::FunctionToolOutput;
use crate::ToolInvocation;
use crate::ToolPayload;
use crate::boxed_tool_output;

/// Persists a name for the calling session and notifies its clients.
pub trait RenameSessionHost: Send + Sync {
    /// Returns the normalized name after the metadata update succeeds.
    fn rename_session(
        &self,
        name: String,
    ) -> impl std::future::Future<Output = Result<String, String>> + Send;
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RenameSessionArgs {
    name: String,
}

/// Lets an agent name its own session without targeting another thread.
pub struct RenameSessionHandler;

impl<S, C> ToolExecutor<ToolInvocation<S, C>> for RenameSessionHandler
where
    S: RenameSessionHost + Send + Sync + 'static,
    C: Send + Sync + 'static,
{
    fn tool_name(&self) -> ToolName {
        ToolName::plain("rename_session")
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec::Function(ResponsesApiTool {
            name: "rename_session".to_string(),
            description: "Give the current session a concise, descriptive name. Updates the session title shown to the user and preserves it from automatic naming. Only renames the calling session."
                .to_string(),
            strict: false,
            defer_loading: None,
            parameters: JsonSchema::object(
                BTreeMap::from([(
                    "name".to_string(),
                    JsonSchema::string(Some("The new non-empty session name.".to_string())),
                )]),
                /*required*/ Some(vec!["name".to_string()]),
                /*additional_properties*/ Some(false.into()),
            ),
            output_schema: None,
        })
    }

    fn handle(&self, invocation: ToolInvocation<S, C>) -> xedoc_tools::ToolExecutorFuture<'_> {
        Box::pin(async move {
            let ToolPayload::Function { arguments } = invocation.payload else {
                return Err(FunctionCallError::RespondToModel(
                    "rename_session handler received unsupported payload".to_string(),
                ));
            };
            let args: RenameSessionArgs = serde_json::from_str(&arguments).map_err(|error| {
                FunctionCallError::RespondToModel(format!(
                    "invalid rename_session arguments: {error}"
                ))
            })?;
            let name = invocation
                .session
                .rename_session(args.name)
                .await
                .map_err(FunctionCallError::RespondToModel)?;
            Ok(boxed_tool_output(FunctionToolOutput::from_text(
                format!("Session renamed to: {name}"),
                /*success*/ Some(true),
            )))
        })
    }
}
