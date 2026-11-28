use std::collections::HashSet;
use std::future::Future;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;

use crate::config_manager::ConfigManager;
use crate::connection_rpc_gate::ConnectionRpcGate;
use crate::current_time::app_server_time_provider;
use crate::error_code::invalid_request;
use crate::extensions::ThreadExtensionDependencies;
use crate::extensions::app_server_extension_event_sink;
use crate::extensions::thread_extensions;
use crate::fs_watch::FsWatchManager;
use crate::outgoing_message::ConnectionId;
use crate::outgoing_message::ConnectionRequestId;
use crate::outgoing_message::OutgoingMessageSender;
use crate::outgoing_message::RequestContext;
use crate::plugin_watcher::PluginWatcher;
use crate::remote_session_registry::RemoteSessionRegistry;
use crate::request_processors::AccountRequestProcessor;
use crate::request_processors::CatalogRequestProcessor;
use crate::request_processors::CommandExecRequestProcessor;
use crate::request_processors::ConfigRequestProcessor;
use crate::request_processors::EnvironmentRequestProcessor;
use crate::request_processors::FsRequestProcessor;
use crate::request_processors::GitRequestProcessor;
use crate::request_processors::InitializeRequestProcessor;
use crate::request_processors::MarketplaceRequestProcessor;
use crate::request_processors::McpRequestProcessor;
use crate::request_processors::ModelManagerRequestProcessor;
use crate::request_processors::ModelRouterReportRequestProcessor;
use crate::request_processors::PluginRequestProcessor;
use crate::request_processors::ProcessExecRequestProcessor;
use crate::request_processors::SearchRequestProcessor;
use crate::request_processors::ThreadGoalRequestProcessor;
use crate::request_processors::ThreadRequestProcessor;
use crate::request_processors::TurnRequestProcessor;
use crate::request_processors::VoiceRequestProcessor;
use crate::request_serialization::QueuedInitializedRequest;
use crate::request_serialization::RequestSerializationQueueKey;
use crate::request_serialization::RequestSerializationQueues;
use crate::session_extension_manager::SessionExtensionManager;
use crate::session_script_host::SessionScriptHost;
use crate::session_script_registry::SessionScriptRegistration;
use crate::session_script_registry::SessionScriptRegistry;
use crate::skills_watcher::SkillsWatcher;
use crate::thread_state::ThreadStateManager;
use crate::transport::AppServerTransport;
use crate::transport::SessionScriptConnectionScope;
use tokio::sync::Mutex;
use tokio::sync::Semaphore;
use tokio::sync::broadcast;
use tokio::sync::watch;
use tokio::time::Duration;
use tokio::time::timeout;
use tracing::Instrument;
use xedoc_app_server_protocol::ClientNotification;
use xedoc_app_server_protocol::ClientRequest;
use xedoc_app_server_protocol::ClientResponsePayload;
use xedoc_app_server_protocol::ConfigWarningNotification;
use xedoc_app_server_protocol::ExperimentalApi;
use xedoc_app_server_protocol::JSONRPCError;
use xedoc_app_server_protocol::JSONRPCErrorError;
use xedoc_app_server_protocol::JSONRPCNotification;
use xedoc_app_server_protocol::JSONRPCRequest;
use xedoc_app_server_protocol::JSONRPCResponse;
use xedoc_app_server_protocol::SessionScriptCapability;
use xedoc_app_server_protocol::experimental_required_message;
use xedoc_arg0::Arg0DispatchPaths;
use xedoc_core::ThreadManager;
use xedoc_core::config::Config;
use xedoc_exec_server::EnvironmentManager;
use xedoc_goal_extension::GoalService;
use xedoc_home::XedocHomeUserInstructionsProvider;
use xedoc_login::AuthManager;
use xedoc_protocol::ThreadId;
use xedoc_protocol::protocol::SessionSource;
use xedoc_protocol::protocol::W3cTraceContext;
use xedoc_rollout::StateDbHandle;
use xedoc_state::log_db::LogDbLayer;

use crate::model_router_report_server::ModelRouterReportServer;
use crate::models_refresh_worker::ModelsRefreshWorker;
use crate::web_ui_server::WebUiServer;

const CONNECTION_RPC_DRAIN_TIMEOUT: Duration = Duration::from_secs(/*secs*/ 30);

fn deserialize_client_request(
    request: &JSONRPCRequest,
) -> Result<ClientRequest, JSONRPCErrorError> {
    serde_json::to_value(request)
        .map_err(|err| invalid_request(format!("Invalid request: {err}")))
        .and_then(|request_json| {
            serde_json::from_value(request_json)
                .map_err(|err| invalid_request(format!("Invalid request: {err}")))
        })
}

fn authorize_session_script_request(
    request: &ClientRequest,
    registration: &SessionScriptRegistration,
) -> Result<(), JSONRPCErrorError> {
    let thread_id = registration.thread_id.to_string();
    let may_send_input = registration
        .capabilities
        .contains(&SessionScriptCapability::UserInputSend);
    match request {
        ClientRequest::ScriptRead { .. }
        | ClientRequest::ScriptUnregister { .. }
        | ClientRequest::ScriptRespond { .. }
        | ClientRequest::ScriptMessage { .. }
        | ClientRequest::ScriptRemoteSessionRegister { .. }
        | ClientRequest::ScriptRemoteSessionUpdate { .. } => Ok(()),
        ClientRequest::TurnStart { params, .. }
            if may_send_input
                && params.thread_id == thread_id
                && params.responsesapi_client_metadata.is_none()
                && params.additional_context.is_none()
                && params.environments.is_none()
                && params.cwd.is_none()
                && params.runtime_workspace_roots.is_none()
                && params.approval_policy.is_none()
                && params.sandbox_policy.is_none()
                && params.permissions.is_none()
                && params.model.is_none()
                && params.service_tier.is_none()
                && params.effort.is_none()
                && params.summary.is_none()
                && params.personality.is_none()
                && params.output_schema.is_none()
                && params.collaboration_mode.is_none()
                && params.multi_agent_mode.is_none()
                && params.model_provider.is_none() =>
        {
            Ok(())
        }
        ClientRequest::TurnSteer { params, .. }
            if may_send_input
                && params.thread_id == thread_id
                && params.responsesapi_client_metadata.is_none()
                && params.additional_context.is_none() =>
        {
            Ok(())
        }
        ClientRequest::InputDeliveryRead { params, .. } if params.thread_id == thread_id => Ok(()),
        _ => Err(invalid_request(
            "a session-script connection may only use its registered script methods and granted input capability",
        )),
    }
}

pub(crate) struct MessageProcessor {
    outgoing: Arc<OutgoingMessageSender>,
    models_refresh_worker: ModelsRefreshWorker,
    plugin_watcher: Arc<PluginWatcher>,
    skills_watcher: Arc<SkillsWatcher>,
    account_processor: AccountRequestProcessor,
    catalog_processor: CatalogRequestProcessor,
    command_exec_processor: CommandExecRequestProcessor,
    process_exec_processor: ProcessExecRequestProcessor,
    config_processor: ConfigRequestProcessor,
    environment_processor: EnvironmentRequestProcessor,
    fs_processor: FsRequestProcessor,
    git_processor: GitRequestProcessor,
    initialize_processor: InitializeRequestProcessor,
    marketplace_processor: MarketplaceRequestProcessor,
    mcp_processor: McpRequestProcessor,
    model_manager_processor: ModelManagerRequestProcessor,
    model_router_report_processor: ModelRouterReportRequestProcessor,
    model_router_report_server: ModelRouterReportServer,
    web_ui_server: WebUiServer,
    plugin_processor: PluginRequestProcessor,
    search_processor: SearchRequestProcessor,
    thread_goal_processor: ThreadGoalRequestProcessor,
    thread_processor: ThreadRequestProcessor,
    turn_processor: TurnRequestProcessor,
    voice_processor: VoiceRequestProcessor,
    session_extension_manager: SessionExtensionManager,
    request_serialization_queues: RequestSerializationQueues,
}

#[derive(Debug)]
pub(crate) struct ConnectionSessionState {
    pub(crate) rpc_gate: Arc<ConnectionRpcGate>,
    initialized: OnceLock<InitializedConnectionSessionState>,
    session_script: Arc<AtomicBool>,
    session_script_scope: Option<SessionScriptConnectionScope>,
}

#[derive(Debug)]
pub(crate) struct InitializedConnectionSessionState {
    pub(crate) experimental_api_enabled: bool,
    pub(crate) opted_out_notification_methods: HashSet<String>,
    pub(crate) app_server_client_name: String,
    pub(crate) client_version: String,
    pub(crate) supports_openai_form_elicitation: bool,
}

impl Default for ConnectionSessionState {
    fn default() -> Self {
        Self::new()
    }
}

impl ConnectionSessionState {
    pub(crate) fn new() -> Self {
        Self::new_with_session_script_scope(None)
    }

    pub(crate) fn new_with_session_script_scope(
        session_script_scope: Option<SessionScriptConnectionScope>,
    ) -> Self {
        Self {
            rpc_gate: Arc::new(ConnectionRpcGate::new()),
            initialized: OnceLock::new(),
            session_script: Arc::new(AtomicBool::new(false)),
            session_script_scope,
        }
    }

    pub(crate) fn initialized(&self) -> bool {
        self.initialized.get().is_some()
    }

    pub(crate) fn experimental_api_enabled(&self) -> bool {
        self.initialized
            .get()
            .is_some_and(|session| session.experimental_api_enabled)
    }

    pub(crate) fn opted_out_notification_methods(&self) -> HashSet<String> {
        self.initialized
            .get()
            .map(|session| session.opted_out_notification_methods.clone())
            .unwrap_or_default()
    }

    pub(crate) fn app_server_client_name(&self) -> Option<&str> {
        self.initialized
            .get()
            .map(|session| session.app_server_client_name.as_str())
    }

    pub(crate) fn client_version(&self) -> Option<&str> {
        self.initialized
            .get()
            .map(|session| session.client_version.as_str())
    }

    pub(crate) fn supports_openai_form_elicitation(&self) -> bool {
        self.initialized
            .get()
            .is_some_and(|session| session.supports_openai_form_elicitation)
    }

    pub(crate) fn mark_session_script(&self) {
        self.session_script
            .store(true, std::sync::atomic::Ordering::Release);
    }

    pub(crate) fn clear_session_script(&self) {
        self.session_script
            .store(false, std::sync::atomic::Ordering::Release);
    }

    pub(crate) fn is_session_script(&self) -> bool {
        self.session_script
            .load(std::sync::atomic::Ordering::Acquire)
    }

    pub(crate) fn session_script_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.session_script)
    }

    pub(crate) fn session_script_scope(&self) -> Option<&SessionScriptConnectionScope> {
        self.session_script_scope.as_ref()
    }

    pub(crate) fn initialize(&self, session: InitializedConnectionSessionState) -> Result<(), ()> {
        self.initialized.set(session).map_err(|_| ())
    }
}

pub(crate) struct MessageProcessorArgs {
    pub(crate) outgoing: Arc<OutgoingMessageSender>,
    pub(crate) arg0_paths: Arg0DispatchPaths,
    pub(crate) config: Arc<Config>,
    pub(crate) config_manager: ConfigManager,
    pub(crate) environment_manager: Arc<EnvironmentManager>,
    pub(crate) log_db: Option<LogDbLayer>,
    pub(crate) state_db: Option<StateDbHandle>,
    pub(crate) config_warnings: Vec<ConfigWarningNotification>,
    pub(crate) session_source: SessionSource,
    pub(crate) auth_manager: Arc<AuthManager>,
    pub(crate) installation_id: String,
    pub(crate) plugin_startup_tasks: crate::PluginStartupTasks,
    pub(crate) session_script_host: Arc<Mutex<SessionScriptHost>>,
}

impl MessageProcessor {
    /// Create a new `MessageProcessor`, retaining a handle to the outgoing
    /// `Sender` so handlers can enqueue messages to be written to stdout.
    pub(crate) fn new(args: MessageProcessorArgs) -> Self {
        let MessageProcessorArgs {
            outgoing,
            arg0_paths,
            config,
            config_manager,
            environment_manager,
            log_db,
            state_db,
            config_warnings,
            session_source,
            auth_manager,
            installation_id,
            plugin_startup_tasks,
            session_script_host,
        } = args;
        let thread_state_manager = ThreadStateManager::new();
        let session_script_registry = SessionScriptRegistry::new(&config.session_scripts);
        let remote_session_registry = RemoteSessionRegistry::default();
        // The thread store is intentionally process-scoped. Config reloads can
        // affect per-thread behavior, but they must not move newly started,
        // resumed, or forked threads to a different persistence backend/root.
        let thread_store = xedoc_core::thread_store_from_config(config.as_ref(), state_db.clone());
        let environment_manager_for_requests = Arc::clone(&environment_manager);
        let environment_manager_for_extensions = Arc::clone(&environment_manager);
        let restriction_product = session_source.restriction_product();
        let executor_skill_provider: Arc<dyn xedoc_skills_extension::SkillProvider> = Arc::new(
            xedoc_skills_extension::ExecutorSkillProvider::new_with_restriction_product(
                Arc::clone(&environment_manager_for_extensions),
                restriction_product,
            ),
        );
        let goal_service = Arc::new(GoalService::new());
        let thread_manager = Arc::new_cyclic(|thread_manager| {
            ThreadManager::new(
                config.as_ref(),
                auth_manager.clone(),
                xedoc_core::build_models_manager(config.as_ref(), auth_manager.clone()),
                session_source,
                environment_manager,
                thread_extensions(ThreadExtensionDependencies {
                    event_sink: app_server_extension_event_sink(
                        outgoing.clone(),
                        thread_state_manager.clone(),
                    ),
                    auth_manager: auth_manager.clone(),
                    state_db: state_db.clone(),
                    thread_manager: thread_manager.clone(),
                    goal_service: Arc::clone(&goal_service),
                    environment_manager: Arc::clone(&environment_manager_for_extensions),
                    executor_skill_provider: Arc::clone(&executor_skill_provider),
                    thread_store: Arc::clone(&thread_store),
                }),
                Arc::new(XedocHomeUserInstructionsProvider::new(
                    config.xedoc_home.clone(),
                )),
                Arc::clone(&thread_store),
                xedoc_core::local_agent_graph_store_from_state_db(state_db.as_ref()),
                installation_id,
                Some(app_server_time_provider(
                    outgoing.clone(),
                    thread_state_manager.clone(),
                )),
            )
        });
        let session_extension_manager = SessionExtensionManager::new(
            Arc::clone(&config),
            Arc::clone(&thread_manager),
            thread_state_manager.clone(),
            outgoing.clone(),
            session_script_registry.clone(),
            session_script_host,
        );
        let models_manager = thread_manager.get_models_manager();
        let models_refresh_worker =
            crate::models_refresh_worker::spawn(&models_manager, config.http_client_factory());
        let skills_watcher = SkillsWatcher::new(thread_manager.skills_service(), outgoing.clone());

        let pending_thread_unloads = Arc::new(Mutex::new(HashSet::new()));
        let thread_watch_manager =
            crate::thread_status::ThreadWatchManager::new_with_outgoing(outgoing.clone());
        let thread_list_state_permit = Arc::new(Semaphore::new(/*permits*/ 1));
        let (session_script_thread_started_tx, _) = broadcast::channel(32);
        let request_serialization_queues = RequestSerializationQueues::default();
        let config_processor = ConfigRequestProcessor::new(
            outgoing.clone(),
            config_manager.clone(),
            thread_manager.clone(),
            state_db.clone(),
        );
        let on_effective_plugins_changed =
            crate::effective_plugin_change::effective_plugins_changed_callback(
                Arc::clone(&thread_manager),
                outgoing.clone(),
                config_manager.clone(),
                config_processor.clone(),
                session_extension_manager.clone(),
            );
        let plugin_watcher = PluginWatcher::new(
            config.xedoc_home.as_path(),
            Arc::clone(&on_effective_plugins_changed),
        );
        let account_processor = AccountRequestProcessor::new(
            auth_manager.clone(),
            Arc::clone(&thread_manager),
            outgoing.clone(),
            Arc::clone(&config),
            config_manager.clone(),
        );
        let catalog_processor = CatalogRequestProcessor::new(
            outgoing.clone(),
            Arc::clone(&skills_watcher),
            Arc::clone(&thread_manager),
            Arc::clone(&config),
            config_manager.clone(),
        );
        let command_exec_processor = CommandExecRequestProcessor::new(
            arg0_paths.clone(),
            Arc::clone(&config),
            outgoing.clone(),
            config_manager.clone(),
            Arc::clone(&environment_manager_for_requests),
        );
        let process_exec_processor = ProcessExecRequestProcessor::new(
            outgoing.clone(),
            Arc::clone(&environment_manager_for_requests),
        );
        let git_processor = GitRequestProcessor::new();
        let initialize_processor = InitializeRequestProcessor::new(
            outgoing.clone(),
            Arc::clone(&config),
            config_warnings.clone(),
        );
        let marketplace_processor = MarketplaceRequestProcessor::new(
            Arc::clone(&config),
            config_manager.clone(),
            Arc::clone(&thread_manager),
        );
        let mcp_processor = McpRequestProcessor::new(
            auth_manager.clone(),
            Arc::clone(&thread_manager),
            outgoing.clone(),
            config_manager.clone(),
        );
        let model_manager_processor = ModelManagerRequestProcessor::new(
            Arc::clone(&config),
            auth_manager.clone(),
            models_manager.clone(),
        );
        let model_router_report_processor =
            ModelRouterReportRequestProcessor::new(state_db.clone());
        let model_router_report_server = ModelRouterReportServer::new(
            model_router_report_processor.clone(),
            Arc::clone(&config),
        );
        let web_ui_server = WebUiServer::new(Arc::clone(&thread_manager));
        let plugin_processor = PluginRequestProcessor::new(
            auth_manager.clone(),
            Arc::clone(&thread_manager),
            outgoing.clone(),
            config_manager.clone(),
            on_effective_plugins_changed,
        );
        let search_processor = SearchRequestProcessor::new(outgoing.clone());
        let thread_goal_processor = ThreadGoalRequestProcessor::new(
            Arc::clone(&thread_manager),
            outgoing.clone(),
            Arc::clone(&config),
            thread_state_manager.clone(),
            state_db.clone(),
            Arc::clone(&goal_service),
        );
        let voice_processor = VoiceRequestProcessor::new(
            auth_manager.clone(),
            Arc::clone(&thread_manager),
            Arc::clone(&config),
        );
        let thread_processor = ThreadRequestProcessor::new(
            auth_manager,
            Arc::clone(&thread_manager),
            outgoing.clone(),
            arg0_paths.clone(),
            Arc::clone(&config),
            config_manager.clone(),
            Arc::clone(&thread_store),
            Arc::clone(&pending_thread_unloads),
            thread_state_manager.clone(),
            session_script_registry.clone(),
            session_extension_manager.clone(),
            remote_session_registry,
            thread_watch_manager.clone(),
            Arc::clone(&thread_list_state_permit),
            thread_goal_processor.clone(),
            state_db,
            log_db,
            Arc::clone(&skills_watcher),
            config_warnings,
            session_script_thread_started_tx,
        );
        let turn_processor = TurnRequestProcessor::new(
            Arc::clone(&thread_manager),
            outgoing.clone(),
            arg0_paths,
            Arc::clone(&config),
            config_manager,
            pending_thread_unloads,
            thread_state_manager,
            session_script_registry,
            session_extension_manager.clone(),
            thread_watch_manager,
            thread_list_state_permit,
            Arc::clone(&skills_watcher),
        );
        if matches!(plugin_startup_tasks, crate::PluginStartupTasks::Start) {
            // Keep plugin startup warmups aligned at app-server startup.
            thread_manager
                .plugins_manager()
                .maybe_start_plugin_startup_tasks_for_config(&config.plugins_config_input());
        }
        let environment_processor =
            EnvironmentRequestProcessor::new(thread_manager.environment_manager());
        let fs_processor = FsRequestProcessor::new(
            Arc::clone(&environment_manager_for_requests),
            FsWatchManager::new(outgoing.clone()),
        );

        Self {
            outgoing,
            models_refresh_worker,
            plugin_watcher,
            skills_watcher,
            account_processor,
            catalog_processor,
            command_exec_processor,
            process_exec_processor,
            config_processor,
            environment_processor,
            fs_processor,
            git_processor,
            initialize_processor,
            marketplace_processor,
            mcp_processor,
            model_manager_processor,
            model_router_report_processor,
            model_router_report_server,
            web_ui_server,
            plugin_processor,
            search_processor,
            thread_goal_processor,
            thread_processor,
            turn_processor,
            voice_processor,
            session_extension_manager,
            request_serialization_queues,
        }
    }

    pub(crate) fn clear_runtime_references(&self) {
        self.account_processor.clear_external_auth();
        self.models_refresh_worker.shutdown();
        self.plugin_watcher.shutdown();
        self.skills_watcher.shutdown();
        self.model_router_report_server.shutdown();
        self.web_ui_server.shutdown();
    }

    pub(crate) async fn process_request(
        self: &Arc<Self>,
        connection_id: ConnectionId,
        request: JSONRPCRequest,
        transport: &AppServerTransport,
        session: Arc<ConnectionSessionState>,
    ) {
        let request_method = request.method.as_str();
        tracing::trace!(
            ?connection_id,
            request_id = ?request.id,
            "app-server request: {request_method}"
        );
        let request_id = ConnectionRequestId {
            connection_id,
            request_id: request.id.clone(),
        };
        let request_span =
            crate::app_server_tracing::request_span(&request, transport, connection_id, &session);
        let request_trace = request.trace.as_ref().map(|trace| W3cTraceContext {
            traceparent: trace.traceparent.clone(),
            tracestate: trace.tracestate.clone(),
        });
        let request_context = RequestContext::new(request_id.clone(), request_span, request_trace);
        Self::run_request_with_context(
            Arc::clone(&self.outgoing),
            request_context.clone(),
            async {
                let xedoc_request = deserialize_client_request(&request);
                let result = match xedoc_request {
                    Ok(xedoc_request) => {
                        // Websocket callers finalize outbound readiness in lib.rs after mirroring
                        // session state into outbound state and sending initialize notifications to
                        // this specific connection. Passing `None` avoids marking the connection
                        // ready too early from inside the shared request handler.
                        self.handle_client_request(
                            request_id.clone(),
                            xedoc_request,
                            Arc::clone(&session),
                            /*outbound_initialized*/ None,
                            request_context.clone(),
                        )
                        .await
                    }
                    Err(error) => Err(error),
                };
                if let Err(error) = result {
                    self.outgoing.send_error(request_id.clone(), error).await;
                }
            },
        )
        .await;
    }

    /// Handles a typed request path used by in-process embedders.
    ///
    /// This bypasses JSON request deserialization but keeps identical request
    /// semantics by delegating to `handle_client_request`.
    pub(crate) async fn process_client_request(
        self: &Arc<Self>,
        connection_id: ConnectionId,
        request: ClientRequest,
        session: Arc<ConnectionSessionState>,
        outbound_initialized: &AtomicBool,
    ) {
        let request_id = ConnectionRequestId {
            connection_id,
            request_id: request.id().clone(),
        };
        let request_span =
            crate::app_server_tracing::typed_request_span(&request, connection_id, &session);
        let request_context =
            RequestContext::new(request_id.clone(), request_span, /*parent_trace*/ None);
        tracing::trace!(
            ?connection_id,
            request_id = ?request_id.request_id,
            "app-server typed request"
        );
        Self::run_request_with_context(
            Arc::clone(&self.outgoing),
            request_context.clone(),
            async {
                // In-process clients do not have the websocket transport loop that performs
                // post-initialize bookkeeping, so they still finalize outbound readiness in
                // the shared request handler.
                let result = self
                    .handle_client_request(
                        request_id.clone(),
                        request,
                        Arc::clone(&session),
                        Some(outbound_initialized),
                        request_context.clone(),
                    )
                    .await;
                if let Err(error) = result {
                    self.outgoing.send_error(request_id.clone(), error).await;
                }
            },
        )
        .await;
    }

    pub(crate) async fn process_notification(&self, notification: JSONRPCNotification) {
        // Currently, we do not expect to receive any notifications from the
        // client, so we just log them.
        tracing::info!("<- notification: {:?}", notification);
    }

    /// Handles typed notifications from in-process clients.
    pub(crate) async fn process_client_notification(&self, notification: ClientNotification) {
        // Currently, we do not expect to receive any typed notifications from
        // in-process clients, so we just log them.
        tracing::info!("<- typed notification: {:?}", notification);
    }

    async fn run_request_with_context<F>(
        outgoing: Arc<OutgoingMessageSender>,
        request_context: RequestContext,
        request_fut: F,
    ) where
        F: Future<Output = ()>,
    {
        outgoing
            .register_request_context(request_context.clone())
            .await;
        request_fut.instrument(request_context.span()).await;
    }

    pub(crate) fn thread_created_receiver(&self) -> broadcast::Receiver<ThreadId> {
        self.thread_processor.thread_created_receiver()
    }

    pub(crate) fn session_script_thread_started_receiver(&self) -> broadcast::Receiver<ThreadId> {
        self.thread_processor
            .session_script_thread_started_receiver()
    }

    pub(crate) fn session_script_thread_removed_receiver(&self) -> broadcast::Receiver<ThreadId> {
        self.thread_processor
            .session_script_thread_removed_receiver()
    }

    pub(crate) fn session_extension_manager(&self) -> SessionExtensionManager {
        self.session_extension_manager.clone()
    }

    pub(crate) async fn send_initialize_notifications_to_connection(
        &self,
        connection_id: ConnectionId,
    ) {
        self.initialize_processor
            .send_initialize_notifications_to_connection(connection_id)
            .await;
    }

    pub(crate) async fn connection_initialized(&self, connection_id: ConnectionId) {
        self.thread_processor
            .connection_initialized(connection_id)
            .await;
    }

    pub(crate) async fn send_initialize_notifications(&self) {
        self.initialize_processor
            .send_initialize_notifications()
            .await;
    }

    pub(crate) async fn try_attach_thread_listener(
        &self,
        thread_id: ThreadId,
        connection_ids: Vec<ConnectionId>,
    ) {
        self.thread_processor
            .try_attach_thread_listener(thread_id, connection_ids)
            .await;
    }

    pub(crate) async fn is_loaded_root_thread(&self, thread_id: ThreadId) -> bool {
        self.thread_processor.is_loaded_root_thread(thread_id).await
    }

    pub(crate) async fn drain_background_tasks(&self) {
        self.models_refresh_worker.shutdown();
        self.thread_processor.drain_background_tasks().await;
    }

    pub(crate) async fn cancel_active_login(&self) {
        self.account_processor.cancel_active_login().await;
    }

    pub(crate) async fn clear_all_thread_listeners(&self) {
        self.thread_processor.clear_all_thread_listeners().await;
    }

    pub(crate) async fn shutdown_threads(&self) {
        self.thread_processor.shutdown_threads().await;
    }

    pub(crate) async fn connection_closed(
        &self,
        connection_id: ConnectionId,
        session_state: &ConnectionSessionState,
    ) {
        if timeout(
            CONNECTION_RPC_DRAIN_TIMEOUT,
            session_state.rpc_gate.shutdown(),
        )
        .await
        .is_err()
        {
            tracing::warn!(
                ?connection_id,
                timeout_seconds = CONNECTION_RPC_DRAIN_TIMEOUT.as_secs(),
                "timed out waiting for connection RPCs to drain"
            );
        }
        self.outgoing.connection_closed(connection_id).await;
        self.fs_processor.connection_closed(connection_id).await;
        self.command_exec_processor
            .connection_closed(connection_id)
            .await;
        self.process_exec_processor
            .connection_closed(connection_id)
            .await;
        self.thread_processor.connection_closed(connection_id).await;
    }

    pub(crate) fn subscribe_running_assistant_turn_count(&self) -> watch::Receiver<usize> {
        self.thread_processor
            .subscribe_running_assistant_turn_count()
    }

    /// Handle a standalone JSON-RPC response originating from the peer.
    pub(crate) async fn process_response(&self, response: JSONRPCResponse) {
        tracing::info!("<- response: {:?}", response);
        let JSONRPCResponse { id, result, .. } = response;
        self.outgoing.notify_client_response(id, result).await
    }

    /// Handle an error object received from the peer.
    pub(crate) async fn process_error(&self, err: JSONRPCError) {
        tracing::error!("<- error: {:?}", err);
        self.outgoing.notify_client_error(err.id, err.error).await;
    }

    async fn handle_client_request(
        self: &Arc<Self>,
        connection_request_id: ConnectionRequestId,
        xedoc_request: ClientRequest,
        session: Arc<ConnectionSessionState>,
        // `Some(...)` means the caller wants initialize to immediately mark the
        // connection outbound-ready. Websocket JSON-RPC calls pass `None` so
        // lib.rs can deliver connection-scoped initialize notifications first.
        outbound_initialized: Option<&AtomicBool>,
        request_context: RequestContext,
    ) -> Result<(), JSONRPCErrorError> {
        let connection_id = connection_request_id.connection_id;
        if let ClientRequest::Initialize { request_id, params } = xedoc_request {
            let connection_initialized = self
                .initialize_processor
                .initialize(
                    connection_id,
                    request_id,
                    params,
                    &session,
                    outbound_initialized,
                )
                .await?;
            if connection_initialized {
                self.thread_processor
                    .connection_initialized(connection_id)
                    .await;
            }
            return Ok(());
        }

        self.dispatch_initialized_client_request(
            connection_request_id,
            xedoc_request,
            session,
            request_context,
        )
        .await
    }

    async fn dispatch_initialized_client_request(
        self: &Arc<Self>,
        connection_request_id: ConnectionRequestId,
        xedoc_request: ClientRequest,
        session: Arc<ConnectionSessionState>,
        request_context: RequestContext,
    ) -> Result<(), JSONRPCErrorError> {
        if !session.initialized() {
            return Err(invalid_request("Not initialized"));
        }

        if let Some(reason) = xedoc_request.experimental_reason()
            && !session.experimental_api_enabled()
        {
            return Err(invalid_request(experimental_required_message(reason)));
        }
        let connection_id = connection_request_id.connection_id;

        let serialization_scope = xedoc_request.serialization_scope();
        let app_server_client_name = session.app_server_client_name().map(str::to_string);
        let client_version = session.client_version().map(str::to_string);
        let supports_openai_form_elicitation = session.supports_openai_form_elicitation();
        let error_request_id = connection_request_id.clone();
        let rpc_gate = Arc::clone(&session.rpc_gate);
        let session_for_request = Arc::clone(&session);
        let processor = Arc::clone(self);
        let span = request_context.span();
        let request = QueuedInitializedRequest::new(
            rpc_gate,
            async move {
                let processor_for_request = Arc::clone(&processor);
                let result = processor_for_request
                    .handle_initialized_client_request(
                        connection_request_id,
                        xedoc_request,
                        request_context,
                        app_server_client_name,
                        client_version,
                        supports_openai_form_elicitation,
                        session_for_request,
                    )
                    .await;
                if let Err(error) = result {
                    processor.outgoing.send_error(error_request_id, error).await;
                }
            }
            .instrument(span),
        );

        if let Some(scope) = serialization_scope {
            let (key, access) = RequestSerializationQueueKey::from_scope(connection_id, scope);
            self.request_serialization_queues
                .enqueue(key, access, request)
                .await;
        } else {
            tokio::spawn(async move {
                request.run().await;
            });
        }
        Ok(())
    }

    async fn handle_initialized_client_request(
        self: Arc<Self>,
        connection_request_id: ConnectionRequestId,
        xedoc_request: ClientRequest,
        request_context: RequestContext,
        app_server_client_name: Option<String>,
        client_version: Option<String>,
        supports_openai_form_elicitation: bool,
        session: Arc<ConnectionSessionState>,
    ) -> Result<(), JSONRPCErrorError> {
        let connection_id = connection_request_id.connection_id;
        let request_id = ConnectionRequestId {
            connection_id,
            request_id: xedoc_request.id().clone(),
        };

        let registration = self
            .thread_processor
            .session_script_registration(connection_id)
            .await;
        if session.session_script_scope().is_some() || session.is_session_script() {
            if let Some(registration) = registration.as_ref() {
                authorize_session_script_request(&xedoc_request, registration)?;
            } else if !matches!(
                xedoc_request,
                ClientRequest::ScriptRegister { .. } | ClientRequest::ScriptUnregister { .. }
            ) {
                return Err(invalid_request(
                    "an unregistered session-script connection may only register or unregister a script",
                ));
            }
        }

        let result: Result<Option<ClientResponsePayload>, JSONRPCErrorError> = match xedoc_request {
            ClientRequest::Initialize { .. } => {
                panic!("Initialize should be handled before initialized request dispatch");
            }
            ClientRequest::ConfigRead { params, .. } => self
                .config_processor
                .read(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::ConfigValueWrite { params, .. } => {
                self.config_processor.value_write(params).await.map(Some)
            }
            ClientRequest::ConfigBatchWrite { params, .. } => {
                self.config_processor.batch_write(params).await.map(Some)
            }
            ClientRequest::TokenUsageOptimizerRead { params: _, .. } => self
                .config_processor
                .token_usage_optimizer_read()
                .await
                .map(|response| Some(response.into())),
            ClientRequest::TokenUsageOptimizerReport { params, .. } => self
                .config_processor
                .token_usage_optimizer_report(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::TokenUsageOptimizerWrite { params, .. } => self
                .config_processor
                .token_usage_optimizer_write(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::ExperimentalFeatureEnablementSet { params, .. } => {
                self.config_processor
                    .experimental_feature_enablement_set(request_id.clone(), params)
                    .await
            }
            ClientRequest::ConfigRequirementsRead { params: _, .. } => self
                .config_processor
                .config_requirements_read()
                .await
                .map(|response| Some(response.into())),
            ClientRequest::EnvironmentAdd { params, .. } => {
                self.environment_processor.environment_add(params).await
            }
            ClientRequest::EnvironmentInfo { params, .. } => {
                self.environment_processor.environment_info(params).await
            }
            ClientRequest::EnvironmentStatus { params, .. } => {
                self.environment_processor.environment_status(params).await
            }
            ClientRequest::FsReadFile { params, .. } => self
                .fs_processor
                .read_file(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::FsWriteFile { params, .. } => self
                .fs_processor
                .write_file(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::FsCreateDirectory { params, .. } => self
                .fs_processor
                .create_directory(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::FsGetMetadata { params, .. } => self
                .fs_processor
                .get_metadata(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::FsReadDirectory { params, .. } => self
                .fs_processor
                .read_directory(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::FsRemove { params, .. } => self
                .fs_processor
                .remove(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::FsCopy { params, .. } => self
                .fs_processor
                .copy(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::FsWatch { params, .. } => self
                .fs_processor
                .watch(connection_id, params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::FsUnwatch { params, .. } => self
                .fs_processor
                .unwatch(connection_id, params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::ModelProviderCapabilitiesRead { params: _, .. } => self
                .config_processor
                .model_provider_capabilities_read()
                .await
                .map(|response| Some(response.into())),
            ClientRequest::ModelManagerRead { params: _, .. } => self
                .model_manager_processor
                .read()
                .map(|response| Some(response.into())),
            ClientRequest::ModelManagerUpdate { params, .. } => self
                .model_manager_processor
                .update(params)
                .map(|response| Some(response.into())),
            ClientRequest::ModelRouterAbControl { params, .. } => self
                .thread_processor
                .model_router_ab_control(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::ModelRouterSettingsOpen { params, .. } => self
                .config_processor
                .model_router_settings_open(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::ModelRouterSettingsRespond { params, .. } => self
                .config_processor
                .model_router_settings_respond(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::ModelRouterModeRead { params, .. } => self
                .config_processor
                .model_router_mode_read(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::ModelRouterModeCycle { params, .. } => self
                .config_processor
                .model_router_mode_cycle(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::ModelRouterReportRead { params, .. } => self
                .model_router_report_processor
                .read(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::ModelRouterReportOpen { params: _, .. } => self
                .model_router_report_server
                .open()
                .await
                .map(|response| Some(response.into())),
            ClientRequest::ThreadWebUiOpen { params, .. } => self
                .web_ui_server
                .open(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::SessionExtensionList { params, .. } => self
                .session_extension_manager
                .list(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::SessionExtensionCommandInvoke { params, .. } => self
                .session_extension_manager
                .invoke(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::ModelProviderApiKeySet { params, .. } => self
                .model_manager_processor
                .set_api_key(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::ModelProviderApiKeyDelete { params, .. } => self
                .model_manager_processor
                .delete_api_key(params)
                .map(|response| Some(response.into())),
            ClientRequest::ModelProviderOauthDelete { params, .. } => self
                .model_manager_processor
                .delete_oauth(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::ModelProviderOauthStart { params, .. } => self
                .model_manager_processor
                .start_oauth(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::ThreadStart { params, .. } => {
                self.thread_processor
                    .thread_start(
                        request_id.clone(),
                        params,
                        app_server_client_name.clone(),
                        client_version.clone(),
                        supports_openai_form_elicitation,
                        request_context,
                    )
                    .await
            }
            ClientRequest::ThreadUnsubscribe { params, .. } => {
                self.thread_processor
                    .thread_unsubscribe(&request_id, params)
                    .await
            }
            ClientRequest::ScriptRegister { params, .. } => {
                self.thread_processor
                    .script_register(request_id.clone(), connection_id, params, session.as_ref())
                    .await
            }
            ClientRequest::ScriptUnregister { params, .. } => {
                self.thread_processor
                    .script_unregister(connection_id, params)
                    .await
            }
            ClientRequest::ScriptRead { params, .. } => {
                self.thread_processor
                    .script_read(connection_id, params)
                    .await
            }
            ClientRequest::ScriptRespond { params, .. } => {
                self.thread_processor
                    .script_respond(connection_id, params)
                    .await
            }
            ClientRequest::ScriptMessage { params, .. } => {
                self.thread_processor
                    .script_message(connection_id, params)
                    .await
            }
            ClientRequest::ScriptRemoteSessionRegister { params, .. } => {
                self.thread_processor
                    .script_remote_session_register(connection_id, params)
                    .await
            }
            ClientRequest::ScriptRemoteSessionUpdate { params, .. } => {
                self.thread_processor
                    .script_remote_session_update(connection_id, params)
                    .await
            }
            ClientRequest::RemoteSessionList { params, .. } => self
                .thread_processor
                .remote_session_list(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::RemoteSessionRead { params, .. } => self
                .thread_processor
                .remote_session_read(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::RemoteSessionAttach { params, .. } => self
                .thread_processor
                .remote_session_attach(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::RemoteSessionInput { params, .. } => self
                .thread_processor
                .remote_session_input(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::RemoteSessionCancel { params, .. } => self
                .thread_processor
                .remote_session_cancel(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::RemoteSessionDetach { params, .. } => self
                .thread_processor
                .remote_session_detach(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::ThreadResume { params, .. } => {
                let (result, resumed_thread_id) = self
                    .thread_processor
                    .thread_resume(
                        request_id.clone(),
                        params,
                        app_server_client_name.clone(),
                        client_version.clone(),
                        /*supports_openai_form_elicitation*/
                        supports_openai_form_elicitation,
                    )
                    .await?;
                if let Some(thread_id) = resumed_thread_id
                    && self.is_loaded_root_thread(thread_id).await
                {
                    self.session_extension_manager
                        .start_for_thread(thread_id)
                        .await;
                }
                Ok(result)
            }
            ClientRequest::ThreadFork { params, .. } => {
                self.thread_processor
                    .thread_fork(
                        request_id.clone(),
                        params,
                        app_server_client_name.clone(),
                        client_version.clone(),
                        /*supports_openai_form_elicitation*/
                        supports_openai_form_elicitation,
                    )
                    .await
            }
            ClientRequest::ThreadArchive { params, .. } => {
                self.thread_processor
                    .thread_archive(request_id.clone(), params)
                    .await
            }
            ClientRequest::ThreadDelete { params, .. } => {
                self.thread_processor
                    .thread_delete(request_id.clone(), params)
                    .await
            }
            ClientRequest::ThreadIncrementElicitation { params, .. } => {
                self.thread_processor
                    .thread_increment_elicitation(params)
                    .await
            }
            ClientRequest::ThreadDecrementElicitation { params, .. } => {
                self.thread_processor
                    .thread_decrement_elicitation(params)
                    .await
            }
            ClientRequest::ThreadSetName { params, .. } => {
                self.thread_processor
                    .thread_set_name(request_id.clone(), params)
                    .await
            }
            ClientRequest::ThreadGoalSet { params, .. } => {
                self.thread_goal_processor
                    .thread_goal_set(request_id.clone(), params)
                    .await
            }
            ClientRequest::ThreadGoalGet { params, .. } => {
                self.thread_goal_processor.thread_goal_get(params).await
            }
            ClientRequest::ThreadGoalClear { params, .. } => {
                self.thread_goal_processor
                    .thread_goal_clear(request_id.clone(), params)
                    .await
            }
            ClientRequest::ThreadVoiceStatus { params, .. } => self
                .voice_processor
                .status(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::ThreadVoiceLiveSession { params, .. } => self
                .voice_processor
                .live_session(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::ThreadVoiceTranscribe { params, .. } => self
                .voice_processor
                .transcribe(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::ThreadVoiceEndOfUtterance { params, .. } => self
                .voice_processor
                .end_of_utterance(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::ThreadVoiceSynthesize { params, .. } => self
                .voice_processor
                .synthesize(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::ThreadMetadataUpdate { params, .. } => {
                self.thread_processor.thread_metadata_update(params).await
            }
            ClientRequest::ThreadSettingsUpdate { params, .. } => {
                self.turn_processor
                    .thread_settings_update(&request_id, params)
                    .await
            }
            ClientRequest::ThreadUnarchive { params, .. } => {
                self.thread_processor
                    .thread_unarchive(request_id.clone(), params)
                    .await
            }
            ClientRequest::ThreadCompactStart { params, .. } => {
                self.thread_processor
                    .thread_compact_start(&request_id, params)
                    .await
            }
            ClientRequest::ThreadBackgroundTerminalsClean { params, .. } => {
                self.thread_processor
                    .thread_background_terminals_clean(&request_id, params)
                    .await
            }
            ClientRequest::ThreadBackgroundTerminalsList { params, .. } => {
                self.thread_processor
                    .thread_background_terminals_list(params)
                    .await
            }
            ClientRequest::ThreadBackgroundTerminalsTerminate { params, .. } => {
                self.thread_processor
                    .thread_background_terminals_terminate(params)
                    .await
            }
            ClientRequest::ThreadRollback { params, .. } => {
                self.thread_processor
                    .thread_rollback(&request_id, params, app_server_client_name.as_deref())
                    .await
            }
            ClientRequest::ThreadList { params, .. } => {
                self.thread_processor.thread_list(params).await
            }
            ClientRequest::ThreadSearch { params, .. } => {
                self.thread_processor.thread_search(params).await
            }
            ClientRequest::ThreadSearchOccurrences { params, .. } => {
                self.thread_processor
                    .thread_search_occurrences(params)
                    .await
            }
            ClientRequest::ThreadLoadedList { params, .. } => {
                self.thread_processor.thread_loaded_list(params).await
            }
            ClientRequest::ThreadActiveList { params, .. } => {
                self.thread_processor.thread_active_list(params).await
            }
            ClientRequest::ThreadRead { params, .. } => {
                self.thread_processor.thread_read(params).await
            }
            ClientRequest::ThreadTurnsList { params, .. } => {
                self.thread_processor.thread_turns_list(params).await
            }
            ClientRequest::ThreadItemsList { params, .. } => {
                self.thread_processor.thread_items_list(params).await
            }
            ClientRequest::ThreadShellCommand { params, .. } => {
                self.thread_processor
                    .thread_shell_command(&request_id, params)
                    .await
            }
            ClientRequest::GetConversationSummary { params, .. } => {
                self.thread_processor.conversation_summary(params).await
            }
            ClientRequest::SkillsList { params, .. } => {
                self.catalog_processor.skills_list(params).await
            }
            ClientRequest::SkillsExtraRootsSet { params, .. } => {
                self.catalog_processor.skills_extra_roots_set(params).await
            }
            ClientRequest::HooksList { params, .. } => {
                self.catalog_processor.hooks_list(params).await
            }
            ClientRequest::MarketplaceAdd { params, .. } => {
                self.marketplace_processor.marketplace_add(params).await
            }
            ClientRequest::MarketplaceRemove { params, .. } => {
                self.marketplace_processor.marketplace_remove(params).await
            }
            ClientRequest::MarketplaceUpgrade { params, .. } => {
                self.marketplace_processor.marketplace_upgrade(params).await
            }
            ClientRequest::PluginList { params, .. } => {
                self.plugin_processor.plugin_list(params).await
            }
            ClientRequest::PluginInstalled { params, .. } => {
                self.plugin_processor.plugin_installed(params).await
            }
            ClientRequest::PluginRead { params, .. } => {
                self.plugin_processor.plugin_read(params).await
            }
            ClientRequest::SkillsConfigWrite { params, .. } => {
                self.catalog_processor.skills_config_write(params).await
            }
            ClientRequest::PluginInstall { params, .. } => {
                self.plugin_processor.plugin_install(params).await
            }
            ClientRequest::PluginUninstall { params, .. } => {
                self.plugin_processor.plugin_uninstall(params).await
            }
            ClientRequest::ModelList { params, .. } => {
                self.catalog_processor.model_list(params).await
            }
            ClientRequest::ExperimentalFeatureList { params, .. } => {
                self.catalog_processor
                    .experimental_feature_list(params)
                    .await
            }
            ClientRequest::PermissionProfileList { params, .. } => {
                self.catalog_processor.permission_profile_list(params).await
            }
            ClientRequest::CollaborationModeList { params, .. } => {
                self.catalog_processor.collaboration_mode_list(params).await
            }
            ClientRequest::MockExperimentalMethod { params, .. } => {
                self.catalog_processor
                    .mock_experimental_method(params)
                    .await
            }
            ClientRequest::InputDeliveryRead { params, .. } => {
                self.turn_processor.input_delivery_read(params).await
            }
            ClientRequest::TurnStart { params, .. } => {
                self.turn_processor
                    .turn_start(
                        request_id.clone(),
                        params,
                        app_server_client_name.clone(),
                        client_version.clone(),
                        /*supports_openai_form_elicitation*/
                        supports_openai_form_elicitation,
                    )
                    .await
            }
            ClientRequest::ThreadInjectItems { params, .. } => {
                self.turn_processor.thread_inject_items(params).await
            }
            ClientRequest::TurnSteer { params, .. } => {
                self.turn_processor.turn_steer(&request_id, params).await
            }
            ClientRequest::TurnSteerCancel { params, .. } => {
                self.turn_processor
                    .turn_steer_cancel(&request_id, params)
                    .await
            }
            ClientRequest::TurnInterrupt { params, .. } => {
                self.turn_processor
                    .turn_interrupt(&request_id, params)
                    .await
            }
            ClientRequest::ReviewStart { params, .. } => {
                self.turn_processor.review_start(&request_id, params).await
            }
            ClientRequest::McpServerOauthLogin { params, .. } => {
                self.mcp_processor.mcp_server_oauth_login(params).await
            }
            ClientRequest::McpServerRefresh { params, .. } => {
                self.mcp_processor.mcp_server_refresh(params).await
            }
            ClientRequest::McpServerStatusList { params, .. } => {
                self.mcp_processor
                    .mcp_server_status_list(&request_id, params)
                    .await
            }
            ClientRequest::McpResourceRead { params, .. } => {
                self.mcp_processor
                    .mcp_resource_read(&request_id, params)
                    .await
            }
            ClientRequest::McpServerToolCall { params, .. } => {
                self.mcp_processor
                    .mcp_server_tool_call(&request_id, params)
                    .await
            }
            ClientRequest::LoginAccount { params, .. } => {
                self.account_processor
                    .login_account(request_id.clone(), params)
                    .await
            }
            ClientRequest::LogoutAccount { .. } => {
                self.account_processor
                    .logout_account(request_id.clone())
                    .await
            }
            ClientRequest::CancelLoginAccount { params, .. } => {
                self.account_processor.cancel_login_account(params).await
            }
            ClientRequest::GetAccount { params, .. } => {
                self.account_processor.get_account(params).await
            }
            ClientRequest::GetAuthStatus { params, .. } => {
                self.account_processor.get_auth_status(params).await
            }
            ClientRequest::GitDiffToRemote { params, .. } => {
                self.git_processor.git_diff_to_remote(params).await
            }
            ClientRequest::FuzzyFileSearch { params, .. } => self
                .search_processor
                .fuzzy_file_search(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::FuzzyFileSearchSessionStart { params, .. } => self
                .search_processor
                .fuzzy_file_search_session_start_response(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::FuzzyFileSearchSessionUpdate { params, .. } => self
                .search_processor
                .fuzzy_file_search_session_update_response(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::FuzzyFileSearchSessionStop { params, .. } => self
                .search_processor
                .fuzzy_file_search_session_stop(params)
                .await
                .map(|response| Some(response.into())),
            ClientRequest::OneOffCommandExec { params, .. } => {
                self.command_exec_processor
                    .one_off_command_exec(&request_id, params)
                    .await
            }
            ClientRequest::CommandExecWrite { params, .. } => {
                self.command_exec_processor
                    .command_exec_write(request_id.clone(), params)
                    .await
            }
            ClientRequest::CommandExecResize { params, .. } => {
                self.command_exec_processor
                    .command_exec_resize(request_id.clone(), params)
                    .await
            }
            ClientRequest::CommandExecTerminate { params, .. } => {
                self.command_exec_processor
                    .command_exec_terminate(request_id.clone(), params)
                    .await
            }
            ClientRequest::ProcessSpawn { params, .. } => self
                .process_exec_processor
                .process_spawn(request_id.clone(), params)
                .await
                .map(|()| None),
            ClientRequest::ProcessWriteStdin { params, .. } => {
                self.process_exec_processor
                    .process_write_stdin(request_id.clone(), params)
                    .await
            }
            ClientRequest::ProcessKill { params, .. } => {
                self.process_exec_processor
                    .process_kill(request_id.clone(), params)
                    .await
            }
            ClientRequest::ProcessResizePty { params, .. } => {
                self.process_exec_processor
                    .process_resize_pty(request_id.clone(), params)
                    .await
            }
        };

        match result {
            Ok(Some(response)) => {
                self.outgoing
                    .send_response_as(request_id.clone(), response)
                    .await;
            }
            Ok(None) => {}
            Err(error) => {
                self.outgoing.send_error(request_id.clone(), error).await;
            }
        }
        Ok(())
    }
}
