use super::deferred_submissions::CatalogSubmissionKind;
use super::deferred_submissions::DeferredSubmissions;
use super::deferred_submissions::catalog_submission_kind;
use super::*;
use std::collections::VecDeque;
use tokio::sync::OnceCell;
use xedoc_protocol::protocol::Submission;

pub(crate) struct DeferredModelCatalog {
    preparation: Shared<BoxFuture<'static, Result<(), String>>>,
    abort: tokio::task::AbortHandle,
    ready: OnceCell<()>,
    pub(super) submissions: Arc<DeferredSubmissions>,
}

impl DeferredModelCatalog {
    pub(super) fn new(models_manager: SharedModelsManager, config: Arc<Config>) -> Self {
        let preparation = tokio::spawn(async move {
            models_manager
                .list_models(
                    RefreshStrategy::OnlineIfUncached,
                    config.http_client_factory(),
                )
                .await;
        });
        Self {
            abort: preparation.abort_handle(),
            preparation: async move {
                preparation
                    .await
                    .map_err(|error| format!("model catalog preparation task failed: {error}"))
            }
            .boxed()
            .shared(),
            ready: OnceCell::new(),
            submissions: Arc::new(DeferredSubmissions::new()),
        }
    }
}

impl Drop for DeferredModelCatalog {
    fn drop(&mut self) {
        self.abort.abort();
    }
}

impl Session {
    #[tracing::instrument(level = "trace", skip_all)]
    pub(crate) async fn ensure_model_catalog_ready(&self) -> XedocResult<()> {
        let Some(catalog) = &self.deferred_model_catalog else {
            return Ok(());
        };
        catalog
            .ready
            .get_or_try_init(|| async {
                catalog.preparation.clone().await.map_err(XedocErr::Fatal)?;
                let (base_instructions, warning) = loop {
                    let snapshot = self.state.lock().await.session_configuration.clone();
                    let config = Self::build_effective_session_config(&snapshot);
                    let model_info = self
                        .services
                        .models_manager
                        .get_model_info_for_provider(
                            snapshot.collaboration_mode.model(),
                            &config.model_provider_id,
                            &config.to_models_manager_config(),
                        )
                        .await;
                    let mut state = self.state.lock().await;
                    let configuration = &mut state.session_configuration;
                    if configuration.collaboration_mode != snapshot.collaboration_mode
                        || configuration.original_config_do_not_use.model_provider_id
                            != snapshot.original_config_do_not_use.model_provider_id
                        || configuration.personality != snapshot.personality
                        || configuration.service_tier != snapshot.service_tier
                        || configuration.base_instructions != snapshot.base_instructions
                    {
                        continue;
                    }
                    if config.base_instructions.is_none() {
                        configuration.base_instructions =
                            model_info.get_model_instructions(configuration.personality);
                    }
                    let fast_mode = config.features.enabled(Feature::FastMode);
                    let warning = unsupported_service_tier_warning(
                        configuration.service_tier.as_deref(),
                        fast_mode,
                        &model_info,
                    );
                    configuration.service_tier = get_service_tier(
                        configuration.service_tier.clone(),
                        fast_mode,
                        &model_info,
                    );
                    break (configuration.base_instructions.clone(), warning);
                };
                if let Some(live_thread) = self.live_thread() {
                    live_thread
                        .set_base_instructions(BaseInstructions {
                            text: base_instructions,
                        })
                        .await
                        .map_err(|error| {
                            XedocErr::Fatal(format!(
                                "failed to persist resolved model instructions: {error}"
                            ))
                        })?;
                }
                if let Some(message) = warning {
                    self.send_event_raw_without_materializing_rollout(Event {
                        id: INITIAL_SUBMIT_ID.to_owned(),
                        msg: EventMsg::Warning(WarningEvent { message }),
                    })
                    .await;
                }
                catalog
                    .submissions
                    .accepting
                    .store(false, std::sync::atomic::Ordering::Release);
                Ok::<_, XedocErr>(())
            })
            .await?;
        Ok(())
    }

    pub(super) async fn prepare_catalog_submission(
        self: &Arc<Self>,
        submission: Submission,
        receiver: &Receiver<Submission>,
        pending: &mut VecDeque<Submission>,
        cancellation: Option<&CancellationToken>,
    ) -> Option<Submission> {
        let kind = catalog_submission_kind(&submission.op);
        let Some(catalog) = &self.deferred_model_catalog else {
            return Some(submission);
        };
        if catalog.ready.initialized() || matches!(kind, CatalogSubmissionKind::Control) {
            return Some(submission);
        }
        if cancellation.is_some_and(CancellationToken::is_cancelled) {
            return None;
        }
        if matches!(kind, CatalogSubmissionKind::ManualTurn) {
            self.agent_status.send_replace(AgentStatus::Running);
        }
        let preparation = self.ensure_model_catalog_ready();
        tokio::pin!(preparation);
        let interrupted = async {
            match cancellation {
                Some(cancellation) => cancellation.cancelled().await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::pin!(interrupted);
        loop {
            let next = tokio::select! {
                biased;
                _ = &mut interrupted => return None,
                next = receiver.recv() => {
                    let Ok(next) = next else {
                        return None;
                    };
                    next
                }
                result = &mut preparation => {
                    if let Err(error) = result {
                        self.send_event_raw(Event {
                            id: submission.id,
                            msg: EventMsg::Error(ErrorEvent {
                                message: error.to_string(),
                                xedoc_error_info: Some(XedocErrorInfo::Other),
                            }),
                        }).await;
                        return None;
                    }
                    return Some(submission);
                }
            };
            if matches!(next.op, Op::Interrupt | Op::Shutdown) {
                pending.push_front(submission);
                return Some(next);
            }
            match next.op.clone() {
                Op::ThreadSettings { thread_settings } => {
                    handlers::update_thread_settings(self, next.id, thread_settings).await;
                }
                _ => pending.push_back(next),
            }
        }
    }
}
