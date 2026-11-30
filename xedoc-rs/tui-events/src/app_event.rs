//! Application-level events used to coordinate UI actions.
//!
//! `AppEvent` is the internal message bus between UI components and the top-level `App` loop.
//! Widgets emit events to request actions that must be handled at the app layer (like opening
//! pickers, persisting configuration, or shutting down the agent), without needing direct access to
//! `App` internals.
//!
//! Exit is modelled explicitly via `AppEvent::Exit(ExitMode)` so callers can request shutdown-first
//! quits without reaching into the app loop or coupling to shutdown/exit sequencing.

use std::path::PathBuf;

use ratatui::text::Line;
use xedoc_app_server_protocol::ManagedModelSettings;
use xedoc_app_server_protocol::ManagedProviderSettings;
use xedoc_app_server_protocol::MarketplaceAddResponse;
use xedoc_app_server_protocol::MarketplaceRemoveResponse;
use xedoc_app_server_protocol::MarketplaceUpgradeResponse;
use xedoc_app_server_protocol::McpServerStatus;
use xedoc_app_server_protocol::McpServerStatusDetail;
use xedoc_app_server_protocol::ModelManagerReadResponse;
use xedoc_app_server_protocol::ModelManagerUpdateParams;
use xedoc_app_server_protocol::ModelRouterSettingsHostAction;
use xedoc_app_server_protocol::PluginInstallResponse;
use xedoc_app_server_protocol::PluginListResponse;
use xedoc_app_server_protocol::PluginReadParams;
use xedoc_app_server_protocol::PluginReadResponse;
use xedoc_app_server_protocol::PluginUninstallResponse;
use xedoc_app_server_protocol::SkillsListResponse;
use xedoc_app_server_protocol::ThreadGoalStatus;
use xedoc_config::types::ProviderBudget;
use xedoc_config::types::ToolCallRenderingMode;
use xedoc_file_search::FileMatch;
use xedoc_message_history::HistoryBatchCursor;
use xedoc_protocol::ThreadId;
use xedoc_protocol::openai_models::ModelPreset;
use xedoc_tui_transcript::inline_visualization::InlineVisualizationContext;
use xedoc_utils_absolute_path::AbsolutePathBuf;
use xedoc_utils_approval_presets::ApprovalPreset;

use crate::app_command::AppCommand;
use crate::payloads::AppServerStartedThread;
use crate::payloads::ApprovalRequest;
use crate::payloads::GoalDraft;
use crate::payloads::HookTrustUpdate;
use crate::payloads::StatusLineGitSummary;
use xedoc_app_server_protocol::AskForApproval;
use xedoc_features::Feature;
use xedoc_plugin::PluginCapabilitySummary;
use xedoc_protocol::config_types::CollaborationModeMask;
use xedoc_protocol::config_types::Personality;
use xedoc_protocol::models::ActivePermissionProfile;
use xedoc_protocol::openai_models::ReasoningEffort;
use xedoc_tui_input::UserMessage;

use xedoc_tui_transcript::history_cell::HistoryCell;

/// Determines whether a session WebUI should open in a browser or be hosted by a parent GUI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WebUiOpenMode {
    Browser,
    Hosted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadGoalSetMode {
    ConfirmIfExists,
    ReplaceExisting,
    UpdateExisting {
        status: ThreadGoalStatus,
        token_budget: Option<i64>,
    },
}

/// One absolute history offset returned by a batch lookup.
///
/// Malformed rows retain their offset with `entry` set to `None` so the composer can cache the gap
/// without shifting every older record.
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryBatchEntryResponse {
    pub offset: usize,
    pub entry: Option<String>,
}

/// Persistent-history data routed back to the thread that requested it.
///
/// Batch responses preserve absolute offsets and malformed-row gaps so the composer can cache the
/// data independently of whichever search query is active when the response arrives.
#[derive(Debug, Clone, PartialEq)]
pub enum HistoryLookupResponse {
    Entry {
        offset: usize,
        log_id: u64,
        entry: Option<String>,
    },
    Batch {
        cursor: HistoryBatchCursor,
        log_id: u64,
        entries: Vec<HistoryBatchEntryResponse>,
        next_older_cursor: Option<HistoryBatchCursor>,
    },
    BatchError {
        cursor: HistoryBatchCursor,
        log_id: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsolidationScrollbackReflow {
    IfResizeReflowRan,
    Required,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeymapEditIntent {
    ReplaceAll,
    AddAlternate,
    ReplaceOne { old_key: String },
}

#[derive(Debug, Clone)]
pub enum ModelManagerUiAction {
    OpenProvider(ManagedProviderSettings),
    OpenAuthentication(ManagedProviderSettings),
    PromptApiKey(ManagedProviderSettings),
    OpenSmartModel(ManagedProviderSettings),
    OpenFastModel(ManagedProviderSettings),
    OpenReasoning(ManagedProviderSettings),
    OpenModels(ManagedProviderSettings),
    OpenModel {
        provider: ManagedProviderSettings,
        model: ManagedModelSettings,
    },
    PromptModelSetting {
        provider: ManagedProviderSettings,
        model: ManagedModelSettings,
        setting: ModelManagerSetting,
    },
}

#[derive(Debug, Clone, Copy)]
pub enum ModelManagerSetting {
    ContextWindow,
    MaxContextWindow,
    AutoCompactTokenLimit,
    BaseInstructions,
}

pub struct ProviderApiKey(String);

impl ProviderApiKey {
    pub fn new(value: String) -> Self {
        Self(value)
    }

    pub fn into_inner(self) -> String {
        self.0
    }
}

impl std::fmt::Debug for ProviderApiKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("<redacted>")
    }
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
pub enum AppEvent {
    /// Open the agent picker for switching active threads.
    OpenAgentPicker,
    /// Switch the active thread to the selected agent.
    SelectAgentThread(ThreadId),
    /// Attach the selected app-server-owned remote session projection.
    SelectRemoteSession(String),

    /// Fork the current thread into a transient side conversation.
    StartSide {
        parent_thread_id: ThreadId,
        user_message: Option<UserMessage>,
    },

    /// Submit an op to the specified thread, regardless of current focus.
    SubmitThreadOp {
        thread_id: ThreadId,
        op: AppCommand,
    },

    /// Interrupt, fork, and retry a safety-buffered turn with the server-selected model.
    RetrySafetyBufferedTurn {
        thread_id: ThreadId,
        turn_id: String,
        model: String,
        turn: AppCommand,
        prompt: UserMessage,
    },

    /// Deliver a synthetic history lookup response to a specific thread channel.
    ThreadHistoryEntryResponse {
        thread_id: ThreadId,
        event: HistoryLookupResponse,
    },

    /// Persist a submitted prompt in the cross-session message history.
    AppendMessageHistoryEntry {
        thread_id: ThreadId,
        text: String,
    },

    /// Persist a branch discovered from an App git-action directive into thread metadata.
    SyncThreadGitBranch {
        thread_id: ThreadId,
        branch: String,
    },

    /// Fetch a persistent cross-session message history entry by offset.
    LookupMessageHistoryEntry {
        thread_id: ThreadId,
        offset: usize,
        log_id: u64,
    },

    /// Fetch a bounded batch of persistent history entries for reverse search.
    LookupMessageHistoryBatch {
        thread_id: ThreadId,
        cursor: HistoryBatchCursor,
        log_id: u64,
    },

    /// Start a new session.
    NewSession,

    /// Result of the fresh startup thread that is attached after the input UI is live.
    StartupThreadStarted {
        result: Result<AppServerStartedThread, String>,
    },

    /// Clear the terminal UI (screen + scrollback), start a fresh session, and keep the
    /// previous chat resumable.
    ClearUi,

    /// Re-render the transcript using the selected scrollback rendering mode.
    RawOutputModeChanged {
        enabled: bool,
    },

    /// Persist and apply the selected tool-call rendering mode.
    ToolCallRenderingModeChanged {
        mode: ToolCallRenderingMode,
    },

    /// Clear the current context, start a fresh session, and submit an initial user message.
    ///
    /// This is the Plan Mode handoff path: the previous thread remains resumable, but the model
    /// sees only the explicit prompt carried in `text` once the new session is configured.
    ClearUiAndSubmitUserMessage {
        text: String,
    },

    /// Open the resume picker inside the running TUI session.
    OpenResumePicker,

    /// Resume a thread by UUID or thread name inside the running TUI session.
    ResumeSessionByIdOrName(String),

    /// Archive the current active main thread and exit after it succeeds.
    ArchiveCurrentThread,

    /// Permanently delete the current active main thread and exit after it succeeds.
    DeleteCurrentThread,

    /// Fork the current session into a new thread.
    ForkCurrentSession,

    /// Branch before a selected prompt and reopen it in the new thread's composer.
    ForkSessionForPromptEdit {
        thread_id: ThreadId,
        nth_user_message: usize,
        prompt: UserMessage,
    },

    /// Request to exit the application.
    ///
    /// Use `ShutdownFirst` for user-initiated quits so core cleanup runs and the
    /// UI exits only after `ShutdownComplete`. `Immediate` is a last-resort
    /// escape hatch that skips shutdown and may drop in-flight work (e.g.,
    /// background tasks, rollout flush, or child process cleanup).
    Exit(ExitMode),

    /// Request app-server account logout, then exit after it succeeds.
    Logout,

    /// Request to exit the application due to a fatal error.
    #[allow(dead_code)]
    FatalExitRequest(String),

    /// Forward a command to the Agent. Using an `AppEvent` for this avoids
    /// bubbling channels through layers of widgets.
    XedocOp(AppCommand),

    /// Kick off an asynchronous file search for the given query (text after
    /// the `@`). Previous searches may be cancelled by the app layer so there
    /// is at most one in-flight search.
    StartFileSearch(String),

    /// Result of a completed asynchronous file search. The `query` echoes the
    /// original search term so the UI can decide whether the results are
    /// still relevant.
    FileSearchResult {
        query: String,
        matches: Vec<FileMatch>,
    },

    /// Open the current thread goal summary/action menu.
    OpenThreadGoalMenu {
        thread_id: ThreadId,
    },

    /// Open an editor for the current thread goal objective.
    OpenThreadGoalEditor {
        thread_id: Option<ThreadId>,
    },

    /// Materialize and set or replace the current thread goal objective.
    SetThreadGoalDraft {
        thread_id: ThreadId,
        draft: GoalDraft,
        mode: ThreadGoalSetMode,
    },

    /// Pause or resume the current thread goal.
    SetThreadGoalStatus {
        thread_id: ThreadId,
        status: ThreadGoalStatus,
    },

    /// Clear the current thread goal.
    ClearThreadGoal {
        thread_id: ThreadId,
    },

    /// Result of computing a `/diff` command.
    DiffResult(String),

    /// Open the provided URL in the user's browser.
    OpenUrlInBrowser {
        url: String,
    },

    /// Open an app-server-hosted view of the live TUI controller.
    OpenWebUi,
    /// Result of opening a session browser bridge.
    WebUiOpened {
        thread_id: ThreadId,
        mode: WebUiOpenMode,
        result: Result<xedoc_app_server_protocol::ThreadWebUiOpenResponse, String>,
    },
    /// Browser input received on the authenticated session bridge.
    WebUiInput {
        thread_id: ThreadId,
        input: String,
        complete: tokio::sync::oneshot::Sender<()>,
    },

    /// Fetch provider, model, authentication, and model-limit settings.
    FetchModelManager,

    /// Result of opening the model manager.
    ModelManagerOpenLoaded {
        generation: u64,
        result: Result<ModelManagerReadResponse, String>,
    },

    /// Result of refreshing model-manager settings after a change.
    ModelManagerLoaded {
        result: Result<ModelManagerReadResponse, String>,
    },

    /// Refresh the live model picker catalog after provider credentials change.
    RefreshModelCatalog,

    /// Result of hydrating the provisional startup catalog without blocking the input UI.
    StartupModelCatalogLoaded {
        result: Result<Vec<ModelPreset>, String>,
    },

    /// Reconcile the displayed session's router mode and table availability.
    RefreshModelRouter,

    /// Navigate within the model-manager popup.
    ModelManagerUi(ModelManagerUiAction),

    /// Persist provider defaults or model-specific settings.
    UpdateModelManager(ModelManagerUpdateParams),

    /// Store a provider API key without exposing it through event debug output.
    SetProviderApiKey {
        provider_id: String,
        api_key: ProviderApiKey,
    },

    /// Remove the configured API key for a provider.
    DeleteProviderApiKey {
        provider_id: String,
    },

    /// Remove OAuth credentials configured for a provider.
    DeleteProviderOauth {
        provider_id: String,
    },

    /// Start the OAuth login flow for a provider.
    StartProviderOauth {
        provider_id: String,
    },

    /// Result of starting provider OAuth.
    ProviderOauthStarted {
        provider_id: String,
        result: Result<String, String>,
    },

    /// Show a model-manager validation or persistence error.
    ModelManagerError(String),

    /// Fetch plugin marketplace state for the provided working directory.
    FetchPluginsList {
        cwd: PathBuf,
    },

    /// Fetch lifecycle hook inventory for the provided working directory.
    FetchHooksList {
        cwd: PathBuf,
    },

    /// Result of fetching plugin marketplace state.
    PluginsLoaded {
        cwd: PathBuf,
        result: Result<PluginListResponse, String>,
    },

    /// Open the plugin list from an already cached response.
    OpenPluginsList {
        cwd: PathBuf,
        response: PluginListResponse,
    },

    /// Result of fetching lifecycle hook inventory.
    HooksLoaded {
        cwd: PathBuf,
        result: Result<xedoc_app_server_protocol::HooksListResponse, String>,
    },

    /// Open the prompt for adding a marketplace source.
    OpenMarketplaceAddPrompt,

    /// Replace the plugins popup with a marketplace-add loading state.
    OpenMarketplaceAddLoading {
        source: String,
    },

    /// Add a marketplace from the provided source.
    FetchMarketplaceAdd {
        cwd: PathBuf,
        source: String,
    },

    /// Result of adding a marketplace.
    MarketplaceAddLoaded {
        cwd: PathBuf,
        source: String,
        result: Result<MarketplaceAddResponse, String>,
    },

    /// Open the confirmation prompt for removing a marketplace.
    OpenMarketplaceRemoveConfirm {
        marketplace_name: String,
        marketplace_display_name: String,
    },

    /// Replace the plugins popup with a marketplace-remove loading state.
    OpenMarketplaceRemoveLoading {
        marketplace_display_name: String,
    },

    /// Remove a marketplace by name.
    FetchMarketplaceRemove {
        cwd: PathBuf,
        marketplace_name: String,
        marketplace_display_name: String,
    },

    /// Result of removing a marketplace.
    MarketplaceRemoveLoaded {
        cwd: PathBuf,
        marketplace_name: String,
        marketplace_display_name: String,
        result: Result<MarketplaceRemoveResponse, String>,
    },

    /// Replace the plugins popup with a marketplace-upgrade loading state.
    OpenMarketplaceUpgradeLoading {
        marketplace_name: Option<String>,
    },

    /// Upgrade configured Git marketplaces.
    FetchMarketplaceUpgrade {
        cwd: PathBuf,
        marketplace_name: Option<String>,
    },

    /// Result of upgrading configured Git marketplaces.
    MarketplaceUpgradeLoaded {
        cwd: PathBuf,
        result: Result<MarketplaceUpgradeResponse, String>,
    },

    /// Replace the plugins popup with a plugin-detail loading state.
    OpenPluginDetailLoading {
        plugin_display_name: String,
    },

    /// Fetch detail for a specific plugin from a marketplace.
    FetchPluginDetail {
        cwd: PathBuf,
        params: PluginReadParams,
    },

    /// Result of fetching plugin detail.
    PluginDetailLoaded {
        cwd: PathBuf,
        result: Result<PluginReadResponse, String>,
    },

    /// Replace the plugins popup with an install loading state.
    OpenPluginInstallLoading {
        plugin_display_name: String,
    },

    /// Replace the plugins popup with an uninstall loading state.
    OpenPluginUninstallLoading {
        plugin_display_name: String,
    },

    /// Install a specific plugin from a marketplace.
    FetchPluginInstall {
        cwd: PathBuf,
        marketplace_path: AbsolutePathBuf,
        plugin_name: String,
        plugin_display_name: String,
    },

    /// Result of installing a plugin.
    PluginInstallLoaded {
        cwd: PathBuf,
        marketplace_path: AbsolutePathBuf,
        plugin_name: String,
        plugin_display_name: String,
        result: Result<PluginInstallResponse, String>,
    },

    /// Uninstall a specific plugin by canonical plugin id.
    FetchPluginUninstall {
        cwd: PathBuf,
        plugin_id: String,
        plugin_display_name: String,
    },

    /// Result of uninstalling a plugin.
    PluginUninstallLoaded {
        cwd: PathBuf,
        plugin_id: String,
        plugin_display_name: String,
        result: Result<PluginUninstallResponse, String>,
    },

    /// Enable or disable an installed plugin.
    SetPluginEnabled {
        cwd: PathBuf,
        plugin_id: String,
        enabled: bool,
    },

    /// Result of enabling or disabling a plugin.
    PluginEnabledSet {
        cwd: PathBuf,
        plugin_id: String,
        enabled: bool,
        result: Result<(), String>,
    },

    /// Refresh plugin mention bindings from the current config.
    RefreshPluginMentions,

    /// Result of refreshing plugin mention bindings.
    PluginMentionsLoaded {
        plugins: Option<Vec<PluginCapabilitySummary>>,
    },

    /// Fetch MCP inventory via app-server RPCs and render it into history.
    FetchMcpInventory {
        detail: McpServerStatusDetail,
        thread_id: Option<ThreadId>,
    },

    /// Result of fetching MCP inventory via app-server RPCs.
    McpInventoryLoaded {
        result: Result<Vec<McpServerStatus>, String>,
        detail: McpServerStatusDetail,
        thread_id: Option<ThreadId>,
    },

    /// Result of the startup skills refresh that runs after the first frame is scheduled.
    ///
    /// This event is startup-only. Interactive skills refreshes are handled synchronously through the app
    /// command path because those callers expect the visible skill state to be current when their command
    /// completes.
    SkillsListLoaded {
        result: Result<SkillsListResponse, String>,
    },

    /// Begin buffering initial resume replay rows before they are written to scrollback.
    BeginInitialHistoryReplayBuffer,

    /// Begin buffering thread-switch replay cells so the final scrollback write can reuse the
    /// resize-reflow tail renderer.
    BeginThreadSwitchHistoryReplayBuffer,

    InsertHistoryCell(Box<dyn HistoryCell>),

    /// Finish buffering initial resume replay after all replay events have been queued.
    EndInitialHistoryReplayBuffer,

    /// Replace the contiguous run of streaming `AgentMessageCell`s at the end of
    /// the transcript with a single `AgentMarkdownCell` that stores the raw
    /// markdown source and re-renders from it on resize.
    ///
    /// Emitted by `ChatWidget::flush_answer_stream_with_separator` after stream
    /// finalization. The `App` handler walks backward through `transcript_cells`
    /// to find the `AgentMessageCell` run and splices in the consolidated cell.
    /// The `cwd` keeps local file-link display stable across the final re-render.
    /// `scrollback_reflow` lets table-tail finalization force the already-emitted
    /// terminal scrollback to be rebuilt from the consolidated source-backed cell.
    /// `deferred_history_cell` lets callers add the final stream tail to the
    /// transcript without first writing its provisional render to scrollback.
    ConsolidateAgentMessage {
        source: String,
        cwd: PathBuf,
        inline_visualization_context: Option<InlineVisualizationContext>,
        scrollback_reflow: ConsolidationScrollbackReflow,
        deferred_history_cell: Option<Box<dyn HistoryCell>>,
    },

    /// Replace the contiguous run of streaming `ProposedPlanStreamCell`s at the
    /// end of the transcript with a single source-backed `ProposedPlanCell`.
    ///
    /// Emitted by `ChatWidget::on_plan_item_completed` after plan stream
    /// finalization.
    ConsolidateProposedPlan(String),

    StartCommitAnimation,
    StopCommitAnimation,
    CommitTick,

    /// Update the current reasoning effort in the running app and widget.
    UpdateReasoningEffort(Option<ReasoningEffort>),

    /// Update the current model slug in the running app and widget.
    UpdateModel(String),

    /// Update the current model selection and provider in one thread-settings update.
    UpdateModelAndProvider {
        model: String,
        provider_id: String,
        effort: Option<ReasoningEffort>,
    },

    /// Update the model selection from the web UI and report successful changes.
    UpdateWebUiModelAndProvider {
        model: String,
        provider_id: String,
        effort: Option<ReasoningEffort>,
    },

    /// Update the current personality in the running app and widget.
    UpdatePersonality(Personality),

    /// Finish a settings selection after its preceding update events have been applied.
    SettingsSelectionClosed,
    /// Run after any nested settings events emitted while handling the close event.
    SettingsSelectionSettled,

    /// Persist the selected model and reasoning effort to the appropriate config.
    PersistModelSelection {
        model: String,
        effort: Option<ReasoningEffort>,
    },

    /// Persist the selected personality to the appropriate config.
    PersistPersonalitySelection {
        personality: Personality,
    },

    /// Persist the selected service tier to the appropriate config.
    PersistServiceTierSelection {
        service_tier: Option<String>,
    },

    /// Invoke one approved slash command from a session extension.
    InvokeSessionExtensionCommand {
        thread_id: ThreadId,
        extension_id: String,
        command: String,
        arguments: Vec<String>,
    },

    /// Deliver the result of an asynchronous session-extension command.
    SessionExtensionCommandCompleted {
        result: Result<(), String>,
    },

    /// Open the reasoning selection popup after picking a model.
    OpenReasoningPopup {
        model: ModelPreset,
    },

    /// Open the explicit Max/Ultra reasoning selection popup for a model.
    OpenAdvancedReasoningPopup {
        model: ModelPreset,
    },

    /// Apply an advanced reasoning effort to the active conversation without changing defaults.
    ApplyAdvancedReasoning {
        model: String,
        provider_id: String,
        effort: ReasoningEffort,
    },

    /// Open the Plan-mode reasoning scope prompt for the selected model/effort.
    OpenPlanReasoningScopePrompt {
        model: String,
        effort: Option<ReasoningEffort>,
        provider_id: String,
    },

    /// Open the full model picker (non-auto models).
    OpenAllModelsPopup {
        models: Vec<ModelPreset>,
    },

    /// Open the confirmation prompt before enabling full access mode.
    OpenFullAccessConfirmation {
        preset: ApprovalPreset,
        return_to_permissions: bool,
        profile_selection: Option<PermissionProfileSelection>,
    },

    /// Update the current approval policy in the running app and widget.
    UpdateAskForApprovalPolicy(AskForApproval),

    /// Update the current built-in active permission profile in the running app and widget.
    UpdateActivePermissionProfile(ActivePermissionProfile),

    /// Select a named permission profile, optionally applying built-in mode settings too.
    SelectPermissionProfile(PermissionProfileSelection),

    /// Update feature flags and persist them to the top-level config.
    UpdateFeatureFlags {
        updates: Vec<(Feature, bool)>,
    },

    /// Persist a token usage optimizer reduction level.
    UpdateTokenUsageOptimizerLevel {
        level: String,
    },

    OpenModelRouterSettings,
    ModelRouterSettingsOpened {
        result: Result<xedoc_app_server_protocol::ModelRouterSettingsOpenResponse, String>,
        thread_id: Option<ThreadId>,
    },
    ModelRouterSettingsResponse {
        response: xedoc_app_server_protocol::ExtensionInteractionRequestResponse,
        jev_api_key: Option<ProviderApiKey>,
        host_action: Option<ModelRouterSettingsHostAction>,
        thread_id: Option<ThreadId>,
    },
    ModelRouterSettingsHostAction {
        action: ModelRouterSettingsHostAction,
        thread_id: Option<ThreadId>,
    },
    ModelRouterSettingsResponded {
        result: Result<xedoc_app_server_protocol::ModelRouterSettingsRespondResponse, String>,
        host_action: Option<ModelRouterSettingsHostAction>,
        thread_id: Option<ThreadId>,
    },
    ModelRouterModeReadLoaded {
        result: Result<xedoc_app_server_protocol::ModelRouterModeReadResponse, String>,
        thread_id: Option<ThreadId>,
    },
    OpenModelPicker,
    ModelRouterModeCycleRequested {
        direction: xedoc_app_server_protocol::ModelRouterModeCycleDirection,
    },
    ModelRouterModeCycleLoaded {
        result: Result<xedoc_app_server_protocol::ModelRouterModeCycleResponse, String>,
        thread_id: ThreadId,
    },
    ModelRouterAbControlLoaded {
        result: Result<(), String>,
    },

    /// Deliver the model-router browser report capability URL.
    ModelRouterReportOpenLoaded {
        result: Result<xedoc_app_server_protocol::ModelRouterReportOpenResponse, String>,
    },

    /// Fetch durable token-usage optimizer aggregates from the active app-server.
    TokenUsageOptimizerStatsRequested,

    /// Deliver token-usage optimizer aggregates to the chat widget.
    TokenUsageOptimizerStatsLoaded {
        result: Result<xedoc_app_server_protocol::TokenUsageOptimizerReadResponse, String>,
    },
    TokenUsageOptimizerReportRequested {
        days: Option<u32>,
    },
    TokenUsageOptimizerReportLoaded {
        result: Result<xedoc_app_server_protocol::TokenUsageOptimizerReportResponse, String>,
    },
    /// Reset durable token-usage optimizer aggregates.
    TokenUsageOptimizerStatsResetRequested,

    /// Update generated session-name settings and persist them to config.toml.
    UpdateAutoSessionNameSetting {
        enabled: bool,
    },

    /// Update whether the rate limit switch prompt has been acknowledged for the session.
    UpdateRateLimitSwitchPromptHidden(bool),

    /// Update the Plan-mode-specific reasoning effort in memory.
    UpdatePlanModeReasoningEffort(Option<ReasoningEffort>),

    /// Persist the acknowledgement flag for the rate limit switch prompt.
    PersistRateLimitSwitchPromptHidden,

    /// Persist the Plan-mode-specific reasoning effort.
    PersistPlanModeReasoningEffort(Option<ReasoningEffort>),

    /// Persist the acknowledgement flag for the model migration prompt.
    PersistModelMigrationPromptAcknowledged {
        from_model: String,
        to_model: String,
    },

    /// Re-open the approval presets popup.
    OpenApprovalsPopup,

    /// Open the skills list popup.
    OpenSkillsList,

    /// Open the skills enable/disable picker.
    OpenManageSkillsPopup,

    /// Enable or disable a skill by path.
    SetSkillEnabled {
        path: AbsolutePathBuf,
        enabled: bool,
    },

    /// Enable or disable a hook by stable hook key.
    SetHookEnabled {
        key: String,
        enabled: bool,
    },

    /// Trust the current definition for a hook by stable hook key.
    TrustHook {
        key: String,
        current_hash: String,
    },

    /// Trust the current definitions for one or more hooks by stable hook key.
    TrustHooks {
        updates: Vec<HookTrustUpdate>,
    },

    /// Result of persisting hook enabled state.
    HookEnabledSet {
        key: String,
        enabled: bool,
        result: Result<(), String>,
    },

    /// Result of persisting hook trust state.
    HookTrusted {
        result: Result<(), String>,
    },

    /// Notify that the manage skills popup was closed.
    ManageSkillsClosed,

    /// Re-open the permissions presets popup.
    OpenPermissionsPopup,

    /// Open the branch picker option from the review popup.
    OpenReviewBranchPicker(PathBuf),

    /// Open the commit picker option from the review popup.
    OpenReviewCommitPicker(PathBuf),

    /// Open the custom prompt option from the review popup.
    OpenReviewCustomPrompt,

    /// Submit a user message with an explicit collaboration mask.
    SubmitUserMessageWithMode {
        text: String,
        collaboration_mode: CollaborationModeMask,
    },

    /// Open the approval popup.
    FullScreenApprovalRequest(ApprovalRequest),

    /// Launch the external editor after a normal draw has completed.
    LaunchExternalEditor,

    /// Async update of the current git branch for status line rendering.
    StatusLineBranchUpdated {
        cwd: PathBuf,
        branch: Option<String>,
    },
    /// Async update of Git summary fields for status line rendering.
    StatusLineGitSummaryUpdated {
        cwd: PathBuf,
        summary: StatusLineGitSummary,
    },
    /// Async output from the external status-line command.
    StatusLineCommandUpdated {
        request_id: u64,
        line: Option<Line<'static>>,
    },
    /// Apply a user-confirmed status-line item ordering/selection.
    StatusLineSetup {
        item_ids: Vec<String>,
        use_theme_colors: bool,
        command: Option<xedoc_config::types::StatusLineCommand>,
    },
    /// Dismiss the status-line setup UI without changing config.
    StatusLineSetupCancelled,

    /// Persist a provider spend-budget selection.
    ProviderBudgetUpdate {
        provider_id: String,
        budget: ProviderBudget,
    },
    /// Open the budget-kind selector for a provider.
    OpenProviderBudget {
        provider_id: String,
    },
    /// Prompt for the USD amount of a provider budget, optionally after a validation error.
    OpenProviderBudgetValue {
        provider_id: String,
        kind: xedoc_config::types::ProviderBudgetKind,
        error: Option<String>,
    },
    /// Select the monthly reset day after the USD amount was entered.
    OpenProviderBudgetResetDay {
        provider_id: String,
        usd: f64,
    },
    /// Refresh provider-budget consumption from the local state database.
    RefreshProviderBudgetUsage,
    /// Apply consumption only if the originating budget configuration is still current.
    ProviderBudgetUsageLoaded {
        generation: u64,
        budgets: std::collections::HashMap<String, ProviderBudget>,
        usage: Vec<ProviderBudgetUsage>,
    },

    /// Apply a user-confirmed terminal-title item ordering/selection.
    TerminalTitleSetup {
        item_ids: Vec<String>,
    },
    /// Apply a temporary terminal-title preview while the setup UI is open.
    TerminalTitleSetupPreview {
        item_ids: Vec<String>,
    },
    /// Dismiss the terminal-title setup UI without changing config.
    TerminalTitleSetupCancelled,

    /// Apply a user-confirmed syntax theme selection.
    SyntaxThemeSelected {
        name: String,
    },

    /// Runtime syntax theme preview changed; refresh theme-derived UI colors.
    SyntaxThemePreviewed,

    /// Open set/remove actions for the selected keymap action.
    OpenKeymapActionMenu {
        context: String,
        action: String,
    },

    /// Open binding selection before replacing one binding for an action.
    OpenKeymapReplaceBindingMenu {
        context: String,
        action: String,
    },

    /// Open key capture for the selected keymap action.
    OpenKeymapCapture {
        context: String,
        action: String,
        intent: KeymapEditIntent,
    },

    /// Open the keymap keypress inspector.
    OpenKeymapDebug,

    /// Apply a captured key to the selected keymap action.
    KeymapCaptured {
        context: String,
        action: String,
        key: String,
        intent: KeymapEditIntent,
    },

    /// Remove the custom root binding for the selected keymap action.
    KeymapCleared {
        context: String,
        action: String,
    },
}

/// One configured provider's current budget consumption.
#[derive(Clone, Debug)]
pub struct ProviderBudgetUsage {
    /// Provider configuration key.
    pub provider_id: String,
    /// Configured budget for the current timeframe, in USD.
    pub budget_usd: f64,
    /// Priced usage in the current timeframe, in USD.
    pub used_usd: f64,
    /// Current budget consumption, rounded for display.
    pub percentage: i64,
}

/// Named profile selection to apply after any required UI guardrails complete.
#[derive(Debug, Clone)]
pub struct PermissionProfileSelection {
    pub profile_id: String,
    pub approval_policy: Option<AskForApproval>,
    pub display_label: String,
}

/// The exit strategy requested by the UI layer.
///
/// Most user-initiated exits should use `ShutdownFirst` so core cleanup runs and the UI exits only
/// after core acknowledges completion. `Immediate` is an escape hatch for cases where shutdown has
/// already completed (or is being bypassed) and the UI loop should terminate right away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitMode {
    /// Shutdown core and exit after completion.
    ShutdownFirst,
    /// Exit the UI loop immediately without waiting for shutdown.
    ///
    /// This skips `Op::Shutdown`, so any in-flight work may be dropped and
    /// cleanup that normally runs before `ShutdownComplete` can be missed.
    Immediate,
}
