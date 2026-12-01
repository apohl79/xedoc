use std::borrow::Cow;
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::collections::HashSet;
use std::fmt::Debug;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use crate::agent::AgentControl;
use crate::agent::AgentStatus;
use crate::agent::agent_status_from_event;
use crate::agent::status::is_final;
use crate::agent_communication::AgentCommunicationContext;
use crate::agent_communication::AgentCommunicationKind;
use crate::audio_preparation::prepare_response_items as prepare_audio_response_items;
use crate::build_available_skills;
use crate::compact;
use crate::config::ManagedFeatures;
use crate::context::ApprovedCommandPrefixSaved;
use crate::context::AvailableSkillsInstructions;
use crate::context::ContextualUserFragment;
use crate::context::MultiAgentModeInstructions;
use crate::context::NetworkRuleSaved;
use crate::context::PersonalitySpecInstructions;
use crate::context::world_state::WorldState;
use crate::context::world_state::WorldStateSnapshot;
use crate::current_time::TimeProvider;
use crate::default_skill_metadata_budget;
use crate::environment_selection::TurnEnvironmentSnapshot;
use crate::exec_policy::BANNED_PREFIX_SUGGESTIONS;
use crate::exec_policy::ExecPolicyManager;
use crate::exec_policy::default_policy_path;
use crate::image_preparation::prepare_response_items as prepare_image_response_items;
use crate::parse_turn_item;
use crate::session::step_context::StepContext;
use crate::session::turn_context::TurnEnvironment;
use crate::session_prefix::format_inter_agent_completion_message;
use crate::skills::SkillRenderSideEffects;
use crate::skills_load_input_from_config;
use crate::turn_metadata::TurnMetadataState;
use crate::turn_timing::now_unix_timestamp_ms;
use async_channel::Receiver;
use async_channel::Sender;
use chrono::Local;
use chrono::Utc;
use futures::future::BoxFuture;
use futures::future::Shared;
use futures::prelude::*;
use rmcp::model::RequestId;
use serde_json::Value;
use tokio::sync::Mutex;
use tokio::sync::RwLock;
use tokio::sync::oneshot;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use toml::Value as TomlValue;
use tracing::Instrument;
use tracing::debug;
use tracing::error;
use tracing::info;
use tracing::info_span;
use tracing::instrument;
use tracing::warn;
use uuid::Uuid;
use xedoc_config::types::AuthKeyringBackendKind;
use xedoc_config::types::OAuthCredentialsStoreMode;
use xedoc_core_skills::injection::HostSkillsCatalogInWorldState;
use xedoc_exec_server::EnvironmentManager;
use xedoc_execpolicy::prefix_rule_migration;
use xedoc_extension_api::ExtensionDataInit;
use xedoc_extension_api::LoadedUserInstructions;
use xedoc_extension_api::PromptFragment;
use xedoc_extension_api::PromptSlot;
use xedoc_extension_api::TurnContextContributionInput;
use xedoc_extension_api::UserInstructionsProvider;
use xedoc_features::FEATURES;
use xedoc_features::Feature;
use xedoc_features::unstable_features_warning_event;
use xedoc_hooks::Hooks;
use xedoc_hooks::HooksConfig;
use xedoc_hooks::PermissionRequestDecision;
use xedoc_login::AuthManager;
use xedoc_login::XedocAuth;
use xedoc_login::auth_env_telemetry::collect_auth_env_telemetry;
use xedoc_mcp::McpConnectionManager;
use xedoc_mcp::McpResourceClient;
use xedoc_mcp::McpRuntime;
use xedoc_mcp::McpRuntimeContext;
use xedoc_models_manager::manager::RefreshStrategy;
use xedoc_models_manager::manager::SharedModelsManager;
use xedoc_network_proxy::NetworkProxy;
use xedoc_network_proxy::NetworkProxyAuditMetadata;
use xedoc_network_proxy::normalize_host;
use xedoc_otel::current_span_trace_id;
use xedoc_otel::current_span_w3c_trace_context;
use xedoc_otel::set_parent_from_w3c_trace_context;
use xedoc_protocol::SessionId;
use xedoc_protocol::ThreadId;
use xedoc_protocol::approvals::ElicitationRequest;
use xedoc_protocol::approvals::ElicitationRequestEvent;
use xedoc_protocol::approvals::ExecPolicyAmendment;
use xedoc_protocol::approvals::NetworkPolicyAmendment;
use xedoc_protocol::approvals::NetworkPolicyRuleAction;
use xedoc_protocol::config_types::AutoCompactTokenLimitScope;
use xedoc_protocol::config_types::ModeKind;
use xedoc_protocol::config_types::SERVICE_TIER_DEFAULT_REQUEST_VALUE;
use xedoc_protocol::config_types::Settings;
use xedoc_protocol::config_types::WebSearchMode;
use xedoc_protocol::dynamic_tools::DynamicToolResponse;
use xedoc_protocol::dynamic_tools::DynamicToolSpec;
use xedoc_protocol::items::EnteredReviewModeItem;
use xedoc_protocol::items::TurnItem;
use xedoc_protocol::items::UserMessageItem;
use xedoc_protocol::models::ActivePermissionProfile;
use xedoc_protocol::models::AdditionalPermissionProfile;
use xedoc_protocol::models::BaseInstructions;
use xedoc_protocol::models::PermissionProfile;
use xedoc_protocol::models::SandboxEnforcement;
use xedoc_protocol::models::format_allow_prefixes;
use xedoc_protocol::openai_models::ModelInfo;
use xedoc_protocol::permissions::FileSystemSandboxPolicy;
use xedoc_protocol::permissions::NetworkSandboxPolicy;
use xedoc_protocol::protocol::AdditionalContextEntry;
use xedoc_protocol::protocol::FileChange;
use xedoc_protocol::protocol::HasLegacyEvent;
use xedoc_protocol::protocol::InterAgentCommunication;
use xedoc_protocol::protocol::ItemCompletedEvent;
use xedoc_protocol::protocol::ItemStartedEvent;
use xedoc_protocol::protocol::MultiAgentVersion;
use xedoc_protocol::protocol::RawResponseItemEvent;
use xedoc_protocol::protocol::RolloutItem;
use xedoc_protocol::protocol::SessionSource;
use xedoc_protocol::protocol::SubAgentSource;
use xedoc_protocol::protocol::ThreadHistoryMode;
use xedoc_protocol::protocol::ThreadSource;
use xedoc_protocol::protocol::TurnAbortReason;
use xedoc_protocol::protocol::TurnContextItem;
use xedoc_protocol::protocol::TurnEnvironmentSelection;
use xedoc_protocol::protocol::TurnEnvironmentSelections;
use xedoc_protocol::protocol::W3cTraceContext;
use xedoc_protocol::protocol::WorldStateItem;
use xedoc_protocol::request_permissions::PermissionGrantScope;
use xedoc_protocol::request_permissions::RequestPermissionProfile;
use xedoc_protocol::request_permissions::RequestPermissionsArgs;
use xedoc_protocol::request_permissions::RequestPermissionsEvent;
use xedoc_protocol::request_permissions::RequestPermissionsResponse;
use xedoc_protocol::request_user_input::RequestUserInputArgs;
use xedoc_protocol::request_user_input::RequestUserInputResponse;
use xedoc_rmcp_client::ElicitationResponse;
use xedoc_rollout::state_db;
use xedoc_sandboxing::policy_transforms::intersect_permission_profiles;
use xedoc_script_protocol::InteractionSurface;
use xedoc_shell_command::parse_command::parse_command;
use xedoc_terminal_detection::user_agent;
use xedoc_thread_store::CreateThreadParams;
use xedoc_thread_store::LiveThread;
use xedoc_thread_store::LiveThreadInitGuard;
use xedoc_thread_store::LocalThreadStore;
use xedoc_thread_store::ReadThreadParams;
use xedoc_thread_store::ResumeThreadParams;
use xedoc_thread_store::ThreadPersistenceMetadata;
use xedoc_thread_store::ThreadStore;
use xedoc_utils_path_uri::PathUri;

use crate::client::ModelClient;
use crate::config::Config;
use crate::config::Constrained;
use crate::config::ConstraintResult;
use crate::config::PermissionProfileSnapshot;
use crate::config::PermissionProfileState;
use crate::config::StartedNetworkProxy;
use crate::config::resolve_web_search_mode_for_turn;
use crate::context_manager::ContextManager;
use crate::hook_runtime::run_permission_request_hooks;
use crate::tools::hook_names::HookToolName;
use crate::tools::sandboxing::PermissionRequestPayload;
use crate::xedoc_thread::ThreadConfigSnapshot;
use xedoc_config::CONFIG_TOML_FILE;
use xedoc_config::ConfigLayerSource;
use xedoc_config::ConfigLayerStackOrdering;
use xedoc_config::types::McpServerConfig;
use xedoc_model_provider_info::ModelProviderInfo;
use xedoc_protocol::error::Result as XedocResult;
use xedoc_protocol::error::XedocErr;

pub(crate) mod ab_pairs;
mod config_lock;
pub(crate) mod context_window;
mod deferred_model_catalog;
mod deferred_submissions;
mod handlers;
mod inject;
mod input_delivery;
mod input_queue;
mod mcp;
mod mcp_runtime;
mod model_router_availability;
pub(crate) mod model_router_script_context;
mod model_router_usage;
pub(crate) mod multi_agents;
mod remote_activity;
mod rename_session;
mod review;
mod rollout_budget;
mod rollout_reconstruction;
#[allow(clippy::module_inception)]
pub(crate) mod session;
mod session_name;
pub(crate) mod step_context;
pub(crate) mod time_reminder;
mod token_budget;
pub(crate) mod turn;
pub(crate) mod turn_context;
mod world_state;
use self::config_lock::export_config_lock_if_configured;
use self::config_lock::validate_config_lock_if_configured;
use self::deferred_model_catalog::DeferredModelCatalog;
use self::handlers::submission_loop;
pub(crate) use self::input_queue::InputQueueActivity;
pub(crate) use self::input_queue::TurnInput;
pub(crate) use self::input_queue::TurnInputQueue;
pub use self::mcp_runtime::McpRuntimeSnapshot;
use self::review::spawn_review_thread;
use self::session::Session;
use self::session::SessionConfiguration;
pub(crate) use self::session::SessionSettingsUpdate;
use self::turn_context::TurnContext;
use self::turn_context::TurnSkillsContext;

#[derive(Debug, PartialEq)]
pub enum SteerInputError {
    NoActiveTurn(Vec<UserInput>),
    ExpectedTurnMismatch { expected: String, actual: String },
    ActiveTurnNotSteerable { turn_kind: NonSteerableTurnKind },
    EmptyInput,
}

impl SteerInputError {
    fn to_error_event(&self) -> ErrorEvent {
        match self {
            Self::NoActiveTurn(_) => ErrorEvent {
                message: "no active turn to steer".to_string(),
                xedoc_error_info: Some(XedocErrorInfo::BadRequest),
            },
            Self::ExpectedTurnMismatch { expected, actual } => ErrorEvent {
                message: format!("expected active turn id `{expected}` but found `{actual}`"),
                xedoc_error_info: Some(XedocErrorInfo::BadRequest),
            },
            Self::ActiveTurnNotSteerable { turn_kind } => {
                let turn_kind_label = match turn_kind {
                    NonSteerableTurnKind::Review => "review",
                    NonSteerableTurnKind::Compact => "compact",
                };
                ErrorEvent {
                    message: format!("cannot steer a {turn_kind_label} turn"),
                    xedoc_error_info: Some(XedocErrorInfo::ActiveTurnNotSteerable {
                        turn_kind: *turn_kind,
                    }),
                }
            }
            Self::EmptyInput => ErrorEvent {
                message: "input must not be empty".to_string(),
                xedoc_error_info: Some(XedocErrorInfo::BadRequest),
            },
        }
    }
}

/// Notes from the previous real user turn.
///
/// Conceptually this is the same role that `previous_model` used to fill, but
/// it can carry other prior-turn settings that matter when constructing
/// sensible state-change diffs or full-context reinjection, such as model
/// switches or compaction compatibility.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PreviousTurnSettings {
    pub(crate) model: String,
    pub(crate) comp_hash: Option<String>,
}

pub(crate) struct LiveForkHydration {
    pub(crate) reference_context_item: Option<TurnContextItem>,
    pub(crate) world_state_baseline: Option<WorldStateSnapshot>,
    pub(crate) token_info: Option<TokenUsageInfo>,
}

use crate::SkillsService;
use crate::exec_policy::ExecPolicyUpdateError;
use crate::mcp::McpManager;
use crate::network_policy_decision::execpolicy_network_rule_amendment;
use crate::rollout::map_session_init_error;
use crate::session_startup_prewarm::SessionStartupPrewarmHandle;
use crate::shell;
use crate::state::AutoCompactWindowIds;
use crate::state::AutoCompactWindowSnapshot;
use crate::state::PendingRequestPermissions;
use crate::state::SessionServices;
use crate::state::SessionState;
use crate::tasks::ReviewTask;
use crate::tools::network_approval::NetworkApprovalService;
use crate::tools::network_approval::build_blocked_request_observer;
use crate::tools::network_approval::build_network_policy_decider;
use crate::tools::sandboxing::ApprovalStore;
use crate::turn_timing::TurnTimingState;
use crate::turn_timing::record_turn_ttfm_metric;
use crate::unified_exec::UnifiedExecProcessManager;
use xedoc_core_plugins::PluginsManager;
use xedoc_git_utils::get_git_repo_root;
use xedoc_mcp::McpConfig;
use xedoc_mcp::effective_mcp_servers;
use xedoc_otel::SessionTelemetry;
use xedoc_otel::THREAD_STARTED_METRIC;
use xedoc_otel::TelemetryAuthMode;
use xedoc_protocol::ResponseItemId;
use xedoc_protocol::config_types::CollaborationMode;
use xedoc_protocol::config_types::Personality;
use xedoc_protocol::config_types::ReasoningSummary as ReasoningSummaryConfig;
use xedoc_protocol::models::LocalImagePreparation;
use xedoc_protocol::models::ResponseInputItem;
use xedoc_protocol::models::ResponseItem;
use xedoc_protocol::protocol::ApplyPatchApprovalRequestEvent;
use xedoc_protocol::protocol::AskForApproval;
use xedoc_protocol::protocol::CompactedItem;
use xedoc_protocol::protocol::DeprecationNoticeEvent;
use xedoc_protocol::protocol::ErrorEvent;
use xedoc_protocol::protocol::Event;
use xedoc_protocol::protocol::EventMsg;
use xedoc_protocol::protocol::ExecApprovalRequestEvent;
use xedoc_protocol::protocol::InitialHistory;
use xedoc_protocol::protocol::McpServerRefreshConfig;
use xedoc_protocol::protocol::ModelRerouteEvent;
use xedoc_protocol::protocol::ModelRerouteReason;
use xedoc_protocol::protocol::ModelVerification;
use xedoc_protocol::protocol::ModelVerificationEvent;
use xedoc_protocol::protocol::NetworkApprovalContext;
use xedoc_protocol::protocol::NonSteerableTurnKind;
use xedoc_protocol::protocol::Op;
use xedoc_protocol::protocol::RateLimitSnapshot;
use xedoc_protocol::protocol::RequestUserInputEvent;
use xedoc_protocol::protocol::ReviewDecision;
use xedoc_protocol::protocol::SandboxPolicy;
use xedoc_protocol::protocol::SessionConfiguredEvent;
use xedoc_protocol::protocol::SessionNetworkProxyRuntime;
use xedoc_protocol::protocol::StreamErrorEvent;
use xedoc_protocol::protocol::Submission;
use xedoc_protocol::protocol::TokenCountEvent;
use xedoc_protocol::protocol::TokenUsage;
use xedoc_protocol::protocol::TokenUsageInfo;
use xedoc_protocol::protocol::TurnModerationMetadataEvent;
use xedoc_protocol::protocol::WarningEvent;
use xedoc_protocol::protocol::XedocErrorInfo;
use xedoc_protocol::user_input::UserInput;
use xedoc_tools::UnifiedExecShellMode;
use xedoc_utils_absolute_path::AbsolutePathBuf;

/// Queue and lifecycle endpoints for a running [`Session`].
///
/// Runtime state lives on `Session`; keeping these endpoints separate lets all
/// submission senders be dropped to terminate the session loop. The shared
/// completion future observes that shutdown.
pub(crate) struct SessionIo {
    pub(crate) tx_sub: Sender<Submission>,
    pub(crate) rx_event: Receiver<Event>,
    pub(crate) deferred_submissions: Option<Arc<deferred_submissions::DeferredSubmissions>>,
    // Last known status of the agent.
    pub(crate) agent_status: watch::Receiver<AgentStatus>,
    // Shared future for the background submission loop completion so multiple
    // callers can wait for shutdown.
    pub(crate) session_loop_termination: SessionLoopTermination,
}

pub(crate) type SessionLoopTermination = Shared<BoxFuture<'static, ()>>;

pub(crate) struct SessionSpawnArgs {
    pub(crate) config: Config,
    pub(crate) allow_provider_model_fallback: bool,
    pub(crate) user_instructions: LoadedUserInstructions,
    pub(crate) user_instructions_provider: Option<Arc<dyn UserInstructionsProvider>>,
    pub(crate) installation_id: String,
    pub(crate) auth_manager: Arc<AuthManager>,
    pub(crate) models_manager: SharedModelsManager,
    pub(crate) environment_manager: Arc<EnvironmentManager>,
    pub(crate) skills_service: Arc<SkillsService>,
    pub(crate) plugins_manager: Arc<PluginsManager>,
    pub(crate) mcp_manager: Arc<McpManager>,
    pub(crate) extensions: Arc<xedoc_extension_api::ExtensionRegistry<crate::config::Config>>,
    pub(crate) conversation_history: InitialHistory,
    pub(crate) requested_history_mode: Option<ThreadHistoryMode>,
    pub(crate) session_source: SessionSource,
    pub(crate) forked_from_thread_id: Option<ThreadId>,
    pub(crate) parent_thread_id: Option<ThreadId>,
    pub(crate) thread_source: Option<ThreadSource>,
    pub(crate) originator: String,
    pub(crate) agent_control: AgentControl,
    pub(crate) dynamic_tools: Vec<DynamicToolSpec>,
    pub(crate) metrics_service_name: Option<String>,
    pub(crate) inherited_exec_policy: Option<Arc<ExecPolicyManager>>,
    pub(crate) inherited_environments: Option<TurnEnvironmentSnapshot>,
    pub(crate) user_shell_override: Option<shell::Shell>,
    pub(crate) parent_trace: Option<W3cTraceContext>,
    pub(crate) environment_selections: Vec<TurnEnvironmentSelection>,
    pub(crate) thread_extension_init: ExtensionDataInit,
    pub(crate) supports_openai_form_elicitation: bool,
    pub(crate) thread_store: Arc<dyn ThreadStore>,
    pub(crate) external_time_provider: Option<Arc<dyn TimeProvider>>,
    pub(crate) inherited_multi_agent_version: Option<MultiAgentVersion>,
}

pub(crate) fn resolve_multi_agent_version(
    conversation_history: &InitialHistory,
    inherited_multi_agent_version: Option<MultiAgentVersion>,
) -> Option<MultiAgentVersion> {
    if inherited_multi_agent_version == Some(MultiAgentVersion::Disabled) {
        return Some(MultiAgentVersion::Disabled);
    }

    conversation_history
        .get_multi_agent_version()
        .or(inherited_multi_agent_version)
        .or(match conversation_history {
            InitialHistory::New | InitialHistory::Cleared => None,
            // Threads created before runtime metadata existed keep the legacy V1 tool surface.
            InitialHistory::Resumed(_) | InitialHistory::Forked(_) => Some(MultiAgentVersion::V1),
        })
}

pub(crate) const INITIAL_SUBMIT_ID: &str = "";
pub(crate) const SUBMISSION_CHANNEL_CAPACITY: usize = 512;
const CYBER_VERIFY_URL: &str = "https://chatgpt.com/cyber";
const CYBER_SAFETY_URL: &str = "https://developers.openai.com/codex/concepts/cyber-safety";
const SCRIPTED_INTERACTION_MAX_LIFETIME_SECONDS: i64 = 5 * 60;

impl Session {
    pub(crate) async fn model_router_mode_revision(&self) -> u64 {
        // Availability may have changed while a classifier or approval was pending.
        let _ = self.model_router_session_mode().await;
        self.state.lock().await.model_router_mode_revision()
    }

    pub(crate) async fn set_model_router_session_mode(&self, mode: Option<String>) {
        self.state
            .lock()
            .await
            .set_model_router_session_mode(mode.clone());
        if let Some(state_db) = self.state_db()
            && let Err(error) = state_db
                .set_model_router_session_mode(&self.thread_id.to_string(), mode.as_deref())
                .await
        {
            tracing::warn!(%error, thread_id = %self.thread_id, "failed to persist model-router session mode");
        }
    }

    pub(crate) async fn arm_model_router_ab_next(&self) {
        self.model_router_ab.lock().await.arm_next();
    }

    pub(crate) async fn disable_model_router_ab(&self) {
        self.model_router_ab.lock().await.disable();
    }

    pub(crate) async fn begin_model_router_ab_root_turn(
        &self,
        orchestrator_route: xedoc_script_protocol::Route,
    ) {
        self.model_router_ab
            .lock()
            .await
            .begin_root_turn(orchestrator_route);
    }

    pub(crate) async fn record_model_router_ab_preference(
        &self,
        pair_id: &str,
        preference: crate::session::ab_pairs::AbPairPreference,
    ) -> bool {
        let record = {
            let mut ab = self.model_router_ab.lock().await;
            let Some(active) = ab.active.as_mut() else {
                return false;
            };
            if active.pair_id != pair_id || active.preference.is_some() {
                return false;
            }
            active.preference = Some(preference);
            xedoc_state::ModelRouterAbOutcomeRecord {
                pair_id: active.pair_id.clone(),
                thread_id: self.thread_id.to_string(),
                turn_id: active.turn_id.clone().unwrap_or_default(),
                routed_decision_id: active.routed_decision_id.clone(),
                orchestrator_decision_id: None,
                outcome: preference.as_str().to_string(),
                created_at: crate::turn_timing::now_unix_timestamp_ms() / 1_000,
            }
        };
        if let Some(state_db) = self.state_db()
            && let Err(error) = state_db.upsert_model_router_ab_outcome(&record).await
        {
            tracing::warn!(%error, pair_id, "failed to persist model-router A/B outcome");
        }
        true
    }

    pub(crate) async fn set_model_router_ab_decision_id(
        &self,
        pair_id: &str,
        router_decision_id: String,
    ) {
        self.model_router_ab
            .lock()
            .await
            .set_router_decision_id(pair_id, router_decision_id);
    }

    pub(crate) async fn start_model_router_ab_outcome(
        &self,
        pair_id: &str,
        turn_id: &str,
        routed_decision_id: Option<String>,
    ) {
        let record = {
            let mut ab = self.model_router_ab.lock().await;
            let Some(active) = ab.active.as_mut() else {
                return;
            };
            if active.pair_id != pair_id {
                return;
            }
            active.turn_id = Some(turn_id.to_string());
            active.routed_decision_id = routed_decision_id.clone();
            xedoc_state::ModelRouterAbOutcomeRecord {
                pair_id: active.pair_id.clone(),
                thread_id: self.thread_id.to_string(),
                turn_id: turn_id.to_string(),
                routed_decision_id,
                orchestrator_decision_id: None,
                outcome: "pending".to_string(),
                created_at: crate::turn_timing::now_unix_timestamp_ms() / 1_000,
            }
        };
        if let Some(state_db) = self.state_db()
            && let Err(error) = state_db.upsert_model_router_ab_outcome(&record).await
        {
            tracing::warn!(%error, pair_id, "failed to start model-router A/B outcome");
        }
    }

    pub(crate) async fn model_router_ab_pair_for_spawn(
        &self,
    ) -> Option<crate::session::ab_pairs::ActiveAbPair> {
        self.model_router_ab.lock().await.candidate_for_spawn()
    }

    pub(crate) async fn commit_model_router_ab_pair_for_spawn(&self, pair_id: &str) -> bool {
        self.model_router_ab.lock().await.commit_for_spawn(pair_id)
    }

    pub(crate) async fn restore_model_router_ab_pair_after_failed_spawn(&self, pair_id: &str) {
        self.model_router_ab
            .lock()
            .await
            .restore_after_failed_spawn(pair_id);
    }

    pub(crate) async fn remember_model_router_decision(&self, turn_id: &str, decision_id: String) {
        self.model_router_decision_ids
            .lock()
            .await
            .insert(turn_id.to_string(), decision_id);
    }

    pub(crate) async fn model_router_decision_id(&self, turn_id: &str) -> Option<String> {
        self.model_router_decision_ids
            .lock()
            .await
            .get(turn_id)
            .cloned()
    }

    /// Spawn and initialize a new session.
    pub(crate) async fn spawn(args: SessionSpawnArgs) -> XedocResult<(Arc<Self>, SessionIo)> {
        let parent_trace = match args.parent_trace {
            Some(trace) => {
                if xedoc_otel::context_from_w3c_trace_context(&trace).is_some() {
                    Some(trace)
                } else {
                    warn!("ignoring invalid thread spawn trace carrier");
                    None
                }
            }
            None => None,
        };
        let thread_spawn_span = info_span!("thread_spawn", otel.name = "thread_spawn");
        if let Some(trace) = parent_trace.as_ref() {
            let _ = set_parent_from_w3c_trace_context(&thread_spawn_span, trace);
        }
        Self::spawn_internal(SessionSpawnArgs {
            parent_trace,
            ..args
        })
        .instrument(thread_spawn_span)
        .await
    }

    async fn spawn_internal(args: SessionSpawnArgs) -> XedocResult<(Arc<Self>, SessionIo)> {
        let SessionSpawnArgs {
            mut config,
            allow_provider_model_fallback,
            user_instructions,
            user_instructions_provider,
            installation_id,
            auth_manager,
            models_manager,
            environment_manager,
            skills_service,
            plugins_manager,
            mcp_manager,
            extensions,
            conversation_history,
            requested_history_mode,
            session_source,
            forked_from_thread_id,
            parent_thread_id,
            thread_source,
            originator,
            agent_control,
            dynamic_tools,
            metrics_service_name,
            user_shell_override,
            inherited_exec_policy,
            inherited_environments,
            parent_trace: _,
            environment_selections,
            thread_extension_init,
            supports_openai_form_elicitation,
            thread_store,
            external_time_provider,
            inherited_multi_agent_version,
        } = args;
        let (tx_sub, rx_sub) = async_channel::bounded(SUBMISSION_CHANNEL_CAPACITY);
        let (tx_event, rx_event) = async_channel::unbounded();

        let LoadedUserInstructions {
            instructions: user_instructions,
            warnings: user_instruction_provider_warnings,
        } = user_instructions;
        // TODO(anp) pull startup_warnings out of Config
        config
            .startup_warnings
            .extend(user_instruction_provider_warnings);
        let exec_policy = if let Some(exec_policy) = &inherited_exec_policy {
            Arc::clone(exec_policy)
        } else {
            if !config
                .config_layer_stack
                .ignore_user_and_project_exec_policy_rules()
            {
                let xedoc_home = config.xedoc_home.clone();
                let policy_path = default_policy_path(xedoc_home.as_path());
                if let Err(err) = prefix_rule_migration(
                    xedoc_home.as_path(),
                    policy_path.as_path(),
                    BANNED_PREFIX_SUGGESTIONS,
                )
                .await
                {
                    tracing::warn!(error = %err, "failed to run prefix rule migration");
                }
            }
            Arc::new(
                ExecPolicyManager::load(&config.config_layer_stack)
                    .await
                    .map_err(|err| XedocErr::Fatal(format!("failed to load rules: {err}")))?,
            )
        };

        let config = Arc::new(config);
        let deferred_model_catalog = (matches!(
            conversation_history,
            InitialHistory::New | InitialHistory::Cleared
        ) && !session_source.is_non_root_agent()
            && config.model.is_some()
            && !allow_provider_model_fallback
            && config.config_lock_toml.is_none()
            && config.config_lock_export_dir.is_none()
            && (config.ephemeral || thread_store.supports_deferred_base_instructions()))
        .then(|| DeferredModelCatalog::new(Arc::clone(&models_manager), Arc::clone(&config)));
        let refresh_strategy = if session_source.is_non_root_agent() {
            xedoc_models_manager::manager::RefreshStrategy::Offline
        } else {
            xedoc_models_manager::manager::RefreshStrategy::OnlineIfUncached
        };
        if deferred_model_catalog.is_none()
            && (config.model.is_none()
                || !matches!(
                    refresh_strategy,
                    xedoc_models_manager::manager::RefreshStrategy::Offline
                ))
        {
            let _ = models_manager
                .list_models(refresh_strategy, config.http_client_factory())
                .await;
        }
        let model = if deferred_model_catalog.is_some() {
            config
                .model
                .clone()
                .expect("deferred catalog has a configured model")
        } else {
            models_manager
                .get_default_model(
                    &config.model,
                    allow_provider_model_fallback,
                    refresh_strategy,
                    config.http_client_factory(),
                )
                .await
        };
        if allow_provider_model_fallback
            && let Some(requested_model) = config.model.as_ref()
            && model != *requested_model
        {
            info!(
                model_provider = %config.model_provider_id,
                requested_model,
                fallback_model = %model,
                "replaced unavailable requested model with provider default"
            );
        }

        // Resolve base instructions for the session. Priority order:
        // 1. config.base_instructions override
        // 2. conversation history => session_meta.base_instructions
        // 3. base_instructions for current model
        let model_info = models_manager
            .get_model_info_for_provider(
                model.as_str(),
                config.model_provider_id.as_str(),
                &config.to_models_manager_config(),
            )
            .await;
        let multi_agent_version = config.multi_agent_version_override().or_else(|| {
            resolve_multi_agent_version(&conversation_history, inherited_multi_agent_version)
        });
        let history_mode = conversation_history.get_history_mode(
            requested_history_mode.unwrap_or_else(|| thread_store.default_history_mode()),
        );
        let base_instructions = config
            .base_instructions
            .clone()
            .or_else(|| conversation_history.get_base_instructions().map(|s| s.text))
            .unwrap_or_else(|| model_info.get_model_instructions(config.personality));

        // Dynamic tools are defined at thread start and persisted in rollout session metadata.
        let dynamic_tools = if dynamic_tools.is_empty() {
            conversation_history.get_dynamic_tools().unwrap_or_default()
        } else {
            dynamic_tools
        };
        // TODO (aibrahim): Consolidate config.model and config.model_reasoning_effort into config.collaboration_mode
        // to avoid extracting these fields separately and constructing CollaborationMode here.
        let collaboration_mode = CollaborationMode {
            mode: ModeKind::Default,
            settings: Settings {
                model: model.clone(),
                reasoning_effort: config.model_reasoning_effort.clone(),
                developer_instructions: None,
            },
        };
        let fast_mode_enabled = config.features.enabled(Feature::FastMode);
        let initial_service_tier_warning = deferred_model_catalog
            .is_none()
            .then(|| {
                unsupported_service_tier_warning(
                    config.service_tier.as_deref(),
                    fast_mode_enabled,
                    &model_info,
                )
            })
            .flatten();
        let service_tier = if deferred_model_catalog.is_some() {
            config.service_tier.clone().filter(|_| fast_mode_enabled)
        } else {
            get_service_tier(config.service_tier.clone(), fast_mode_enabled, &model_info)
        };
        let session_configuration = SessionConfiguration {
            provider: config.model_provider.clone(),
            collaboration_mode,
            model_reasoning_summary: config.model_reasoning_summary,
            service_tier,
            developer_instructions: config.developer_instructions.clone(),
            personality: config.personality,
            base_instructions,
            compact_prompt: config.compact_prompt.clone(),
            approval_policy: config.permissions.approval_policy.clone(),
            permission_profile_state: session_permission_profile_state_from_config(&config)?,
            environments: TurnEnvironmentSelections::new(
                config.cwd.clone(),
                environment_selections,
            ),
            environment_variables: None,
            hook_environment_attached: false,
            xedoc_home: config.xedoc_home.clone(),
            thread_name: None,
            original_config_do_not_use: Arc::clone(&config),
            model_was_explicitly_selected: config.model_was_explicitly_selected,
            metrics_service_name,
            app_server_client_name: None,
            app_server_client_version: None,
            session_source,
            history_mode,
            forked_from_thread_id,
            parent_thread_id,
            thread_source,
            originator,
            dynamic_tools,
            user_shell_override,
        };

        // Generate a unique ID for the lifetime of this session.
        let session_source_clone = session_configuration.session_source.clone();
        let (agent_status_tx, agent_status_rx) = watch::channel(AgentStatus::PendingInit);

        let session = Box::pin(Session::new(
            session_configuration,
            config.clone(),
            user_instructions,
            user_instructions_provider,
            installation_id,
            auth_manager.clone(),
            models_manager.clone(),
            exec_policy,
            tx_sub.clone(),
            tx_event.clone(),
            agent_status_tx.clone(),
            conversation_history,
            session_source_clone,
            skills_service,
            plugins_manager,
            mcp_manager.clone(),
            extensions,
            thread_extension_init,
            supports_openai_form_elicitation,
            agent_control,
            environment_manager,
            inherited_environments,
            thread_store,
            external_time_provider,
            multi_agent_version,
            deferred_model_catalog,
        ))
        .await
        .map_err(|e| {
            error!("Failed to create session: {e:#}");
            map_session_init_error(&e, &config.xedoc_home)
        })?;
        if let Some(message) = initial_service_tier_warning {
            session
                .send_event_raw(Event {
                    id: INITIAL_SUBMIT_ID.to_owned(),
                    msg: EventMsg::Warning(WarningEvent { message }),
                })
                .await;
        }
        let thread_id = session.thread_id;

        // This task will run until Op::Shutdown is received.
        let session_for_loop = Arc::clone(&session);
        let session_loop_handle = tokio::spawn(async move {
            submission_loop(session_for_loop, config, rx_sub)
                .instrument(info_span!("session_loop", thread_id = %thread_id))
                .await;
        });
        let io = SessionIo {
            tx_sub,
            rx_event,
            deferred_submissions: session
                .deferred_model_catalog
                .as_ref()
                .map(|catalog| Arc::clone(&catalog.submissions)),
            agent_status: agent_status_rx,
            session_loop_termination: session_loop_termination_from_handle(session_loop_handle),
        };

        Ok((session, io))
    }
}

impl SessionIo {
    /// Submit the `op` wrapped in a `Submission` with a unique ID.
    pub(crate) async fn submit(&self, op: Op) -> XedocResult<String> {
        self.submit_with_trace(op, /*trace*/ None).await
    }

    pub(crate) async fn submit_with_trace(
        &self,
        op: Op,
        trace: Option<W3cTraceContext>,
    ) -> XedocResult<String> {
        let id = new_submission_id();
        let sub = Submission {
            id: id.clone(),
            op,
            client_user_message_id: None,
            trace,
        };
        self.submit_with_id(sub).await?;
        Ok(id)
    }

    pub(crate) async fn submit_user_input_with_client_user_message_id(
        &self,
        op: Op,
        trace: Option<W3cTraceContext>,
        client_user_message_id: Option<String>,
    ) -> XedocResult<String> {
        debug_assert!(matches!(op, Op::UserInput { .. }));
        let id = new_submission_id();
        let sub = Submission {
            id: id.clone(),
            op,
            client_user_message_id,
            trace,
        };
        self.submit_with_id(sub).await?;
        Ok(id)
    }

    /// Use sparingly: prefer `submit()` so submission IDs are generated consistently.
    pub(crate) async fn submit_with_id(&self, mut sub: Submission) -> XedocResult<()> {
        if sub.trace.is_none() {
            sub.trace = current_span_w3c_trace_context();
        }
        let admission = self
            .deferred_submissions
            .as_ref()
            .map(|submissions| submissions.admit(&sub));
        if self.tx_sub.send(sub).await.is_err() {
            return Err(XedocErr::InternalAgentDied);
        }
        if let Some(admission) = admission {
            admission.commit();
        }
        Ok(())
    }

    pub(crate) async fn shutdown_and_wait(&self) -> XedocResult<()> {
        let session_loop_termination = self.session_loop_termination.clone();
        match self.submit(Op::Shutdown).await {
            Ok(_) => {}
            Err(XedocErr::InternalAgentDied) => {}
            Err(err) => return Err(err),
        }
        session_loop_termination.await;
        Ok(())
    }

    pub(crate) async fn next_event(&self) -> XedocResult<Event> {
        let event = self
            .rx_event
            .recv()
            .await
            .map_err(|_| XedocErr::InternalAgentDied)?;
        Ok(event)
    }

    pub(crate) async fn agent_status(&self) -> AgentStatus {
        self.agent_status.borrow().clone()
    }
}

/// Generate a core submission ID. App-server exposes submission IDs that
/// create turns as a public-facing turn ID.
///
/// Some use cases take advantage of the fact that these are UUID7 which
/// encodes a timestamp, so think carefully before changing this.
fn new_submission_id() -> String {
    Uuid::now_v7().to_string()
}

fn get_service_tier(
    configured_service_tier: Option<String>,
    fast_mode_enabled: bool,
    model_info: &ModelInfo,
) -> Option<String> {
    if !fast_mode_enabled {
        return None;
    }
    configured_service_tier.filter(|service_tier| {
        service_tier == SERVICE_TIER_DEFAULT_REQUEST_VALUE
            || model_info.supports_service_tier(service_tier)
    })
}

fn unsupported_service_tier_warning(
    configured_service_tier: Option<&str>,
    fast_mode_enabled: bool,
    model_info: &ModelInfo,
) -> Option<String> {
    let service_tier = configured_service_tier.filter(|service_tier| {
        fast_mode_enabled
            && *service_tier != SERVICE_TIER_DEFAULT_REQUEST_VALUE
            && !model_info.supports_service_tier(service_tier)
    })?;
    Some(format!(
        "Configured service tier `{service_tier}` is not advertised as supported for model `{}` and will be omitted from requests.",
        model_info.slug
    ))
}

fn session_permission_profile_state_from_config(
    config: &Config,
) -> XedocResult<PermissionProfileState> {
    Ok(config.permissions.permission_profile_state().clone())
}

pub(crate) fn session_loop_termination_from_handle(
    handle: JoinHandle<()>,
) -> SessionLoopTermination {
    async move {
        let _ = handle.await;
    }
    .boxed()
    .shared()
}

async fn thread_title_from_thread_store(
    live_thread: Option<&LiveThread>,
    thread_store: &Arc<dyn ThreadStore>,
    conversation_id: ThreadId,
) -> Option<String> {
    let thread = match live_thread {
        Some(live_thread) => {
            live_thread
                .read_thread(
                    /*include_archived*/ true, /*include_history*/ false,
                )
                .await
        }
        None => {
            thread_store
                .read_thread(ReadThreadParams {
                    thread_id: conversation_id,
                    include_archived: true,
                    include_history: false,
                })
                .await
        }
    }
    .ok()?;

    let title = thread.name.as_deref()?.trim();
    (!title.is_empty() && thread.preview.trim() != title).then(|| title.to_string())
}

fn push_prompt_fragment(
    fragment: PromptFragment,
    developer_sections: &mut Vec<String>,
    preamble_sections: &mut Vec<String>,
    contextual_user_sections: &mut Vec<String>,
    supplement_sections: &mut Vec<String>,
    separate_developer_sections: &mut Vec<String>,
) {
    match fragment.slot() {
        PromptSlot::DeveloperPolicy | PromptSlot::DeveloperCapabilities => {
            developer_sections.push(fragment.text().to_string());
        }
        PromptSlot::ContextualUser => {
            let text = fragment.text().to_string();
            match fragment.position {
                Some(xedoc_extension_api::PluginContextPosition::Preamble) => {
                    preamble_sections.push(text);
                }
                Some(xedoc_extension_api::PluginContextPosition::Supplement) => {
                    supplement_sections.push(text);
                }
                None => {
                    contextual_user_sections.push(text);
                }
            }
        }
        PromptSlot::SeparateDeveloper => {
            separate_developer_sections.push(fragment.text().to_string());
        }
    }
}

impl Session {
    fn managed_network_proxy_active_for_permission_profile(
        permission_profile: &PermissionProfile,
    ) -> bool {
        !matches!(permission_profile, PermissionProfile::Disabled)
    }

    /// Builds the `x-codex-beta-features` header value for this session.
    ///
    /// `ModelClient` is session-scoped and intentionally does not depend on the full `Config`, so
    /// we precompute the comma-separated list of enabled experimental feature keys at session
    /// creation time and thread it into the client.
    fn build_model_client_beta_features_header(config: &Config) -> Option<String> {
        let beta_features_header = FEATURES
            .iter()
            .filter_map(|spec| {
                let advertise_in_model_client_header =
                    spec.stage.experimental_menu_description().is_some()
                        || spec.id == Feature::RemoteCompactionV2;
                if advertise_in_model_client_header && config.features.enabled(spec.id) {
                    Some(spec.key)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join(",");

        if beta_features_header.is_empty() {
            None
        } else {
            Some(beta_features_header)
        }
    }

    async fn start_managed_network_proxy(
        spec: &crate::config::NetworkProxySpec,
        exec_policy: &xedoc_execpolicy::Policy,
        permission_profile: &PermissionProfile,
        network_policy_decider: Option<Arc<dyn xedoc_network_proxy::NetworkPolicyDecider>>,
        blocked_request_observer: Option<Arc<dyn xedoc_network_proxy::BlockedRequestObserver>>,
        managed_network_requirements_enabled: bool,
        audit_metadata: NetworkProxyAuditMetadata,
    ) -> anyhow::Result<(StartedNetworkProxy, SessionNetworkProxyRuntime)> {
        let spec = spec
            .with_exec_policy_network_rules(exec_policy)
            .map_err(|err| {
                tracing::warn!(
                    "failed to apply execpolicy network rules to managed proxy; continuing with configured network policy: {err}"
                );
                err
            })
            .unwrap_or_else(|_| spec.clone());
        let network_proxy = spec
            .start_proxy(
                permission_profile,
                network_policy_decider,
                blocked_request_observer,
                managed_network_requirements_enabled,
                audit_metadata,
            )
            .await
            .map_err(|err| anyhow::anyhow!("failed to start managed network proxy: {err}"))?;
        let session_network_proxy = {
            let proxy = network_proxy.proxy();
            SessionNetworkProxyRuntime {
                http_addr: proxy.http_addr().to_string(),
                socks_addr: proxy.socks_addr().to_string(),
            }
        };
        Ok((network_proxy, session_network_proxy))
    }

    async fn refresh_managed_network_proxy_for_current_permission_profile(&self) {
        let Ok(_refresh_guard) = self.managed_network_proxy_refresh_lock.acquire().await else {
            error!("managed network proxy refresh semaphore closed");
            return;
        };
        let session_configuration = {
            let state = self.state.lock().await;
            state.session_configuration.clone()
        };
        let Some(spec) = session_configuration
            .original_config_do_not_use
            .permissions
            .network
            .as_ref()
            .cloned()
        else {
            self.services.network_proxy.store(None);
            return;
        };

        let spec = match spec
            .recompute_for_permission_profile(&session_configuration.permission_profile())
        {
            Ok(spec) => spec,
            Err(err) => {
                warn!("failed to rebuild managed network proxy policy for sandbox change: {err}");
                return;
            }
        };
        let current_exec_policy = self.services.exec_policy.current();
        let spec = match spec.with_exec_policy_network_rules(current_exec_policy.as_ref()) {
            Ok(spec) => spec,
            Err(err) => {
                warn!(
                    "failed to apply execpolicy network rules while refreshing managed network proxy: {err}"
                );
                spec
            }
        };
        if let Some(started_proxy) = self.services.network_proxy.load_full() {
            if let Err(err) = spec.apply_to_started_proxy(started_proxy.as_ref()).await {
                warn!("failed to refresh managed network proxy for sandbox change: {err}");
            }
            return;
        }

        match Self::start_managed_network_proxy(
            &spec,
            current_exec_policy.as_ref(),
            &session_configuration.permission_profile(),
            /*network_policy_decider*/ None,
            self.services
                .managed_network_requirements_configured
                .then(|| {
                    build_blocked_request_observer(Arc::clone(&self.services.network_approval))
                }),
            self.services.managed_network_requirements_configured,
            self.services.network_proxy_audit_metadata.clone(),
        )
        .await
        {
            Ok((started_proxy, _session_network_proxy)) => {
                self.services
                    .network_proxy
                    .store(Some(Arc::new(started_proxy)));
            }
            Err(err) => {
                warn!("failed to start managed network proxy for sandbox change: {err}");
            }
        }
    }

    pub(crate) fn subscribe_elicitation_pause_state(&self) -> watch::Receiver<bool> {
        self.services.elicitations.subscribe()
    }

    pub(crate) fn get_tx_event(&self) -> Sender<Event> {
        self.tx_event.clone()
    }

    pub(crate) fn state_db(&self) -> Option<state_db::StateDbHandle> {
        self.services.state_db.clone()
    }

    pub(crate) fn live_thread_for_persistence(
        &self,
        operation: &str,
    ) -> anyhow::Result<&LiveThread> {
        self.live_thread()
            .ok_or_else(|| anyhow::anyhow!("Session persistence is disabled; cannot {operation}."))
    }

    pub(crate) fn live_thread(&self) -> Option<&LiveThread> {
        self.services.live_thread.as_ref()
    }

    /// Flush rollout writes and return the final durability-barrier result.
    #[instrument(name = "session.flush_rollout", level = "trace", skip_all)]
    pub(crate) async fn flush_rollout(&self) -> std::io::Result<()> {
        if let Some(live_thread) = self.live_thread() {
            live_thread.flush().await.map_err(std::io::Error::other)
        } else {
            Ok(())
        }
    }

    pub(crate) async fn try_ensure_rollout_materialized(&self) -> std::io::Result<()> {
        if let Some(live_thread) = self.live_thread() {
            live_thread.persist().await.map_err(std::io::Error::other)?;
        }
        Ok(())
    }

    pub(crate) async fn ensure_rollout_materialized(&self) {
        if let Err(e) = self.try_ensure_rollout_materialized().await {
            warn!("failed to materialize thread persistence: {e}");
        }
    }

    fn next_internal_sub_id(&self) -> String {
        let id = self
            .next_internal_sub_id
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        format!("auto-compact-{id}")
    }

    pub(crate) async fn get_total_token_usage(&self) -> i64 {
        let state = self.state.lock().await;
        state.get_total_token_usage(state.server_reasoning_included())
    }

    pub(crate) async fn auto_compact_window_snapshot(&self) -> AutoCompactWindowSnapshot {
        let state = self.state.lock().await;
        state.auto_compact_window_snapshot()
    }

    pub(crate) async fn total_token_usage(&self) -> Option<TokenUsage> {
        let state = self.state.lock().await;
        state.token_info().map(|info| info.total_token_usage)
    }

    /// Returns the complete token usage snapshot currently cached for this session.
    ///
    /// Resume and fork reconstruction seed this state from the last persisted rollout
    /// `TokenCount` event. Callers that need to replay restored usage to a client
    /// should use this accessor instead of `total_token_usage`, because the app-server
    /// notification includes both total and last-turn usage.
    pub(crate) async fn token_usage_info(&self) -> Option<TokenUsageInfo> {
        let state = self.state.lock().await;
        state.token_info()
    }

    pub(crate) async fn refresh_model_context_window(&self) -> bool {
        let (model, provider_id, models_manager_config) = {
            let state = self.state.lock().await;
            let per_turn_config = Self::build_per_turn_config(
                &state.session_configuration,
                state.session_configuration.cwd().clone(),
            );
            (
                state
                    .session_configuration
                    .collaboration_mode
                    .model()
                    .to_string(),
                per_turn_config.model_provider_id.clone(),
                per_turn_config.to_models_manager_config(),
            )
        };
        let model_info = self
            .services
            .models_manager
            .get_model_info_for_provider(&model, &provider_id, &models_manager_config)
            .await;
        let model_context_window = model_info.resolved_context_window().map(|context_window| {
            context_window.saturating_mul(model_info.effective_context_window_percent) / 100
        });

        let mut state = self.state.lock().await;
        let Some(mut token_info) = state.token_info() else {
            return false;
        };
        token_info.model_context_window = model_context_window;
        state.set_token_info(Some(token_info));
        true
    }

    pub(crate) async fn session_cost_usd(&self) -> Option<f64> {
        let state = self.state.lock().await;
        state.cost_tracker.available_cost_usd()
    }

    pub(crate) async fn get_estimated_token_count(
        &self,
        turn_context: &TurnContext,
    ) -> Option<i64> {
        let history = self.clone_history().await;
        history.estimate_token_count(turn_context)
    }

    pub(crate) async fn get_base_instructions(&self) -> BaseInstructions {
        let state = self.state.lock().await;
        BaseInstructions {
            text: state.session_configuration.base_instructions.clone(),
        }
    }

    pub(crate) fn base_instructions_for_turn(turn_context: &TurnContext) -> BaseInstructions {
        BaseInstructions {
            text: turn_context.base_instructions.clone(),
        }
    }

    pub(crate) async fn base_instructions_for_model(
        &self,
        model: &str,
        model_provider_id: &str,
    ) -> Option<String> {
        let config = self.get_config().await;
        if config.base_instructions.is_some() {
            return None;
        }

        Some(
            self.services
                .models_manager
                .get_model_info_for_provider(
                    model,
                    model_provider_id,
                    &config.to_models_manager_config(),
                )
                .await
                .get_model_instructions(config.personality),
        )
    }

    async fn record_initial_history(&self, conversation_history: InitialHistory) {
        let (is_subagent, is_paginated_subagent) = {
            let state = self.state.lock().await;
            let session_configuration = &state.session_configuration;
            (
                session_configuration.session_source.is_non_root_agent(),
                matches!(
                    session_configuration.history_mode,
                    ThreadHistoryMode::Paginated
                ) && matches!(
                    session_configuration.thread_source.as_ref(),
                    Some(ThreadSource::Subagent)
                ),
            )
        };
        match conversation_history {
            InitialHistory::New | InitialHistory::Cleared => {
                // Defer initial context insertion until the first real turn starts so
                // turn/start overrides can be merged before we write model-visible context.
                self.set_previous_turn_settings(/*previous_turn_settings*/ None)
                    .await;
            }
            InitialHistory::Resumed(resumed_history) => {
                let turn_context = self.new_default_turn().await;
                let rollout_items = resumed_history.history;
                let previous_turn_settings = self
                    .apply_rollout_reconstruction(&turn_context, &rollout_items)
                    .await;

                // If resuming, warn when the last recorded model differs from the current one.
                let curr: &str = turn_context.model_info.slug.as_str();
                if let Some(prev) = previous_turn_settings
                    .as_ref()
                    .map(|settings| settings.model.as_str())
                    .filter(|model| *model != curr)
                {
                    warn!("resuming session with different model: previous={prev}, current={curr}");
                    self.send_event(
                        &turn_context,
                        EventMsg::Warning(WarningEvent {
                            message: format!(
                                "This session was recorded with model `{prev}` but is resuming with `{curr}`. \
                         Consider switching back to `{prev}` as it may affect Xedoc performance."
                            ),
                        }),
                    )
                    .await;
                }

                // Seed usage info from the recorded rollout so UIs can show token counts
                // immediately on resume/fork.
                let (token_info, session_cost_usd) =
                    Self::last_token_count_from_rollout(&rollout_items);
                if token_info.is_some() || session_cost_usd.is_some() {
                    let mut state = self.state.lock().await;
                    if let Some(token_info) = token_info {
                        state.set_token_info(Some(token_info.clone()));
                    }
                    state.cost_tracker.restore_total_cost_usd(session_cost_usd);
                }

                // Defer seeding the session's initial context until the first turn starts so
                // turn/start overrides can be merged before we write to the rollout.
                if !is_subagent {
                    let _ = self.flush_rollout().await;
                }
            }
            InitialHistory::Forked(mut rollout_items) => {
                let turn_context = self.new_default_turn().await;
                if turn_context.item_ids_enabled() {
                    Self::assign_missing_rollout_response_item_ids(&mut rollout_items);
                }
                self.apply_rollout_reconstruction(&turn_context, &rollout_items)
                    .await;

                // Seed usage info from the recorded rollout so UIs can show token counts
                // immediately on resume/fork.
                let (token_info, _) = Self::last_token_count_from_rollout(&rollout_items);
                if token_info.is_some() {
                    let mut state = self.state.lock().await;
                    if let Some(token_info) = token_info {
                        state.set_token_info(Some(token_info.clone()));
                    }
                }

                // Paginated subagents persist inherited model context while creating the live
                // thread so the copied prefix is not observed as child-owned metadata.
                if !rollout_items.is_empty() && !is_paginated_subagent {
                    self.persist_rollout_items(&rollout_items).await;
                }

                // Forked threads should remain file-backed immediately after startup.
                self.ensure_rollout_materialized().await;

                // Flush after seeding history and any persisted rollout copy.
                if !is_subagent {
                    let _ = self.flush_rollout().await;
                }
            }
        }
    }

    #[instrument(
        level = "trace",
        skip_all,
        fields(
            thread_id = %self.thread_id(),
            rollout_item_count = rollout_items.len()
        )
    )]
    async fn apply_rollout_reconstruction(
        &self,
        turn_context: &TurnContext,
        rollout_items: &[RolloutItem],
    ) -> Option<PreviousTurnSettings> {
        let rollout_reconstruction::RolloutReconstruction {
            mut history,
            previous_turn_settings,
            reference_context_item,
            world_state_baseline,
            window_number,
            first_window_id,
            previous_window_id,
            window_id,
        } = self
            .reconstruct_history_from_rollout(turn_context, rollout_items)
            .await;
        // Keep the recorded rollout unchanged. Prepare its reconstructed history before
        // installing it, so legacy media is processed once for this resume or fork and
        // will be processed again if the rollout is reconstructed in a future session.
        // This meets media preparation requirements without modifying persisted rollouts.
        prepare_image_response_items(&mut history);
        prepare_audio_response_items(&mut history);
        {
            let mut state = self.state.lock().await;
            state.replace_history(history, reference_context_item);
            if let Some(world_state) = world_state_baseline {
                state.history.set_world_state_baseline(world_state);
            }
            let fallback_ids = state.auto_compact_window_ids();
            let window_id = window_id.unwrap_or(fallback_ids.window_id);
            state.restore_auto_compact_window(
                window_number,
                AutoCompactWindowIds {
                    first_window_id: first_window_id.unwrap_or(window_id),
                    previous_window_id,
                    window_id,
                },
            );
            state.set_previous_turn_settings(previous_turn_settings.clone());
        }
        let prefix_tokens = if matches!(
            turn_context.config.model_auto_compact_token_limit_scope,
            AutoCompactTokenLimitScope::BodyAfterPrefix
        ) {
            let history = self.clone_history().await;
            let base_instructions = Self::base_instructions_for_turn(turn_context);
            history.estimate_token_count_with_base_instructions(&base_instructions)
        } else {
            None
        };
        if let Some(prefix_tokens) = prefix_tokens {
            self.set_auto_compact_window_estimated_prefill_for_scope(turn_context, prefix_tokens)
                .await;
        }
        previous_turn_settings
    }

    async fn set_auto_compact_window_estimated_prefill_for_scope(
        &self,
        turn_context: &TurnContext,
        tokens: i64,
    ) {
        if !matches!(
            turn_context.config.model_auto_compact_token_limit_scope,
            AutoCompactTokenLimitScope::BodyAfterPrefix
        ) {
            return;
        }

        let mut state = self.state.lock().await;
        state.set_auto_compact_window_estimated_prefill(tokens);
    }

    fn last_token_count_from_rollout(
        rollout_items: &[RolloutItem],
    ) -> (Option<&TokenUsageInfo>, Option<f64>) {
        let mut token_info = None;
        let mut session_cost_usd = None;
        for item in rollout_items.iter().rev() {
            let RolloutItem::EventMsg(EventMsg::TokenCount(event)) = item else {
                continue;
            };
            if token_info.is_none() {
                token_info = event.info.as_ref();
            }
            if session_cost_usd.is_none() {
                session_cost_usd = event.session_cost_usd;
            }
            if token_info.is_some() && session_cost_usd.is_some() {
                break;
            }
        }
        (token_info, session_cost_usd)
    }

    async fn previous_turn_settings(&self) -> Option<PreviousTurnSettings> {
        let state = self.state.lock().await;
        state.previous_turn_settings()
    }

    #[tracing::instrument(level = "trace", skip_all)]
    pub(crate) async fn set_previous_turn_settings(
        &self,
        previous_turn_settings: Option<PreviousTurnSettings>,
    ) {
        let mut state = self.state.lock().await;
        state.set_previous_turn_settings(previous_turn_settings);
    }

    pub(crate) async fn update_settings(
        &self,
        updates: SessionSettingsUpdate,
    ) -> ConstraintResult<()> {
        let notify_config_contributors = !self.services.extensions.config_contributors().is_empty();
        let (
            previous_config,
            new_config,
            permission_profile_changed,
            startup_prewarm,
            active_model_provider_id,
        ) = {
            let mut state = self.state.lock().await;
            let updated = match state.session_configuration.apply(&updates) {
                Ok(updated) => updated,
                Err(err) => {
                    warn!("rejected session settings update: {err}");
                    return Err(err);
                }
            };

            let previous_config = notify_config_contributors
                .then(|| Self::build_effective_session_config(&state.session_configuration));
            let new_config =
                notify_config_contributors.then(|| Self::build_effective_session_config(&updated));
            let previous_permission_profile = state.session_configuration.permission_profile();
            let updated_permission_profile = updated.permission_profile();
            let permission_profile_changed =
                previous_permission_profile != updated_permission_profile;
            let provider_changed = state.session_configuration.provider != updated.provider;
            let model_provider_changed = state
                .session_configuration
                .original_config_do_not_use
                .model_provider_id
                != updated.original_config_do_not_use.model_provider_id;
            let active_model_provider_id = model_provider_changed
                .then(|| updated.original_config_do_not_use.model_provider_id.clone());
            let model_client = provider_changed.then(|| {
                Self::model_client(
                    Arc::clone(&self.services.auth_manager),
                    &updated,
                    updated.original_config_do_not_use.as_ref(),
                )
            });
            let startup_prewarm = provider_changed
                .then(|| state.take_session_startup_prewarm())
                .flatten();
            if updates.environments.is_some() {
                self.services
                    .turn_environments
                    .update_selections(updated.environment_selections());
            }
            state.session_configuration = updated;
            if model_provider_changed {
                state.queue_pending_session_start_source(
                    xedoc_hooks::SessionStartSource::ModelChange,
                );
            }
            if let Some(model_client) = model_client {
                self.services.model_client.store(Arc::new(model_client));
            }
            (
                previous_config,
                new_config,
                permission_profile_changed,
                startup_prewarm,
                active_model_provider_id,
            )
        };
        if let Some(active_model_provider_id) = active_model_provider_id {
            self.services
                .models_manager
                .prioritize_provider(&active_model_provider_id);
        }
        if let Some(startup_prewarm) = startup_prewarm {
            startup_prewarm.abort().await;
        }
        self.emit_config_changed_contributors(previous_config.as_ref(), new_config.as_ref());
        if permission_profile_changed {
            self.refresh_managed_network_proxy_for_current_permission_profile()
                .await;
        }

        Ok(())
    }

    pub(crate) async fn preview_settings(
        &self,
        updates: &SessionSettingsUpdate,
    ) -> ConstraintResult<ThreadConfigSnapshot> {
        let state = self.state.lock().await;
        state
            .session_configuration
            .apply(updates)
            .map(|configuration| configuration.thread_config_snapshot())
    }

    pub(crate) async fn thread_config_snapshot(&self) -> ThreadConfigSnapshot {
        let state = self.state.lock().await;
        state.session_configuration.thread_config_snapshot()
    }

    pub(crate) async fn set_app_server_client_info(
        &self,
        app_server_client_name: Option<String>,
        app_server_client_version: Option<String>,
        mcp_elicitations_auto_deny: bool,
    ) -> ConstraintResult<()> {
        self.update_settings(SessionSettingsUpdate {
            app_server_client_name,
            app_server_client_version,
            ..Default::default()
        })
        .await?;
        self.services
            .latest_mcp_runtime()
            .manager()
            .set_elicitations_auto_deny(mcp_elicitations_auto_deny);
        Ok(())
    }

    pub(crate) async fn instruction_sources(&self) -> Vec<PathUri> {
        self.services
            .agents_md_manager
            .get_loaded()
            .await
            .as_ref()
            .map_or_else(Vec::new, |instructions| instructions.sources().collect())
    }

    pub(crate) async fn thread_environment_selections(&self) -> Vec<TurnEnvironmentSelection> {
        let state = self.state.lock().await;
        state
            .session_configuration
            .environment_selections()
            .to_vec()
    }

    pub(crate) async fn set_session_startup_prewarm(
        &self,
        startup_prewarm: SessionStartupPrewarmHandle,
    ) {
        let mut state = self.state.lock().await;
        state.set_session_startup_prewarm(startup_prewarm);
    }

    pub(crate) async fn take_session_startup_prewarm(&self) -> Option<SessionStartupPrewarmHandle> {
        let mut state = self.state.lock().await;
        state.take_session_startup_prewarm()
    }

    pub(crate) async fn get_config(&self) -> std::sync::Arc<Config> {
        let state = self.state.lock().await;
        state
            .session_configuration
            .original_config_do_not_use
            .clone()
    }

    pub(crate) async fn user_instructions(&self) -> Option<xedoc_extension_api::UserInstructions> {
        self.services.agents_md_manager.user_instructions().await
    }

    pub(crate) async fn provider(&self) -> ModelProviderInfo {
        let state = self.state.lock().await;
        state.session_configuration.provider.clone()
    }

    pub(crate) async fn refresh_runtime_config(&self, next_config: Config) {
        // Refresh only the user layer from the incoming snapshot. Preserve thread-local
        // layers such as request/session overrides that were present when this session
        // was created.
        let notify_config_contributors = !self.services.extensions.config_contributors().is_empty();
        let (previous_config, new_config, config) = {
            let mut state = self.state.lock().await;
            let previous_config = notify_config_contributors
                .then(|| Self::build_effective_session_config(&state.session_configuration));
            let mut config = (*state.session_configuration.original_config_do_not_use).clone();
            config.config_layer_stack = config
                .config_layer_stack
                .with_user_layer_from(&next_config.config_layer_stack);
            config.auto_session_name = next_config.auto_session_name;
            config.model_router = next_config.model_router.clone();
            config.token_usage_optimizer = next_config.token_usage_optimizer.clone();
            let config = Arc::new(config);
            state.session_configuration.original_config_do_not_use = Arc::clone(&config);
            let new_config = notify_config_contributors
                .then(|| Self::build_effective_session_config(&state.session_configuration));
            (previous_config, new_config, config)
        };
        self.emit_config_changed_contributors(previous_config.as_ref(), new_config.as_ref());
        self.services.skills_service.clear_cache();
        self.services.plugins_manager.clear_cache();
        let environments = self.services.turn_environments.snapshot().await;
        let hooks = build_hooks_for_config(
            config.as_ref(),
            self.services.plugins_manager.as_ref(),
            environments.single_local_environment(),
        )
        .await;

        let state = self.state.lock().await;
        // A newer refresh may have updated the config while this hook build was in flight.
        // Only publish hooks derived from the current config snapshot.
        if Arc::ptr_eq(
            &state.session_configuration.original_config_do_not_use,
            &config,
        ) {
            self.services.hooks.store(Arc::new(hooks));
        }
    }

    fn emit_config_changed_contributors(
        &self,
        previous_config: Option<&Config>,
        new_config: Option<&Config>,
    ) {
        let (Some(previous_config), Some(new_config)) = (previous_config, new_config) else {
            return;
        };
        if previous_config == new_config {
            return;
        }
        for contributor in self.services.extensions.config_contributors() {
            contributor.on_config_changed(
                &self.services.session_extension_data,
                &self.services.thread_extension_data,
                previous_config,
                new_config,
            );
        }
    }

    pub(crate) async fn reload_user_config_layer(&self) {
        // Refresh layer-backed runtime state for an existing session, including enabled plugin,
        // skill, and hook state. Derived config fields such as feature gates and legacy notify
        // settings remain session-static.
        //
        // Prefer `refresh_runtime_config()` when the host can already provide a materialized
        // config snapshot. This file-based path exists for legacy local reload flows.
        let config_toml_paths = {
            let state = self.state.lock().await;
            let config = &state.session_configuration.original_config_do_not_use;
            let user_config_paths = config
                .config_layer_stack
                .get_user_layers(
                    ConfigLayerStackOrdering::LowestPrecedenceFirst,
                    /*include_disabled*/ true,
                )
                .into_iter()
                .filter_map(|layer| match &layer.name {
                    ConfigLayerSource::User { file, .. } => Some(file.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            if user_config_paths.is_empty() {
                vec![
                    state
                        .session_configuration
                        .xedoc_home
                        .join(CONFIG_TOML_FILE),
                ]
            } else {
                user_config_paths
            }
        };

        let mut reloaded_user_configs = Vec::with_capacity(config_toml_paths.len());
        for config_toml_path in config_toml_paths {
            let user_config = match std::fs::read_to_string(&config_toml_path) {
                Ok(contents) => match toml::from_str::<toml::Value>(&contents) {
                    Ok(config) => config,
                    Err(err) => {
                        warn!("failed to parse user config while reloading layer: {err}");
                        return;
                    }
                },
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    toml::Value::Table(Default::default())
                }
                Err(err) => {
                    warn!("failed to read user config while reloading layer: {err}");
                    return;
                }
            };
            reloaded_user_configs.push((config_toml_path, user_config));
        }

        let next_config = {
            let state = self.state.lock().await;
            let mut config = (*state.session_configuration.original_config_do_not_use).clone();
            for (config_toml_path, user_config) in reloaded_user_configs {
                config.config_layer_stack = config
                    .config_layer_stack
                    .with_user_config(&config_toml_path, user_config);
            }
            config
        };
        self.refresh_runtime_config(next_config).await;
    }

    async fn build_settings_update_items(
        &self,
        reference_context_item: Option<&TurnContextItem>,
        current_context: &TurnContext,
    ) -> Vec<ResponseItem> {
        // TODO: Make context updates a pure diff of persisted previous/current TurnContextItem
        // state so replay/backtracking is deterministic. Runtime inputs that affect model-visible
        // context (feature gates and the previous-turn bridge) should be persisted
        // state or explicit non-state replay events.
        let previous_turn_settings = {
            let state = self.state.lock().await;
            state.previous_turn_settings()
        };
        crate::context_manager::updates::build_settings_update_items(
            reference_context_item,
            previous_turn_settings
                .as_ref()
                .map(|settings| settings.model.as_str()),
            current_context,
            self.features.enabled(Feature::Personality),
        )
    }

    /// Persist the event to rollout and send it to clients.
    pub(crate) async fn send_event(&self, turn_context: &TurnContext, msg: EventMsg) {
        let legacy_source = msg.clone();
        if let EventMsg::Error(error) = &legacy_source
            && error
                .xedoc_error_info
                .as_ref()
                .is_some_and(XedocErrorInfo::affects_turn_status)
        {
            turn_context
                .terminal_error
                .lock()
                .await
                .replace(error.clone());
        }
        let event = Event {
            id: turn_context.sub_id.clone(),
            msg,
        };
        self.send_event_raw(event).await;
        self.maybe_notify_parent_of_terminal_turn(turn_context, &legacy_source)
            .await;

        let show_raw_agent_reasoning = self.show_raw_agent_reasoning();
        for legacy in legacy_source.as_legacy_events(show_raw_agent_reasoning) {
            let legacy_event = Event {
                id: turn_context.sub_id.clone(),
                msg: legacy,
            };
            self.send_event_raw(legacy_event).await;
        }
    }

    /// Forwards terminal turn events from spawned MultiAgentV2 children to their direct parent.
    async fn maybe_notify_parent_of_terminal_turn(
        &self,
        turn_context: &TurnContext,
        msg: &EventMsg,
    ) {
        if turn_context.multi_agent_version != MultiAgentVersion::V2 {
            return;
        }

        // Forward SubAgentActivity events to parent for live activity display.
        if let EventMsg::SubAgentActivity(activity) = msg {
            if let Some(parent_thread_id) = turn_context.parent_thread_id {
                self.services
                    .agent_control
                    .forward_sub_agent_activity_event(parent_thread_id, activity.clone())
                    .await;
            }
            return;
        }

        if !matches!(msg, EventMsg::TurnComplete(_) | EventMsg::TurnAborted(_)) {
            return;
        }

        let SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
            parent_thread_id,
            agent_path: Some(child_agent_path),
            ..
        }) = &turn_context.session_source
        else {
            return;
        };

        let status = match turn_context.terminal_error.lock().await.take() {
            Some(error) => {
                let status = AgentStatus::Errored(error.message);
                self.agent_status.send_replace(status.clone());
                status
            }
            None => {
                let Some(status) = agent_status_from_event(msg) else {
                    return;
                };
                status
            }
        };
        if !is_final(&status) {
            return;
        }

        self.services
            .agent_control
            .stop_sub_agent_activity_tracking(*parent_thread_id, self.thread_id);

        self.forward_child_completion_to_parent(
            (*turn_context.config).clone(),
            *parent_thread_id,
            child_agent_path,
            status,
        )
        .await;
    }

    /// Sends the standard completion envelope from a spawned MultiAgentV2 child to its parent.
    async fn forward_child_completion_to_parent(
        &self,
        config: Config,
        parent_thread_id: ThreadId,
        child_agent_path: &xedoc_protocol::AgentPath,
        status: AgentStatus,
    ) {
        let Some(parent_agent_path) = child_agent_path
            .as_str()
            .rsplit_once('/')
            .and_then(|(parent, _)| xedoc_protocol::AgentPath::try_from(parent).ok())
        else {
            return;
        };

        let Some(message) = format_inter_agent_completion_message(
            parent_agent_path.clone(),
            child_agent_path.clone(),
            &status,
        ) else {
            return;
        };
        let child_cost = {
            let state = self.state.lock().await;
            state.cost_tracker.unreported_cost_usd()
        };
        let change_totals = *self.sub_agent_change_totals.lock().await;
        let communication = InterAgentCommunication {
            id: None,
            author: child_agent_path.clone(),
            recipient: parent_agent_path,
            other_recipients: Vec::new(),
            content: message,
            encrypted_content: None,
            internal_chat_message_metadata_passthrough: None,
            session_cost_usd: child_cost,
            trigger_turn: false,
        };
        let context =
            AgentCommunicationContext::new(AgentCommunicationKind::Result, self.thread_id);
        let completion_result = self
            .services
            .agent_control
            .send_v2_inter_agent_communication(config, parent_thread_id, communication, context)
            .await;
        if completion_result.is_ok()
            && let Some(child_cost) = child_cost
        {
            let mut state = self.state.lock().await;
            state.cost_tracker.mark_cost_reported_to_parent(child_cost);
        }
        // Notify the parent that this child has completed so the TUI can
        // remove it from the active agent list.
        self.services
            .agent_control
            .forward_sub_agent_activity_event(
                parent_thread_id,
                xedoc_protocol::protocol::SubAgentActivityEvent {
                    event_id: format!("completed-{}", self.thread_id),
                    occurred_at_ms: crate::turn_timing::now_unix_timestamp_ms(),
                    agent_thread_id: self.thread_id,
                    agent_path: child_agent_path.clone(),
                    model_provider: None,
                    model: None,
                    reasoning_effort: None,
                    kind: xedoc_protocol::protocol::SubAgentActivityKind::Completed,
                    current_activity: None,
                    change_totals: Some(change_totals).filter(|totals| totals.files_edited > 0),
                },
            )
            .await;
        if let Err(err) = completion_result {
            debug!("failed to notify parent thread {parent_thread_id}: {err}");
        }
    }

    pub(crate) async fn send_event_raw(&self, event: Event) {
        self.send_event_raw_with_persistence(event, /*persist*/ true)
            .await;
    }

    /// Delivers an event without creating a local rollout for a thread that has not materialized.
    pub(crate) async fn send_event_raw_without_materializing_rollout(&self, event: Event) {
        let persist = match self.current_rollout_path().await {
            Ok(Some(path)) => xedoc_rollout::existing_rollout_path(&path).await.is_some(),
            Ok(None) => true,
            Err(err) => {
                warn!("failed to check whether thread persistence is materialized: {err}");
                true
            }
        };
        self.send_event_raw_with_persistence(event, persist).await;
    }

    async fn send_event_raw_with_persistence(&self, event: Event, persist: bool) {
        // Persist the event into rollout storage; the store applies its persistence policy.
        if persist {
            let rollout_items = vec![RolloutItem::EventMsg(event.msg.clone())];
            self.persist_rollout_items(&rollout_items).await;
        }
        self.deliver_event_raw(event).await;
    }

    async fn deliver_event_raw(&self, event: Event) {
        // Record the last known agent status.
        if let Some(status) = agent_status_from_event(&event.msg) {
            self.agent_status.send_replace(status);
        }
        if let Err(e) = self.tx_event.send(event).await {
            debug!("dropping event because channel is closed: {e}");
        }
    }

    pub(crate) async fn emit_turn_item_started(&self, turn_context: &TurnContext, item: &TurnItem) {
        self.send_event(
            turn_context,
            EventMsg::ItemStarted(ItemStartedEvent {
                thread_id: self.thread_id,
                turn_id: turn_context.sub_id.clone(),
                item: item.clone(),
                started_at_ms: now_unix_timestamp_ms(),
            }),
        )
        .await;
    }

    pub(crate) async fn emit_turn_item_completed(
        &self,
        turn_context: &TurnContext,
        item: TurnItem,
    ) {
        if let TurnItem::FileChange(file_change) = &item
            && file_change.status == Some(xedoc_protocol::protocol::PatchApplyStatus::Completed)
        {
            let mut totals = self.sub_agent_change_totals.lock().await;
            for change in file_change.changes.values() {
                let (added, removed) = match change {
                    FileChange::Add { content } => (content.lines().count(), 0),
                    FileChange::Delete { content } => (0, content.lines().count()),
                    FileChange::Update { unified_diff, .. } => {
                        unified_diff.lines().fold((0, 0), |(added, removed), line| {
                            if line.starts_with('+') && !line.starts_with("+++") {
                                (added + 1, removed)
                            } else if line.starts_with('-') && !line.starts_with("---") {
                                (added, removed + 1)
                            } else {
                                (added, removed)
                            }
                        })
                    }
                };
                totals.files_edited += 1;
                totals.total_added += added;
                totals.total_removed += removed;
            }
        }
        record_turn_ttfm_metric(turn_context, &item).await;
        self.send_event(
            turn_context,
            EventMsg::ItemCompleted(ItemCompletedEvent {
                thread_id: self.thread_id,
                turn_id: turn_context.sub_id.clone(),
                item,
                completed_at_ms: now_unix_timestamp_ms(),
            }),
        )
        .await;
    }

    /// Adds an execpolicy amendment to both the in-memory and on-disk policies so future
    /// commands can use the newly approved prefix.
    pub(crate) async fn persist_execpolicy_amendment(
        &self,
        amendment: &ExecPolicyAmendment,
    ) -> Result<(), ExecPolicyUpdateError> {
        let xedoc_home = self
            .state
            .lock()
            .await
            .session_configuration
            .xedoc_home()
            .clone();

        self.services
            .exec_policy
            .append_amendment_and_update(&xedoc_home, amendment)
            .await?;

        Ok(())
    }

    pub(crate) async fn turn_context_for_sub_id(&self, sub_id: &str) -> Option<Arc<TurnContext>> {
        let active = self.active_turn.lock().await;
        active
            .as_ref()
            .and_then(|turn| turn.task.as_ref())
            .filter(|task| task.turn_context.sub_id == sub_id)
            .map(|task| Arc::clone(&task.turn_context))
    }

    pub(crate) async fn active_turn_context_and_cancellation_token(
        &self,
    ) -> Option<(Arc<TurnContext>, CancellationToken)> {
        let active = self.active_turn.lock().await;
        let task = active.as_ref()?.task.as_ref()?;
        Some((
            Arc::clone(&task.turn_context),
            task.cancellation_token.child_token(),
        ))
    }

    pub(crate) async fn begin_model_router_script_invocation(&self) -> CancellationToken {
        let cancellation_token = CancellationToken::new();
        *self.model_router_script_cancellation_token.lock().await = cancellation_token.clone();
        cancellation_token
    }

    pub(crate) async fn cancel_model_router_script_invocation(&self) {
        self.model_router_script_cancellation_token
            .lock()
            .await
            .cancel();
    }

    pub(crate) async fn record_execpolicy_amendment_message(
        &self,
        sub_id: &str,
        amendment: &ExecPolicyAmendment,
    ) {
        let Some(prefixes) = format_allow_prefixes(vec![amendment.command.clone()]) else {
            warn!("execpolicy amendment for {sub_id} had no command prefix");
            return;
        };
        let message: ResponseItem =
            ContextualUserFragment::into(ApprovedCommandPrefixSaved::new(prefixes));
        let turn_context = self.turn_context_for_sub_id(sub_id).await;
        self.inject_no_new_turn(vec![message], turn_context.as_deref())
            .await;
    }

    pub(crate) async fn persist_network_policy_amendment(
        &self,
        amendment: &NetworkPolicyAmendment,
        network_approval_context: &NetworkApprovalContext,
    ) -> anyhow::Result<()> {
        let _refresh_guard = self
            .managed_network_proxy_refresh_lock
            .acquire()
            .await
            .map_err(|_| anyhow::anyhow!("managed network proxy refresh semaphore closed"))?;
        let host =
            Self::validated_network_policy_amendment_host(amendment, network_approval_context)?;
        let xedoc_home = self
            .state
            .lock()
            .await
            .session_configuration
            .xedoc_home()
            .clone();
        let execpolicy_amendment =
            execpolicy_network_rule_amendment(amendment, network_approval_context, &host);

        if let Some(started_network_proxy) = self.services.network_proxy.load_full() {
            let proxy = started_network_proxy.proxy();
            match amendment.action {
                NetworkPolicyRuleAction::Allow => proxy
                    .add_allowed_domain(&host)
                    .await
                    .map_err(|err| anyhow::anyhow!("failed to update runtime allowlist: {err}"))?,
                NetworkPolicyRuleAction::Deny => proxy
                    .add_denied_domain(&host)
                    .await
                    .map_err(|err| anyhow::anyhow!("failed to update runtime denylist: {err}"))?,
            }
        }

        self.services
            .exec_policy
            .append_network_rule_and_update(
                &xedoc_home,
                &host,
                execpolicy_amendment.protocol,
                execpolicy_amendment.decision,
                Some(execpolicy_amendment.justification),
            )
            .await
            .map_err(|err| {
                anyhow::anyhow!("failed to persist network policy amendment to execpolicy: {err}")
            })?;

        Ok(())
    }

    fn validated_network_policy_amendment_host(
        amendment: &NetworkPolicyAmendment,
        network_approval_context: &NetworkApprovalContext,
    ) -> anyhow::Result<String> {
        let approved_host = normalize_host(&network_approval_context.host);
        let amendment_host = normalize_host(&amendment.host);
        if amendment_host != approved_host {
            return Err(anyhow::anyhow!(
                "network policy amendment host '{}' does not match approved host '{}'",
                amendment.host,
                network_approval_context.host
            ));
        }
        Ok(approved_host)
    }

    pub(crate) async fn record_network_policy_amendment_message(
        &self,
        sub_id: &str,
        amendment: &NetworkPolicyAmendment,
    ) {
        let message: ResponseItem = ContextualUserFragment::into(NetworkRuleSaved::new(amendment));
        let turn_context = self.turn_context_for_sub_id(sub_id).await;
        self.inject_no_new_turn(vec![message], turn_context.as_deref())
            .await;
    }

    /// Parks an operation and emits its constrained scripted interaction.
    ///
    /// Returns `false` when the request is expired, excessively long-lived, or
    /// does not describe the same pending interaction.
    pub(crate) async fn request_scripted_interaction(
        self: &Arc<Self>,
        turn_context: &Arc<TurnContext>,
        request: xedoc_protocol::protocol::ScriptedInteractionRequestEvent,
        pending: crate::session::session::PendingScriptedInteraction,
    ) -> bool {
        let now = now_unix_timestamp_ms() / 1_000;
        let Ok(_surface) = serde_json::from_value::<InteractionSurface>(request.surface.clone())
        else {
            return false;
        };
        let never_expires = request.expires_at
            == crate::model_router_script_host::MODEL_ROUTER_INTERACTION_NEVER_EXPIRES;
        if request.expires_at <= now
            || (!never_expires
                && request.expires_at > now + SCRIPTED_INTERACTION_MAX_LIFETIME_SECONDS)
            || request.extension_id != pending.extension_id
            || request.interaction_id != pending.interaction_id
            || request.continuation != pending.script_continuation
            || request.state_revision != pending.state_revision
            || request.expires_at != pending.expires_at
            || serde_json::to_value(&pending.surface).ok().as_ref() != Some(&request.surface)
        {
            return false;
        }
        if pending.extension_id == "model-router"
            && let InteractionSurface::Confirmation(confirmation) = &pending.surface
        {
            let hook_action = match run_permission_request_hooks(
                self,
                turn_context,
                &request.request_id,
                PermissionRequestPayload {
                    tool_name: HookToolName::new("model_router"),
                    tool_input: serde_json::json!({
                        "kind": "route_approval",
                        "surface": request.surface.clone(),
                    }),
                },
            )
            .await
            {
                Some(PermissionRequestDecision::Allow) => Some("approve"),
                Some(PermissionRequestDecision::Deny { .. }) => Some("keep-current"),
                None => None,
            };
            let hook_response = hook_action.and_then(|expected_action| {
                confirmation
                    .actions
                    .iter()
                    .find(|action| action.id.as_str() == expected_action && action.opens.is_none())
                    .map(
                        |action| xedoc_protocol::protocol::ScriptedInteractionResponse {
                            extension_id: request.extension_id.clone(),
                            interaction_id: request.interaction_id.clone(),
                            continuation: request.continuation.clone(),
                            state_revision: request.state_revision.clone(),
                            outcome: xedoc_protocol::protocol::ScriptedInteractionOutcome::Accepted,
                            action: Some(
                                xedoc_protocol::protocol::ScriptedInteractionSelectedAction {
                                    id: action.id.as_str().to_string(),
                                },
                            ),
                            values: serde_json::json!({}),
                        },
                    )
            });
            if let Some(response) = hook_response {
                let request_id = request.request_id.clone();
                self.pending_scripted_interactions
                    .lock()
                    .await
                    .insert(request_id.clone(), pending);
                crate::session::handlers::scripted_interaction_response_automated(
                    self, request_id, response,
                )
                .await;
                return true;
            }
        }
        let mut pending_interactions = self.pending_scripted_interactions.lock().await;
        if pending_interactions.contains_key(&request.request_id) {
            warn!(
                request_id = %request.request_id,
                "scripted interaction request is already pending"
            );
            return false;
        }
        let request_id = request.request_id.clone();
        let expires_in_seconds = (pending.expires_at - now).unsigned_abs();
        pending_interactions.insert(request_id.clone(), pending);
        drop(pending_interactions);
        self.send_event(turn_context, EventMsg::ScriptedInteractionRequest(request))
            .await;
        if !never_expires {
            let tx_sub = self.tx_sub.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(expires_in_seconds)).await;
                let _ = tx_sub
                    .send(xedoc_protocol::protocol::Submission {
                        id: uuid::Uuid::now_v7().to_string(),
                        op: xedoc_protocol::protocol::Op::ExpireScriptedInteraction { request_id },
                        client_user_message_id: None,
                        trace: None,
                    })
                    .await;
            });
        }
        true
    }

    /// Returns the validated response that resumed a scripted interaction.
    pub(crate) async fn take_scripted_interaction_response(
        &self,
        sub_id: &str,
    ) -> Option<crate::session::session::PendingScriptedInteractionResponse> {
        self.scripted_interaction_responses
            .lock()
            .await
            .remove(sub_id)
    }

    /// Cancels all parked scripted interactions and drops any undelivered
    /// responses. Dropping an awaitable continuation notifies its caller that
    /// the operation was cancelled.
    pub(crate) async fn cancel_scripted_interactions(&self) {
        self.pending_scripted_interactions.lock().await.clear();
        self.scripted_interaction_responses.lock().await.clear();
    }

    /// Emit an exec approval request event and await the user's decision.
    ///
    /// The request is keyed by `call_id` + `approval_id` so matching responses
    /// are delivered to the correct in-flight turn. If the pending approval is
    /// cleared before a response arrives, treat it as an abort so interrupted
    /// turns do not continue on a synthetic denial.
    ///
    /// Note that if `available_decisions` is `None`, then the other fields will
    /// be used to derive the available decisions via
    /// [ExecApprovalRequestEvent::default_available_decisions].
    #[allow(clippy::too_many_arguments)]
    #[expect(
        clippy::await_holding_invalid_type,
        reason = "active turn checks and turn state updates must remain atomic"
    )]
    pub async fn request_command_approval(
        &self,
        turn_context: &TurnContext,
        call_id: String,
        approval_id: Option<String>,
        environment_id: Option<String>,
        command: Vec<String>,
        cwd: AbsolutePathBuf,
        reason: Option<String>,
        network_approval_context: Option<NetworkApprovalContext>,
        proposed_execpolicy_amendment: Option<ExecPolicyAmendment>,
        additional_permissions: Option<AdditionalPermissionProfile>,
        available_decisions: Option<Vec<ReviewDecision>>,
    ) -> ReviewDecision {
        let _elicitation = self.services.elicitations.register();
        //  command-level approvals use `call_id`.
        // `approval_id` is only present for subcommand callbacks (execve intercept)
        let effective_approval_id = approval_id.clone().unwrap_or_else(|| call_id.clone());
        // Add the tx_approve callback to the map before sending the request.
        let (tx_approve, rx_approve) = oneshot::channel();
        let prev_entry = {
            let mut active = self.active_turn.lock().await;
            match active.as_mut() {
                Some(at) => {
                    let mut ts = at.turn_state.lock().await;
                    ts.insert_pending_approval(effective_approval_id.clone(), tx_approve)
                }
                None => None,
            }
        };
        if prev_entry.is_some() {
            warn!("Overwriting existing pending approval for call_id: {effective_approval_id}");
        }

        let parsed_cmd = parse_command(&command);
        let proposed_network_policy_amendments = network_approval_context.as_ref().map(|context| {
            vec![
                NetworkPolicyAmendment {
                    host: context.host.clone(),
                    action: NetworkPolicyRuleAction::Allow,
                },
                NetworkPolicyAmendment {
                    host: context.host.clone(),
                    action: NetworkPolicyRuleAction::Deny,
                },
            ]
        });
        let available_decisions = available_decisions.unwrap_or_else(|| {
            ExecApprovalRequestEvent::default_available_decisions(
                network_approval_context.as_ref(),
                proposed_execpolicy_amendment.as_ref(),
                proposed_network_policy_amendments.as_deref(),
                additional_permissions.as_ref(),
            )
        });
        let event = EventMsg::ExecApprovalRequest(ExecApprovalRequestEvent {
            call_id,
            approval_id,
            turn_id: turn_context.sub_id.clone(),
            environment_id,
            started_at_ms: now_unix_timestamp_ms(),
            command,
            cwd,
            reason,
            network_approval_context,
            proposed_execpolicy_amendment,
            proposed_network_policy_amendments,
            additional_permissions,
            available_decisions: Some(available_decisions),
            parsed_cmd,
        });
        self.send_event(turn_context, event).await;
        rx_approve.await.unwrap_or(ReviewDecision::Abort)
    }

    #[expect(
        clippy::await_holding_invalid_type,
        reason = "active turn checks and turn state updates must remain atomic"
    )]
    pub async fn request_patch_approval(
        &self,
        turn_context: &TurnContext,
        call_id: String,
        changes: HashMap<PathBuf, FileChange>,
        reason: Option<String>,
        grant_root: Option<PathBuf>,
    ) -> ReviewDecision {
        let _elicitation = self.services.elicitations.register();
        // Add the tx_approve callback to the map before sending the request.
        let (tx_approve, rx_approve) = oneshot::channel();
        let approval_id = call_id.clone();
        let prev_entry = {
            let mut active = self.active_turn.lock().await;
            match active.as_mut() {
                Some(at) => {
                    let mut ts = at.turn_state.lock().await;
                    ts.insert_pending_approval(approval_id.clone(), tx_approve)
                }
                None => None,
            }
        };
        if prev_entry.is_some() {
            warn!("Overwriting existing pending approval for call_id: {approval_id}");
        }

        let event = EventMsg::ApplyPatchApprovalRequest(ApplyPatchApprovalRequestEvent {
            call_id,
            turn_id: turn_context.sub_id.clone(),
            started_at_ms: now_unix_timestamp_ms(),
            changes,
            reason,
            grant_root,
        });
        self.send_event(turn_context, event).await;
        rx_approve.await.unwrap_or(ReviewDecision::Abort)
    }

    #[expect(
        clippy::await_holding_invalid_type,
        reason = "active turn checks and turn state updates must remain atomic"
    )]
    pub(crate) async fn request_permissions_for_environment(
        self: &Arc<Self>,
        turn_context: &Arc<TurnContext>,
        call_id: String,
        args: RequestPermissionsArgs,
        environment: TurnEnvironmentSelection,
        cancellation_token: CancellationToken,
    ) -> Option<RequestPermissionsResponse> {
        match turn_context.as_ref().approval_policy.value() {
            AskForApproval::Never => {
                return Some(RequestPermissionsResponse {
                    permissions: RequestPermissionProfile::default(),
                    scope: PermissionGrantScope::Turn,
                });
            }
            AskForApproval::Granular(granular_config)
                if !granular_config.allows_request_permissions() =>
            {
                return Some(RequestPermissionsResponse {
                    permissions: RequestPermissionProfile::default(),
                    scope: PermissionGrantScope::Turn,
                });
            }
            AskForApproval::OnRequest
            | AskForApproval::UnlessTrusted
            | AskForApproval::Granular(_) => {}
        }

        let requested_permissions = args.permissions;
        // TODO(anp): Migrate request_permissions to support paths from foreign environments.
        let Ok(native_environment_cwd) = environment.cwd.to_abs_path() else {
            warn!(
                cwd = %environment.cwd,
                "request_permissions requires a cwd native to the Xedoc host"
            );
            return Some(RequestPermissionsResponse {
                permissions: RequestPermissionProfile::default(),
                scope: PermissionGrantScope::Turn,
            });
        };

        let _elicitation = self.services.elicitations.register();
        let (tx_response, rx_response) = oneshot::channel();
        let prev_entry = {
            let mut active = self.active_turn.lock().await;
            match active.as_mut() {
                Some(at) => {
                    let mut ts = at.turn_state.lock().await;
                    ts.insert_pending_request_permissions(
                        call_id.clone(),
                        PendingRequestPermissions {
                            tx_response,
                            requested_permissions: requested_permissions.clone(),
                            environment: environment.clone(),
                        },
                    )
                }
                None => None,
            }
        };
        if prev_entry.is_some() {
            warn!("Overwriting existing pending request_permissions for call_id: {call_id}");
        }

        let event = EventMsg::RequestPermissions(RequestPermissionsEvent {
            call_id: call_id.clone(),
            turn_id: turn_context.sub_id.clone(),
            environment_id: Some(environment.environment_id.clone()),
            started_at_ms: now_unix_timestamp_ms(),
            reason: args.reason,
            permissions: requested_permissions,
            cwd: Some(native_environment_cwd),
        });
        self.send_event(turn_context.as_ref(), event).await;
        tokio::select! {
            biased;
            _ = cancellation_token.cancelled() => {
                let mut active = self.active_turn.lock().await;
                if let Some(at) = active.as_mut() {
                    let mut ts = at.turn_state.lock().await;
                    let _ = ts.remove_pending_request_permissions(&call_id);
                }
                None
            }
            response = rx_response => response.ok(),
        }
    }

    pub(crate) async fn request_permissions_for_cwd(
        self: &Arc<Self>,
        turn_context: &Arc<TurnContext>,
        call_id: String,
        args: RequestPermissionsArgs,
        cwd: AbsolutePathBuf,
        cancellation_token: CancellationToken,
    ) -> Option<RequestPermissionsResponse> {
        let turn_environment = match args.environment_id.as_deref() {
            Some(environment_id) => turn_context
                .environments
                .turn_environments()
                .find(|environment| environment.environment_id == environment_id),
            None => turn_context.environments.primary(),
        };
        let Some(turn_environment) = turn_environment else {
            return Some(RequestPermissionsResponse {
                permissions: RequestPermissionProfile::default(),
                scope: PermissionGrantScope::Turn,
            });
        };
        let mut environment = turn_environment.selection();
        environment.cwd = PathUri::from_abs_path(&cwd);
        self.request_permissions_for_environment(
            turn_context,
            call_id,
            args,
            environment,
            cancellation_token,
        )
        .await
    }

    #[expect(
        clippy::await_holding_invalid_type,
        reason = "active turn checks and turn state updates must remain atomic"
    )]
    pub async fn request_user_input(
        &self,
        turn_context: &TurnContext,
        call_id: String,
        args: RequestUserInputArgs,
    ) -> Option<RequestUserInputResponse> {
        let _elicitation = self.services.elicitations.register();
        let sub_id = turn_context.sub_id.clone();
        let (tx_response, rx_response) = oneshot::channel();
        let event_id = sub_id.clone();
        let prev_entry = {
            let mut active = self.active_turn.lock().await;
            match active.as_mut() {
                Some(at) => {
                    let mut ts = at.turn_state.lock().await;
                    ts.insert_pending_user_input(sub_id, tx_response)
                }
                None => None,
            }
        };
        if prev_entry.is_some() {
            warn!("Overwriting existing pending user input for sub_id: {event_id}");
        }

        let event = EventMsg::RequestUserInput(RequestUserInputEvent {
            call_id,
            turn_id: turn_context.sub_id.clone(),
            questions: args.questions,
            auto_resolution_ms: args.auto_resolution_ms,
        });
        turn_context
            .turn_metadata_state
            .mark_user_input_requested_during_turn();
        self.send_event(turn_context, event).await;
        rx_response.await.ok()
    }

    #[expect(
        clippy::await_holding_invalid_type,
        reason = "active turn checks and turn state updates must remain atomic"
    )]
    pub async fn notify_user_input_response(
        &self,
        sub_id: &str,
        response: RequestUserInputResponse,
    ) {
        let entry = {
            let mut active = self.active_turn.lock().await;
            match active.as_mut() {
                Some(at) => {
                    let mut ts = at.turn_state.lock().await;
                    ts.remove_pending_user_input(sub_id)
                }
                None => None,
            }
        };
        match entry {
            Some(tx_response) => {
                tx_response.send(response).ok();
            }
            None => {
                warn!("No pending user input found for sub_id: {sub_id}");
            }
        }
    }

    #[expect(
        clippy::await_holding_invalid_type,
        reason = "active turn checks and turn state updates must remain atomic"
    )]
    pub async fn notify_request_permissions_response(
        &self,
        call_id: &str,
        response: RequestPermissionsResponse,
    ) {
        let (entry, originating_turn_state) = {
            let mut active = self.active_turn.lock().await;
            match active.as_mut() {
                Some(at) => {
                    let mut ts = at.turn_state.lock().await;
                    let entry = ts.remove_pending_request_permissions(call_id);
                    let originating_turn_state = entry.as_ref().map(|_| Arc::clone(&at.turn_state));
                    (entry, originating_turn_state)
                }
                None => (None, None),
            }
        };
        match entry {
            Some(entry) => {
                // TODO(anp): Migrate request_permissions to support paths from foreign environments.
                let response = match entry.environment.cwd.to_abs_path() {
                    Ok(native_environment_cwd) => Self::normalize_request_permissions_response(
                        entry.requested_permissions,
                        response,
                        native_environment_cwd.as_path(),
                    ),
                    Err(err) => {
                        warn!(
                            cwd = %entry.environment.cwd,
                            %err,
                            "request_permissions requires a cwd native to the Xedoc host"
                        );
                        RequestPermissionsResponse {
                            permissions: RequestPermissionProfile::default(),
                            scope: PermissionGrantScope::Turn,
                        }
                    }
                };
                self.record_granted_request_permissions_for_turn(
                    &response,
                    &entry.environment.environment_id,
                    originating_turn_state.as_ref(),
                )
                .await;
                entry.tx_response.send(response).ok();
            }
            None => {
                warn!("No pending request_permissions found for call_id: {call_id}");
            }
        }
    }

    fn normalize_request_permissions_response(
        requested_permissions: RequestPermissionProfile,
        response: RequestPermissionsResponse,
        cwd: &Path,
    ) -> RequestPermissionsResponse {
        if response.permissions.is_empty() {
            return response;
        }

        RequestPermissionsResponse {
            permissions: intersect_permission_profiles(
                requested_permissions.into(),
                response.permissions.into(),
                cwd,
            )
            .into(),
            scope: response.scope,
        }
    }

    async fn record_granted_request_permissions_for_turn(
        &self,
        response: &RequestPermissionsResponse,
        environment_id: &str,
        originating_turn_state: Option<&Arc<Mutex<crate::state::TurnState>>>,
    ) {
        if response.permissions.is_empty() {
            return;
        }
        match response.scope {
            PermissionGrantScope::Turn => {
                if let Some(turn_state) = originating_turn_state {
                    let mut ts = turn_state.lock().await;
                    let permissions: AdditionalPermissionProfile =
                        response.permissions.clone().into();
                    ts.record_granted_permissions(environment_id, permissions);
                }
            }
            PermissionGrantScope::Session => {
                let mut state = self.state.lock().await;
                state.record_granted_permissions(
                    environment_id,
                    response.permissions.clone().into(),
                );
            }
        }
    }

    #[expect(
        clippy::await_holding_invalid_type,
        reason = "active turn reads must stay consistent with the matching turn state"
    )]
    pub(crate) async fn granted_turn_permissions(
        &self,
        environment_id: &str,
    ) -> Option<AdditionalPermissionProfile> {
        let active = self.active_turn.lock().await;
        let active = active.as_ref()?;
        let ts = active.turn_state.lock().await;
        ts.granted_permissions(environment_id)
    }

    #[expect(
        clippy::await_holding_invalid_type,
        reason = "active turn reads must stay consistent with the matching turn state"
    )]

    pub(crate) async fn granted_session_permissions(
        &self,
        environment_id: &str,
    ) -> Option<AdditionalPermissionProfile> {
        let state = self.state.lock().await;
        state.granted_permissions(environment_id)
    }

    #[expect(
        clippy::await_holding_invalid_type,
        reason = "active turn checks and turn state updates must remain atomic"
    )]
    pub async fn notify_dynamic_tool_response(&self, call_id: &str, response: DynamicToolResponse) {
        let entry = {
            let mut active = self.active_turn.lock().await;
            match active.as_mut() {
                Some(at) => {
                    let mut ts = at.turn_state.lock().await;
                    ts.remove_pending_dynamic_tool(call_id)
                }
                None => None,
            }
        };
        match entry {
            Some(tx_response) => {
                tx_response.send(response).ok();
            }
            None => {
                warn!("No pending dynamic tool call found for call_id: {call_id}");
            }
        }
    }

    #[expect(
        clippy::await_holding_invalid_type,
        reason = "active turn checks and turn state updates must remain atomic"
    )]
    pub async fn notify_approval(&self, approval_id: &str, decision: ReviewDecision) {
        let entry = {
            let mut active = self.active_turn.lock().await;
            match active.as_mut() {
                Some(at) => {
                    let mut ts = at.turn_state.lock().await;
                    ts.remove_pending_approval(approval_id)
                }
                None => None,
            }
        };
        match entry {
            Some(tx_approve) => {
                tx_approve.send(decision).ok();
            }
            None => {
                warn!("No pending approval found for call_id: {approval_id}");
            }
        }
    }

    /// Records conversation items: append to history, persist to rollout, and
    /// notify clients observing raw response items.
    pub(crate) fn prepare_conversation_items_for_history<'a>(
        &self,
        turn_context: &TurnContext,
        items: &'a [ResponseItem],
    ) -> Cow<'a, [ResponseItem]> {
        let mut items = Cow::Borrowed(items);
        prepare_image_response_items(items.to_mut());
        prepare_audio_response_items(items.to_mut());
        // Most response items get their passthrough turn ID at the durable history boundary.
        for item in items.to_mut() {
            item.set_turn_id_if_missing(&turn_context.sub_id);
        }
        if turn_context.item_ids_enabled() {
            Self::assign_missing_response_item_ids(items)
        } else {
            items
        }
    }

    fn assign_missing_response_item_ids(items: Cow<'_, [ResponseItem]>) -> Cow<'_, [ResponseItem]> {
        if items
            .iter()
            .all(|item| item.id().is_some_and(|id| !id.is_empty()))
        {
            return items;
        }
        let mut items = items;
        for item in items.to_mut() {
            Self::assign_missing_response_item_id(item);
        }
        items
    }

    fn assign_missing_response_item_id(item: &mut ResponseItem) {
        if item.id().is_some_and(|id| !id.is_empty()) {
            return;
        }
        let Some(prefix) = item.id_prefix() else {
            return;
        };
        item.set_id(Some(ResponseItemId::new(prefix)));
    }

    fn assign_missing_rollout_response_item_ids(items: &mut [RolloutItem]) {
        for item in items {
            if let RolloutItem::ResponseItem(response_item) = item {
                Self::assign_missing_response_item_id(response_item);
            }
        }
    }

    pub(crate) fn response_item_from_user_input(&self, input: Vec<UserInput>) -> ResponseItem {
        ResponseItem::from(ResponseInputItem::from_user_input(
            input,
            LocalImagePreparation::Defer,
        ))
    }

    #[tracing::instrument(level = "trace", skip_all, fields(item_count = items.len()))]
    pub(crate) async fn record_conversation_items(
        &self,
        turn_context: &TurnContext,
        items: &[ResponseItem],
    ) {
        let items = self.prepare_conversation_items_for_history(turn_context, items);
        let items = items.as_ref();
        {
            let mut state = self.state.lock().await;
            state.current_time_reminder.note_recorded_items(items);
            state.record_items(
                items.iter(),
                turn_context.model_info.truncation_policy.into(),
            );
        }
        self.persist_rollout_response_items(items).await;
        self.send_raw_response_items(turn_context, items).await;
    }

    pub(crate) async fn record_step_world_state_if_changed(
        &self,
        previous_world_state: &Arc<WorldState>,
        step_context: &step_context::StepContext,
    ) -> Arc<WorldState> {
        let turn_context = step_context.turn.as_ref();
        // Render model-visible state from the same step used to build and run tools.
        let world_state = Arc::new(self.build_world_state_for_step(step_context).await);
        // Derive the model update and persisted patch from the same two snapshots.
        let previous_snapshot = previous_world_state.snapshot();
        let world_state_snapshot = world_state.snapshot();
        let world_state_item = world_state_snapshot
            .merge_patch_from(&previous_snapshot)
            .map(WorldStateItem::patch);
        let items = crate::context_manager::updates::merge_contextual_fragments(
            world_state.render_diff(&previous_snapshot),
        );
        if !items.is_empty() {
            self.record_conversation_items(turn_context, &items).await;
        }

        // ContextManager remembers this for later turns; run_turn owns the live value.
        self.state
            .lock()
            .await
            .history
            .set_world_state_baseline(world_state_snapshot);
        // Record the patch after the context it describes is present in model history.
        if let Some(world_state_item) = world_state_item {
            self.persist_rollout_items(&[RolloutItem::WorldState(world_state_item)])
                .await;
        }
        world_state
    }

    /// Captures one request-scoped view of dynamic state.
    ///
    /// This may refresh filesystem-derived state. Normal turns should call it only from
    /// `run_turn` and pass the result down; standalone request or history boundaries may capture
    /// their own step.
    #[tracing::instrument(name = "step_context.capture", level = "info", skip_all)]
    pub(crate) async fn capture_step_context(
        self: &Arc<Self>,
        turn_context: Arc<TurnContext>,
    ) -> Arc<StepContext> {
        // Keep selections fixed for the turn while allowing their startup work to finish.
        let environments = turn_context.environments.refresh_readiness();
        self.services
            .agents_md_manager
            .refresh(&turn_context.config, &environments)
            .await;
        let loaded_agents_md = self.services.agents_md_manager.get_loaded().await;
        let selected_capability_roots = self
            .resolve_selected_capability_roots_for_step(&environments)
            .await;
        let ready_selected_capability_roots =
            Self::ready_selected_capability_roots(&selected_capability_roots);
        let executor_capability_discovery = self
            .executor_capability_discovery_for_step(
                &turn_context.config,
                &ready_selected_capability_roots,
            )
            .await;
        let mcp = self
            .mcp_runtime_for_step(
                turn_context.as_ref(),
                &environments,
                &selected_capability_roots,
                executor_capability_discovery.as_deref(),
            )
            .await;
        Arc::new(StepContext::new(
            turn_context,
            environments,
            selected_capability_roots,
            executor_capability_discovery,
            mcp,
            loaded_agents_md,
        ))
    }

    pub(crate) async fn record_inter_agent_communication(
        &self,
        turn_context: &TurnContext,
        mut communication: InterAgentCommunication,
    ) {
        communication.set_turn_id_if_missing(&turn_context.sub_id);
        let response_item = communication.to_model_input_item();
        let items = self.prepare_conversation_items_for_history(
            turn_context,
            std::slice::from_ref(&response_item),
        );
        let items = items.as_ref();
        let response_item = items[0].clone();
        {
            let mut state = self.state.lock().await;
            state.current_time_reminder.note_recorded_items(items);
            state.record_items(
                items.iter(),
                turn_context.model_info.truncation_policy.into(),
            );
            if let Some(cost) = communication.session_cost_usd {
                state.cost_tracker.add_subagent_cost(cost);
            }
        }
        self.persist_rollout_items(&[
            RolloutItem::InterAgentCommunicationMetadata {
                trigger_turn: communication.trigger_turn,
            },
            RolloutItem::ResponseItem(response_item),
        ])
        .await;
        self.send_raw_response_items(turn_context, items).await;
    }

    async fn maybe_warn_on_server_model_mismatch(
        self: &Arc<Self>,
        turn_context: &Arc<TurnContext>,
        server_model: String,
    ) -> bool {
        let requested_model = turn_context.model_info.slug.clone();
        let server_model_normalized = server_model.to_ascii_lowercase();
        let requested_model_normalized = requested_model.to_ascii_lowercase();
        if server_model_normalized == requested_model_normalized {
            info!("server reported model {server_model} (matches requested model)");
            return false;
        }

        warn!("server reported model {server_model} while requested model was {requested_model}");

        let warning_message = format!(
            "Your account was flagged for potentially high-risk cyber activity and this request was routed to gpt-5.2 as a fallback. To regain access to gpt-5.3-codex, apply for trusted access: {CYBER_VERIFY_URL} or learn more: {CYBER_SAFETY_URL}"
        );

        self.send_event(
            turn_context,
            EventMsg::ModelReroute(ModelRerouteEvent {
                from_model: requested_model.clone(),
                to_model: server_model.clone(),
                reason: ModelRerouteReason::HighRiskCyberActivity,
            }),
        )
        .await;

        self.send_event(
            turn_context,
            EventMsg::Warning(WarningEvent {
                message: warning_message.clone(),
            }),
        )
        .await;
        true
    }

    pub(crate) async fn emit_model_verification(
        self: &Arc<Self>,
        turn_context: &Arc<TurnContext>,
        verifications: Vec<ModelVerification>,
    ) {
        self.send_event(
            turn_context,
            EventMsg::ModelVerification(ModelVerificationEvent { verifications }),
        )
        .await;
    }

    pub(crate) async fn emit_turn_moderation_metadata(
        self: &Arc<Self>,
        turn_context: &Arc<TurnContext>,
        metadata: TurnModerationMetadataEvent,
    ) {
        self.send_event(turn_context, EventMsg::TurnModerationMetadata(metadata))
            .await;
    }

    pub(crate) async fn replace_compacted_history(
        &self,
        turn_context: &TurnContext,
        items: Vec<ResponseItem>,
        reference_context_item: Option<TurnContextItem>,
        world_state_baseline: Option<Arc<WorldState>>,
        compacted_item: CompactedItem,
    ) {
        let items = if turn_context.item_ids_enabled() {
            Self::assign_missing_response_item_ids(Cow::Owned(items)).into_owned()
        } else {
            items
        };
        let compacted_item = CompactedItem {
            replacement_history: Some(items.clone()),
            ..compacted_item
        };
        // Compaction starts a new history window, so its WorldState baseline must be full.
        let mut world_state_item = None;
        {
            let mut state = self.state.lock().await;
            state.replace_history(items, reference_context_item.clone());
            if let Some(world_state) = world_state_baseline {
                let snapshot = world_state.snapshot();
                world_state_item = Some(WorldStateItem::full(snapshot.clone().into_value()));
                state.history.set_world_state_baseline(snapshot);
            }
        }

        self.persist_rollout_items(&[RolloutItem::Compacted(compacted_item)])
            .await;
        // Persist the baseline after the replacement history that established it.
        if let Some(world_state_item) = world_state_item {
            self.persist_rollout_items(&[RolloutItem::WorldState(world_state_item)])
                .await;
        }
        if let Some(turn_context_item) = reference_context_item {
            self.persist_rollout_items(&[RolloutItem::TurnContext(turn_context_item)])
                .await;
        }
        {
            let mut state = self.state.lock().await;
            state.queue_pending_session_start_source(xedoc_hooks::SessionStartSource::Compact);
        }
    }

    async fn persist_rollout_response_items(&self, items: &[ResponseItem]) {
        let rollout_items: Vec<RolloutItem> = items
            .iter()
            .cloned()
            .map(RolloutItem::ResponseItem)
            .collect();
        self.persist_rollout_items(&rollout_items).await;
    }

    pub fn enabled(&self, feature: Feature) -> bool {
        self.features.enabled(feature)
    }

    pub(crate) fn features(&self) -> ManagedFeatures {
        self.features.clone()
    }

    pub(crate) async fn collaboration_mode(&self) -> CollaborationMode {
        let state = self.state.lock().await;
        state.session_configuration.collaboration_mode.clone()
    }

    pub(crate) fn multi_agent_version(&self) -> Option<MultiAgentVersion> {
        self.multi_agent_version.get().copied()
    }

    pub(crate) fn set_multi_agent_version_if_unset(
        &self,
        multi_agent_version: MultiAgentVersion,
    ) -> MultiAgentVersion {
        *self.multi_agent_version.get_or_init(|| multi_agent_version)
    }

    pub(crate) fn resolve_multi_agent_version_for_model(
        &self,
        model_info: &ModelInfo,
        config: &Config,
    ) -> MultiAgentVersion {
        if let Some(multi_agent_version) = self.multi_agent_version() {
            return config.multi_agent_version_for_model(Some(multi_agent_version));
        }

        let selected = config.multi_agent_version_for_model(model_info.multi_agent_version);

        self.set_multi_agent_version_if_unset(selected)
    }

    #[tracing::instrument(level = "trace", skip_all, fields(item_count = items.len()))]
    async fn send_raw_response_items(&self, turn_context: &TurnContext, items: &[ResponseItem]) {
        for item in items {
            self.send_event(
                turn_context,
                EventMsg::RawResponseItem(RawResponseItemEvent { item: item.clone() }),
            )
            .await;
        }
    }

    async fn build_turn_context_contribution_items(
        &self,
        turn_context: &TurnContext,
    ) -> Vec<ResponseItem> {
        let mut developer_sections = Vec::new();
        let mut preamble_sections = Vec::new();
        let mut contextual_user_sections = Vec::new();
        let mut supplement_sections = Vec::new();
        let mut separate_developer_sections = Vec::new();
        let context_contributors = self.services.extensions.context_contributors().to_vec();

        for contributor in &context_contributors {
            for fragment in contributor
                .contribute_turn_context(TurnContextContributionInput {
                    thread_id: self.thread_id(),
                    turn_id: turn_context.sub_id.as_str(),
                    session_store: &self.services.session_extension_data,
                    thread_store: &self.services.thread_extension_data,
                    turn_store: turn_context.extension_data.as_ref(),
                    model_context_window: turn_context.model_context_window(),
                })
                .await
            {
                push_prompt_fragment(
                    fragment,
                    &mut developer_sections,
                    &mut preamble_sections,
                    &mut contextual_user_sections,
                    &mut supplement_sections,
                    &mut separate_developer_sections,
                );
            }
        }

        let mut items = Vec::with_capacity(4);
        if let Some(developer_message) =
            crate::context_manager::updates::build_developer_update_item(developer_sections)
        {
            items.push(developer_message);
        }
        for section in separate_developer_sections {
            if let Some(developer_message) =
                crate::context_manager::updates::build_developer_update_item(vec![section])
            {
                items.push(developer_message);
            }
        }
        if let Some(msg) =
            crate::context_manager::updates::build_contextual_user_message(preamble_sections)
        {
            items.push(msg);
        }
        if let Some(contextual_user_message) =
            crate::context_manager::updates::build_contextual_user_message(contextual_user_sections)
        {
            items.push(contextual_user_message);
        }
        if let Some(msg) =
            crate::context_manager::updates::build_contextual_user_message(supplement_sections)
        {
            items.push(msg);
        }
        items
    }

    pub(crate) async fn build_initial_context_with_world_state(
        &self,
        turn_context: &TurnContext,
        world_state: &WorldState,
    ) -> Vec<ResponseItem> {
        let mcp = self.services.latest_mcp_runtime();
        self.build_initial_context_with_world_state_and_mcp(turn_context, world_state, &mcp)
            .await
    }

    async fn build_initial_context_with_world_state_and_mcp(
        &self,
        turn_context: &TurnContext,
        world_state: &WorldState,
        mcp: &McpRuntimeSnapshot,
    ) -> Vec<ResponseItem> {
        let mut developer_sections = Vec::<String>::with_capacity(8);
        let mut preamble_sections = Vec::<String>::new();
        let mut contextual_user_sections = Vec::<String>::with_capacity(2);
        let mut supplement_sections = Vec::<String>::new();
        let mut separate_developer_sections = Vec::<String>::new();
        let (previous_turn_settings, session_source, auto_compact_window_ids) = {
            let state = self.state.lock().await;
            (
                state.previous_turn_settings(),
                state.session_configuration.session_source.clone(),
                state.auto_compact_window_ids(),
            )
        };
        if let Some(model_switch_message) =
            crate::context_manager::updates::build_model_instructions_update_item(
                previous_turn_settings
                    .as_ref()
                    .map(|settings| settings.model.as_str()),
                turn_context,
            )
        {
            developer_sections.push(model_switch_message);
        }
        if let Some(developer_instructions) = turn_context.developer_instructions.as_deref()
            && !developer_instructions.is_empty()
        {
            developer_sections.push(developer_instructions.to_string());
        }
        if self.features.enabled(Feature::Personality)
            && let Some(personality) = turn_context.personality
        {
            let model_info = turn_context.model_info.clone();
            let has_baked_personality = model_info.supports_personality()
                && turn_context.base_instructions
                    == model_info.get_model_instructions(Some(personality));
            if !has_baked_personality
                && let Some(personality_message) =
                    crate::context_manager::updates::personality_message_for(
                        &model_info,
                        personality,
                    )
            {
                developer_sections
                    .push(PersonalitySpecInstructions::new(personality_message).render());
            }
        }
        if turn_context.config.include_skill_instructions {
            let host_catalog_in_world_state = turn_context
                .extension_data
                .get::<HostSkillsCatalogInWorldState>()
                .is_some();
            let available_skills = build_available_skills(
                turn_context.turn_skills.snapshot.outcome(),
                default_skill_metadata_budget(turn_context.model_info.context_window),
                SkillRenderSideEffects::ThreadStart {
                    session_telemetry: &self.services.session_telemetry,
                },
            );
            if let Some(available_skills) = available_skills {
                let warning_message = available_skills.warning_message.clone();
                let skills_instructions = AvailableSkillsInstructions::from_available_skills(
                    &available_skills,
                    turn_context.model_info.include_skills_usage_instructions,
                );
                if let Some(warning_message) = warning_message {
                    self.send_event_raw(Event {
                        id: String::new(),
                        msg: EventMsg::Warning(WarningEvent {
                            message: warning_message,
                        }),
                    })
                    .await;
                }
                if !host_catalog_in_world_state {
                    developer_sections.push(skills_instructions.render());
                }
            }
        }
        let context_contributors = self.services.extensions.context_contributors().to_vec();
        for contributor in &context_contributors {
            for fragment in contributor
                .contribute_thread_context(
                    &self.services.session_extension_data,
                    &self.services.thread_extension_data,
                )
                .await
            {
                push_prompt_fragment(
                    fragment,
                    &mut developer_sections,
                    &mut preamble_sections,
                    &mut contextual_user_sections,
                    &mut supplement_sections,
                    &mut separate_developer_sections,
                );
            }
        }
        for contributor in &context_contributors {
            for fragment in contributor
                .contribute_turn_context(TurnContextContributionInput {
                    thread_id: self.thread_id(),
                    turn_id: turn_context.sub_id.as_str(),
                    session_store: &self.services.session_extension_data,
                    thread_store: &self.services.thread_extension_data,
                    turn_store: turn_context.extension_data.as_ref(),
                    model_context_window: turn_context.model_context_window(),
                })
                .await
            {
                push_prompt_fragment(
                    fragment,
                    &mut developer_sections,
                    &mut preamble_sections,
                    &mut contextual_user_sections,
                    &mut supplement_sections,
                    &mut separate_developer_sections,
                );
            }
        }
        // This is full-context metadata. Steady-state context diffs should not re-emit it.
        if turn_context.config.features.enabled(Feature::TokenBudget)
            && turn_context.model_context_window().is_some()
        {
            let mcp_result = mcp
                .manager()
                .call_tool(
                    "notes",
                    "thread_hint",
                    /*arguments*/ None,
                    Some(serde_json::json!({
                        "threadId": self.thread_id().to_string(),
                    })),
                )
                .await
                .ok()
                .and_then(|result| {
                    let text = result
                        .content
                        .iter()
                        .filter_map(|content| {
                            content.get("text").and_then(serde_json::Value::as_str)
                        })
                        .filter(|text| !text.is_empty())
                        .collect::<Vec<_>>()
                        .join("\n");
                    (!text.is_empty()).then_some(text)
                });
            developer_sections.push(
                crate::context::TokenBudgetContext::new(
                    self.thread_id(),
                    auto_compact_window_ids.first_window_id,
                    auto_compact_window_ids.previous_window_id,
                    auto_compact_window_ids.window_id,
                    mcp_result,
                )
                .render(),
            );
            if let Some(guidance_message) = turn_context
                .config
                .token_budget
                .as_ref()
                .and_then(|config| config.guidance_message.as_deref())
                .filter(|message| !message.trim().is_empty())
            {
                developer_sections
                    .push(crate::context::ContextWindowGuidance::new(guidance_message).render());
            }
        }
        for fragment in world_state.render_full() {
            match fragment.role() {
                "developer" => developer_sections.push(fragment.render()),
                "user" => contextual_user_sections.push(fragment.render()),
                _ => {}
            }
        }

        let multi_agent_v2_usage_hint_text =
            multi_agents::usage_hint_text(turn_context, &session_source);

        let mut items = Vec::with_capacity(4);
        if let Some(developer_message) =
            crate::context_manager::updates::build_developer_update_item(developer_sections)
        {
            items.push(developer_message);
        }
        for section in separate_developer_sections {
            if let Some(developer_message) =
                crate::context_manager::updates::build_developer_update_item(vec![section])
            {
                items.push(developer_message);
            }
        }
        if let Some(usage_hint_text) = multi_agent_v2_usage_hint_text
            && let Some(usage_hint_message) =
                crate::context_manager::updates::build_developer_update_item(vec![
                    usage_hint_text.to_string(),
                ])
        {
            items.push(usage_hint_message);
        }
        if let Some(multi_agent_mode) = multi_agents::effective_multi_agent_mode(turn_context)
            && let Some(instructions) = MultiAgentModeInstructions::from_mode(multi_agent_mode)
        {
            items.push(ContextualUserFragment::into(instructions));
        }
        if let Some(msg) =
            crate::context_manager::updates::build_contextual_user_message(preamble_sections)
        {
            items.push(msg);
        }
        if let Some(contextual_user_message) =
            crate::context_manager::updates::build_contextual_user_message(contextual_user_sections)
        {
            items.push(contextual_user_message);
        }
        if let Some(msg) =
            crate::context_manager::updates::build_contextual_user_message(supplement_sections)
        {
            items.push(msg);
        }
        // New context windows and compaction install these items directly into replacement history.
        for item in &mut items {
            item.set_turn_id_if_missing(&turn_context.sub_id);
        }
        items
    }

    #[tracing::instrument(level = "trace", skip_all, fields(item_count = items.len()))]
    pub(crate) async fn persist_rollout_items(&self, items: &[RolloutItem]) {
        if let Some(live_thread) = self.live_thread()
            && let Err(e) = live_thread.append_items(items).await
        {
            error!("failed to record rollout items: {e:#}");
        }
    }

    pub(crate) async fn clone_history(&self) -> ContextManager {
        let state = self.state.lock().await;
        state.clone_history()
    }

    pub(crate) async fn release_resident_memory(&self) {
        let mut state = self.state.lock().await;
        state.replace_history(Vec::new(), None);
        state.set_token_info(None);
        state.set_previous_turn_settings(None);
    }

    pub(crate) async fn restore_live_fork_hydration(&self, hydration: LiveForkHydration) {
        let previous_turn_settings =
            hydration
                .reference_context_item
                .as_ref()
                .map(|item| PreviousTurnSettings {
                    model: item.model.clone(),
                    comp_hash: item.comp_hash.clone(),
                });
        let mut state = self.state.lock().await;
        state.set_reference_context_item(hydration.reference_context_item);
        if let Some(world_state_baseline) = hydration.world_state_baseline {
            state.history.set_world_state_baseline(world_state_baseline);
        }
        state.set_token_info(hydration.token_info);
        state.set_previous_turn_settings(previous_turn_settings);
    }

    pub(crate) async fn current_window_id(&self) -> String {
        let state = self.state.lock().await;
        let thread_id = self.thread_id;
        let window_number = state.auto_compact_window_number();
        format!("{thread_id}:{window_number}")
    }

    pub(crate) async fn advance_auto_compact_window(&self) -> (u64, AutoCompactWindowIds) {
        let mut state = self.state.lock().await;
        state.advance_auto_compact_window()
    }

    pub(crate) async fn request_new_context_window(&self) {
        let mut state = self.state.lock().await;
        state.request_new_context_window();
    }

    pub(crate) async fn take_new_context_window_request(&self) -> bool {
        let mut state = self.state.lock().await;
        state.take_new_context_window_request()
    }

    pub(crate) async fn start_new_context_window(
        &self,
        turn_context: &TurnContext,
        world_state: Arc<WorldState>,
    ) -> u64 {
        let window = {
            let mut state = self.state.lock().await;
            state.start_new_context_window()
        };
        let (window_number, window_ids) = window;
        let context_items = self
            .build_initial_context_with_world_state(turn_context, world_state.as_ref())
            .await;
        let turn_context_item = turn_context.to_turn_context_item();
        self.replace_compacted_history(
            turn_context,
            context_items,
            Some(turn_context_item),
            Some(world_state),
            CompactedItem {
                message: String::new(),
                replacement_history: None,
                window_number: Some(window_number),
                first_window_id: Some(window_ids.first_window_id.to_string()),
                previous_window_id: window_ids.previous_window_id.map(|id| id.to_string()),
                window_id: Some(window_ids.window_id.to_string()),
            },
        )
        .await;
        self.recompute_token_usage(turn_context).await;
        window_number
    }

    pub(crate) async fn reference_context_item(&self) -> Option<TurnContextItem> {
        let state = self.state.lock().await;
        state.reference_context_item()
    }

    /// Clears the incremental context baseline before a per-turn route switch.
    ///
    /// A provider, model, or effort selected only for one routed turn must
    /// receive a complete local replay instead of a diff against a baseline
    /// owned by the persistent orchestrator route.
    pub(crate) async fn force_full_context_replay(&self) {
        let mut state = self.state.lock().await;
        state.set_reference_context_item(None);
    }

    /// Persist the latest turn context snapshot for the first real user turn and for
    /// steady-state turns that emit model-visible context updates.
    ///
    /// When the reference snapshot is missing, this injects full initial context. Otherwise, it
    /// emits only context diffs.
    ///
    /// If full context is injected and a model switch occurred, this prepends the
    /// `<model_switch>` developer message so model-specific instructions are not lost.
    ///
    /// This is the normal runtime path that establishes a new `reference_context_item`.
    /// Mid-turn compaction is the other path that can re-establish that reference when it
    /// reinjects full initial context into replacement history. Live world-state changes may
    /// independently advance their in-memory baseline within a turn.
    #[instrument(level = "trace", skip_all)]
    pub(crate) async fn record_context_updates_and_set_reference_context_item(
        &self,
        step_context: &StepContext,
    ) -> Arc<WorldState> {
        let turn_context = step_context.turn.as_ref();
        let reference_context_item = {
            let state = self.state.lock().await;
            state.reference_context_item()
        };
        let turn_context_item = turn_context.to_turn_context_item();
        let turn_context_changed = reference_context_item.as_ref() != Some(&turn_context_item);
        let should_inject_full_context = reference_context_item.is_none();
        let world_state = Arc::new(self.build_world_state_for_step(step_context).await);
        // Full initial context resets the baseline; later turns persist only its changes.
        let (mut context_items, world_state_item) = if should_inject_full_context {
            let context_items = self
                .build_initial_context_with_world_state_and_mcp(
                    turn_context,
                    world_state.as_ref(),
                    step_context.mcp.as_ref(),
                )
                .await;
            let snapshot = world_state.snapshot();
            self.state
                .lock()
                .await
                .history
                .set_world_state_baseline(snapshot.clone());
            (
                context_items,
                Some(WorldStateItem::full(snapshot.into_value())),
            )
        } else {
            // Steady-state path: append only built-in context diffs here; turn-scoped extension
            // context is added below.
            let mut context_items = self
                .build_settings_update_items(reference_context_item.as_ref(), turn_context)
                .await;
            let (world_state_items, world_state_item) = {
                let mut state = self.state.lock().await;
                let (fragments, rollout_item) =
                    state.history.update_world_state(world_state.as_ref());
                (
                    crate::context_manager::updates::merge_contextual_fragments(fragments),
                    rollout_item,
                )
            };
            context_items.extend(world_state_items);
            (context_items, world_state_item)
        };
        if !should_inject_full_context && turn_context_changed {
            context_items.extend(
                self.build_turn_context_contribution_items(turn_context)
                    .await,
            );
        }
        // A snapshot can change without producing model-visible or TurnContext updates.
        let only_world_state_changed = !turn_context_changed && context_items.is_empty();
        if only_world_state_changed && world_state_item.is_none() {
            return world_state;
        }
        if !context_items.is_empty() {
            self.record_conversation_items(turn_context, &context_items)
                .await;
        }
        // Persist state only after any model-visible context generated from it.
        if let Some(world_state_item) = world_state_item {
            self.persist_rollout_items(&[RolloutItem::WorldState(world_state_item)])
                .await;
        }
        // A snapshot-only change does not require a duplicate TurnContext record.
        if only_world_state_changed {
            return world_state;
        }
        // Persist one `TurnContextItem` per real user turn so resume/lazy replay can recover the
        // latest durable baseline even when this turn emitted no model-visible context diffs.
        self.persist_rollout_items(&[RolloutItem::TurnContext(turn_context_item.clone())])
            .await;

        // Advance the persisted-settings baseline even when this turn emitted no model-visible
        // context items.
        let mut state = self.state.lock().await;
        state.set_reference_context_item(Some(turn_context_item));
        world_state
    }

    pub(crate) async fn record_token_usage_info_with_response_id(
        &self,
        turn_context: &TurnContext,
        response_id: Option<&str>,
        token_usage: Option<&TokenUsage>,
    ) -> XedocResult<()> {
        if let Some(token_usage) = token_usage {
            let token_info = {
                let mut state = self.state.lock().await;
                state
                    .update_token_info_from_usage(token_usage, turn_context.model_context_window());
                if matches!(
                    turn_context.config.model_auto_compact_token_limit_scope,
                    AutoCompactTokenLimitScope::BodyAfterPrefix
                ) {
                    state.ensure_auto_compact_window_server_prefill_from_usage(token_usage);
                }
                let model_slug = turn_context.model_info.slug.clone();
                let model_prices = turn_context
                    .config
                    .model_providers
                    .get(&turn_context.config.model_provider_id)
                    .and_then(|provider| provider.model_prices.as_ref());
                state
                    .cost_tracker
                    .record_usage(&model_slug, token_usage, model_prices);
                state.token_info()
            };
            let budget_result = self.record_rollout_budget_usage(token_usage);
            if let Some(token_info) = token_info.as_ref() {
                for contributor in self.services.extensions.token_usage_contributors() {
                    contributor
                        .on_token_usage(
                            &self.services.session_extension_data,
                            &self.services.thread_extension_data,
                            turn_context.extension_data.as_ref(),
                            token_info,
                        )
                        .await;
                }
            }
            budget_result?;
        }
        self.record_model_router_invocation(turn_context, response_id, token_usage, "regular")
            .await;
        Ok(())
    }

    pub(crate) async fn record_auxiliary_token_usage(
        &self,
        turn_context: &TurnContext,
        response_id: Option<&str>,
        token_usage: Option<&TokenUsage>,
        invocation_kind: &str,
    ) {
        if let Some(token_usage) = token_usage {
            let mut state = self.state.lock().await;
            let model_prices = turn_context
                .config
                .model_providers
                .get(&turn_context.config.model_provider_id)
                .and_then(|provider| provider.model_prices.as_ref());
            state.cost_tracker.record_usage(
                &turn_context.model_info.slug,
                token_usage,
                model_prices,
            );
        }
        self.record_model_router_invocation(
            turn_context,
            response_id,
            token_usage,
            invocation_kind,
        )
        .await;
        self.send_token_count_event(turn_context).await;
    }

    pub(crate) async fn recompute_token_usage(&self, turn_context: &TurnContext) {
        let history = self.clone_history().await;
        let base_instructions = Self::base_instructions_for_turn(turn_context);
        let Some(estimated_total_tokens) =
            history.estimate_token_count_with_base_instructions(&base_instructions)
        else {
            return;
        };
        {
            let mut state = self.state.lock().await;
            let mut info = state.token_info().unwrap_or(TokenUsageInfo {
                total_token_usage: TokenUsage::default(),
                last_token_usage: TokenUsage::default(),
                model_context_window: None,
            });

            info.last_token_usage = TokenUsage {
                input_tokens: 0,
                cached_input_tokens: 0,
                cache_write_input_tokens: 0,
                output_tokens: 0,
                reasoning_output_tokens: 0,
                total_tokens: estimated_total_tokens.max(0),
            };

            if let Some(model_context_window) = turn_context.model_context_window() {
                info.model_context_window = Some(model_context_window);
            }

            state.set_token_info(Some(info));
        }
        self.set_auto_compact_window_estimated_prefill_for_scope(
            turn_context,
            estimated_total_tokens,
        )
        .await;
        self.send_token_count_event(turn_context).await;
    }

    pub(crate) async fn update_rate_limits(
        &self,
        turn_context: &TurnContext,
        new_rate_limits: RateLimitSnapshot,
    ) {
        self.record_rate_limits_info(new_rate_limits).await;
        self.send_token_count_event(turn_context).await;
    }

    pub(crate) async fn record_rate_limits_info(&self, new_rate_limits: RateLimitSnapshot) {
        {
            let mut state = self.state.lock().await;
            state.set_rate_limits(new_rate_limits);
        }
    }

    pub(crate) async fn mcp_dependency_prompted(&self) -> HashSet<String> {
        let state = self.state.lock().await;
        state.mcp_dependency_prompted()
    }

    pub(crate) async fn record_mcp_dependency_prompted<I>(&self, names: I)
    where
        I: IntoIterator<Item = String>,
    {
        let mut state = self.state.lock().await;
        state.record_mcp_dependency_prompted(names);
    }

    pub(crate) async fn set_server_reasoning_included(&self, included: bool) {
        let mut state = self.state.lock().await;
        state.set_server_reasoning_included(included);
    }

    pub(crate) async fn send_token_count_event(&self, turn_context: &TurnContext) {
        self.send_event(turn_context, self.token_count_event().await)
            .await;
    }

    pub(crate) async fn token_count_event(&self) -> EventMsg {
        let (info, rate_limits, session_cost_usd, token_optimizer) = {
            let state = self.state.lock().await;
            let (info, rate_limits) = state.token_info_and_rate_limits();
            let cost = state.cost_tracker.available_cost_usd();
            let token_optimizer = self
                .services
                .reduction_sink
                .as_ref()
                .map(|sink| sink.session_stats())
                .map(
                    |stats| xedoc_protocol::protocol::TokenOptimizerSessionStats {
                        reductions: stats.reductions,
                        tokens_saved: stats.tokens_saved,
                        cost_saved_usd: stats.cost_saved_usd,
                    },
                )
                .filter(|stats| stats.reductions > 0);
            (info, rate_limits, cost, token_optimizer)
        };
        EventMsg::TokenCount(TokenCountEvent {
            info,
            rate_limits,
            session_cost_usd,
            token_optimizer,
        })
    }

    pub(crate) async fn set_total_tokens_full(&self, turn_context: &TurnContext) {
        if let Some(context_window) = turn_context.model_context_window() {
            let mut state = self.state.lock().await;
            state.set_token_usage_full(context_window);
        }
        self.send_token_count_event(turn_context).await;
    }

    pub(crate) async fn record_response_item_and_emit_turn_item(
        &self,
        turn_context: &TurnContext,
        response_item: ResponseItem,
    ) {
        // Add to conversation history and persist response item to rollout.
        self.record_conversation_items(turn_context, std::slice::from_ref(&response_item))
            .await;

        // Derive a turn item and emit lifecycle events if applicable.
        if let Some(item) = parse_turn_item(&response_item) {
            self.emit_turn_item_started(turn_context, &item).await;
            self.emit_turn_item_completed(turn_context, item).await;
        }
    }

    pub(crate) async fn record_user_prompt_and_emit_turn_item(
        &self,
        turn_context: &TurnContext,
        input: &[UserInput],
        client_id: Option<String>,
    ) {
        // Persist the user message to history, but emit the turn item from `UserInput` so
        // UI-only `text_elements` are preserved. `ResponseItem::Message` does not carry
        // those spans, and `record_response_item_and_emit_turn_item` would drop them.
        let mut response_item = self.response_item_from_user_input(input.to_vec());
        if let Some(client_id) = client_id.as_deref() {
            Self::assign_missing_response_item_id(&mut response_item);
            if let Some(item_id) = input_delivery::input_identity(&response_item) {
                let association = async {
                    xedoc_state::PromptDeliveryStore::open(&turn_context.config.xedoc_home)
                        .await?
                        .associate(
                            &self.thread_id.to_string(),
                            client_id,
                            &item_id,
                            &turn_context.sub_id,
                        )
                        .await
                }
                .await;
                if let Err(error) = association {
                    warn!(%error, "input delivery correlation unavailable; receipt remains unknown");
                }
            }
        }
        self.record_conversation_items(turn_context, std::slice::from_ref(&response_item))
            .await;
        let mut user_message_item = UserMessageItem::new(input);
        user_message_item.client_id = client_id;
        let turn_item = TurnItem::UserMessage(user_message_item);
        self.emit_turn_item_started(turn_context, &turn_item).await;
        self.emit_turn_item_completed(turn_context, turn_item).await;
        self.ensure_rollout_materialized().await;
    }

    pub(crate) async fn notify_stream_error(
        &self,
        turn_context: &TurnContext,
        message: impl Into<String>,
        xedoc_error: XedocErr,
    ) {
        let additional_details = xedoc_error.to_string();
        let xedoc_error_info = XedocErrorInfo::ResponseStreamDisconnected {
            http_status_code: xedoc_error.http_status_code_value(),
        };
        let event = EventMsg::StreamError(StreamErrorEvent {
            message: message.into(),
            xedoc_error_info: Some(xedoc_error_info),
            additional_details: Some(additional_details),
        });
        self.send_event(turn_context, event).await;
    }

    /// Inject additional user input into the currently active turn.
    ///
    /// Returns the active turn id when accepted.
    #[expect(
        clippy::await_holding_invalid_type,
        reason = "active turn checks and turn state updates must remain atomic"
    )]
    pub async fn steer_input(
        &self,
        input: Vec<UserInput>,
        additional_context: BTreeMap<String, AdditionalContextEntry>,
        expected_turn_id: Option<&str>,
        client_user_message_id: Option<String>,
        responsesapi_client_metadata: Option<HashMap<String, String>>,
    ) -> Result<String, SteerInputError> {
        self.steer_input_with_turn_context(
            input,
            additional_context,
            expected_turn_id,
            client_user_message_id,
            responsesapi_client_metadata,
        )
        .await
        .map(|(turn_id, _)| turn_id)
    }

    /// Inject additional input and retain the accepted active turn context.
    #[expect(
        clippy::await_holding_invalid_type,
        reason = "active turn checks and turn state updates must remain atomic"
    )]
    pub(crate) async fn steer_input_with_turn_context(
        &self,
        input: Vec<UserInput>,
        additional_context: BTreeMap<String, AdditionalContextEntry>,
        expected_turn_id: Option<&str>,
        client_user_message_id: Option<String>,
        responsesapi_client_metadata: Option<HashMap<String, String>>,
    ) -> Result<(String, Arc<TurnContext>), SteerInputError> {
        let mut active = self.active_turn.lock().await;
        let Some(active_turn) = active.as_mut() else {
            return Err(SteerInputError::NoActiveTurn(input));
        };
        if !active_turn.has_user_input {
            return Err(SteerInputError::NoActiveTurn(input));
        }

        let Some(active_task) = active_turn.task.as_ref() else {
            return Err(SteerInputError::NoActiveTurn(input));
        };
        let active_turn_id = &active_task.turn_context.sub_id;

        if let Some(expected_turn_id) = expected_turn_id
            && expected_turn_id != active_turn_id
        {
            return Err(SteerInputError::ExpectedTurnMismatch {
                expected: expected_turn_id.to_string(),
                actual: active_turn_id.clone(),
            });
        }

        match active_task.kind {
            crate::state::TaskKind::Regular => {}
            crate::state::TaskKind::Review => {
                return Err(SteerInputError::ActiveTurnNotSteerable {
                    turn_kind: NonSteerableTurnKind::Review,
                });
            }
            crate::state::TaskKind::Compact => {
                return Err(SteerInputError::ActiveTurnNotSteerable {
                    turn_kind: NonSteerableTurnKind::Compact,
                });
            }
        }

        if input.is_empty() {
            return Err(SteerInputError::EmptyInput);
        }

        let additional_context_input = {
            let mut state = self.state.lock().await;
            state.additional_context.merge(additional_context)
        };

        if let Some(responsesapi_client_metadata) = responsesapi_client_metadata {
            active_task
                .turn_context
                .turn_metadata_state
                .set_responsesapi_client_metadata(responsesapi_client_metadata);
        }

        let mut pending_input = additional_context_input
            .into_iter()
            .map(ResponseItem::from)
            .map(TurnInput::ResponseItem)
            .collect::<Vec<_>>();
        pending_input.push(TurnInput::UserInput {
            content: input,
            client_id: client_user_message_id,
        });
        self.input_queue
            .extend_pending_input_and_accept_mailbox_delivery_for_turn_state(
                active_turn.turn_state.as_ref(),
                pending_input,
            )
            .await;
        Ok((
            active_turn_id.clone(),
            Arc::clone(&active_task.turn_context),
        ))
    }

    /// Removes user input that is still pending for the expected active turn.
    ///
    /// Returns `false` when the turn changed, the input was already consumed, or no matching
    /// client id exists.
    #[expect(
        clippy::await_holding_invalid_type,
        reason = "active turn checks and turn state updates must remain atomic"
    )]
    pub async fn cancel_pending_steer(
        &self,
        client_user_message_id: &str,
        expected_turn_id: &str,
    ) -> bool {
        let active = self.active_turn.lock().await;
        let Some(active_task) = active
            .as_ref()
            .and_then(|active_turn| active_turn.task.as_ref())
        else {
            return false;
        };
        if active_task.turn_context.sub_id != expected_turn_id {
            return false;
        }
        let Some(active_turn) = active.as_ref() else {
            return false;
        };
        let mut turn_state = active_turn.turn_state.lock().await;
        turn_state
            .pending_input
            .remove_user_input_by_client_id(client_user_message_id)
    }

    pub async fn interrupt_task(self: &Arc<Self>) {
        info!("interrupt received: abort current task, if any");
        let pending_events = match &self.deferred_model_catalog {
            Some(catalog) => catalog.submissions.cancel_pending(),
            None => Vec::new(),
        };
        if !pending_events.is_empty()
            && let Some(prewarm) = self.take_session_startup_prewarm().await
        {
            prewarm.abort().await;
        }
        let had_active_turn = self.active_turn.lock().await.is_some();
        self.cancel_scripted_interactions().await;
        self.abort_all_tasks(TurnAbortReason::Interrupted).await;
        if !had_active_turn {
            self.cancel_mcp_startup().await;
        }
        for event in pending_events {
            self.send_event_raw(event).await;
        }
    }

    pub(crate) fn hooks(&self) -> Arc<Hooks> {
        self.services.hooks.load_full()
    }

    pub(crate) async fn set_hook_environment_attached(&self, attached: bool) {
        self.state
            .lock()
            .await
            .session_configuration
            .hook_environment_attached = attached;
    }

    pub(crate) async fn hook_environment_variables(&self) -> Option<Arc<BTreeMap<String, String>>> {
        let state = self.state.lock().await;
        state
            .session_configuration
            .hook_environment_attached
            .then(|| state.session_configuration.environment_variables.clone())
            .flatten()
    }

    pub(crate) fn user_shell(&self) -> Arc<shell::Shell> {
        Arc::clone(&self.services.user_shell)
    }

    pub(crate) async fn current_rollout_path(&self) -> anyhow::Result<Option<PathBuf>> {
        let Some(live_thread) = self.live_thread() else {
            return Ok(None);
        };
        live_thread.local_rollout_path().await.map_err(Into::into)
    }

    pub(crate) async fn hook_transcript_path(&self) -> Option<PathBuf> {
        self.ensure_rollout_materialized().await;
        match self.current_rollout_path().await {
            Ok(path) => path,
            Err(err) => {
                warn!("{err}");
                None
            }
        }
    }

    pub(crate) async fn take_pending_session_start_source(
        &self,
    ) -> Option<xedoc_hooks::SessionStartSource> {
        let mut state = self.state.lock().await;
        state.take_pending_session_start_source()
    }

    fn show_raw_agent_reasoning(&self) -> bool {
        self.services.show_raw_agent_reasoning
    }
}

/// Builds the hook engine for one config snapshot, including any enabled plugin hooks.
async fn build_hooks_for_config(
    config: &Config,
    plugins_manager: &PluginsManager,
    environment: Option<&TurnEnvironment>,
) -> Hooks {
    let (hook_shell_program, hook_shell_argv) = environment
        .and_then(|environment| environment.shell.as_ref())
        .map(|shell| {
            let mut argv = shell.derive_exec_args("", /*use_login_shell*/ false);
            let program = argv.remove(0);
            let _ = argv.pop();
            (Some(program), argv)
        })
        .unwrap_or_default();
    let plugins_input = config.plugins_config_input();
    let plugin_outcome = plugins_manager.plugins_for_config(&plugins_input).await;
    let plugin_hook_sources = plugin_outcome.effective_plugin_hook_sources();
    let plugin_hook_load_warnings = plugin_outcome.effective_plugin_hook_warnings();
    Hooks::new(HooksConfig {
        legacy_notify_argv: config.notify.clone(),
        feature_enabled: config.features.enabled(Feature::XedocHooks),
        bypass_hook_trust: config.bypass_hook_trust,
        config_layer_stack: Some(config.config_layer_stack.clone()),
        plugin_hook_sources,
        plugin_hook_load_warnings,
        shell_program: hook_shell_program,
        shell_args: hook_shell_argv,
    })
}
