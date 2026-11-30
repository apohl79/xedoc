use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use tokio_util::sync::CancellationToken;
use xedoc_protocol::protocol::ErrorEvent;
use xedoc_protocol::protocol::Event;
use xedoc_protocol::protocol::EventMsg;
use xedoc_protocol::protocol::Op;
use xedoc_protocol::protocol::Submission;
use xedoc_protocol::protocol::TurnAbortReason;
use xedoc_protocol::protocol::TurnAbortedEvent;
use xedoc_protocol::protocol::XedocErrorInfo;

use super::Session;
use super::now_unix_timestamp_ms;

#[derive(Clone, Copy)]
pub(super) enum CatalogSubmissionKind {
    ManualTurn,
    Rollback,
    PendingWork,
    Mailbox,
    Control,
}

pub(super) fn catalog_submission_kind(op: &Op) -> CatalogSubmissionKind {
    match op {
        Op::UserInput { .. } | Op::Compact | Op::Review { .. } | Op::RunUserShellCommand { .. } => {
            CatalogSubmissionKind::ManualTurn
        }
        Op::ThreadRollback { .. } => CatalogSubmissionKind::Rollback,
        Op::StartPendingWork => CatalogSubmissionKind::PendingWork,
        Op::InterAgentCommunication { .. } | Op::ReleaseInterAgentCommunication { .. } => {
            CatalogSubmissionKind::Mailbox
        }
        _ => CatalogSubmissionKind::Control,
    }
}

struct DeferredSubmission {
    kind: CatalogSubmissionKind,
    cancellation: CancellationToken,
}

pub(crate) struct DeferredSubmissions {
    pub(super) accepting: AtomicBool,
    entries: Mutex<HashMap<String, DeferredSubmission>>,
}

pub(super) struct SubmissionAdmission {
    submissions: Arc<DeferredSubmissions>,
    id: Option<String>,
}

impl SubmissionAdmission {
    pub(super) fn commit(mut self) {
        self.id = None;
    }
}

impl Drop for SubmissionAdmission {
    fn drop(&mut self) {
        if let Some(id) = &self.id {
            self.submissions.finish(id);
        }
    }
}

impl DeferredSubmissions {
    pub(super) fn new() -> Self {
        Self {
            accepting: AtomicBool::new(true),
            entries: Mutex::new(HashMap::new()),
        }
    }

    pub(super) fn admit(self: &Arc<Self>, submission: &Submission) -> SubmissionAdmission {
        let kind = catalog_submission_kind(&submission.op);
        let mut id = None;
        if self.accepting.load(Ordering::Acquire)
            && !matches!(
                kind,
                CatalogSubmissionKind::Mailbox | CatalogSubmissionKind::Control
            )
        {
            let mut entries = self.entries.lock().unwrap();
            if self.accepting.load(Ordering::Acquire)
                && let std::collections::hash_map::Entry::Vacant(entry) =
                    entries.entry(submission.id.clone())
            {
                entry.insert(DeferredSubmission {
                    kind,
                    cancellation: CancellationToken::new(),
                });
                id = Some(submission.id.clone());
            }
        }
        SubmissionAdmission {
            submissions: Arc::clone(self),
            id,
        }
    }

    pub(super) fn cancellation(&self, id: &str) -> Option<CancellationToken> {
        self.entries
            .lock()
            .unwrap()
            .get(id)
            .map(|entry| entry.cancellation.clone())
    }

    /// Transfers cancellation ownership to a task or non-cancellation-safe dispatch.
    pub(super) fn claim(&self, id: &str) -> bool {
        let mut entries = self.entries.lock().unwrap();
        if entries
            .get(id)
            .is_some_and(|entry| entry.cancellation.is_cancelled())
        {
            return false;
        }
        entries.remove(id);
        true
    }

    pub(super) fn finish(&self, id: &str) {
        self.entries.lock().unwrap().remove(id);
    }

    pub(super) fn cancel_pending(&self) -> Vec<Event> {
        let entries = self.entries.lock().unwrap();
        let mut events = Vec::new();
        for (id, entry) in entries.iter() {
            if entry.cancellation.is_cancelled() {
                continue;
            }
            entry.cancellation.cancel();
            let msg = match entry.kind {
                CatalogSubmissionKind::ManualTurn => EventMsg::TurnAborted(TurnAbortedEvent {
                    turn_id: Some(id.clone()),
                    reason: TurnAbortReason::Interrupted,
                    started_at: None,
                    completed_at: Some(now_unix_timestamp_ms() / 1_000),
                    duration_ms: None,
                }),
                CatalogSubmissionKind::Rollback => EventMsg::Error(ErrorEvent {
                    message: "Thread rollback interrupted before model preparation completed."
                        .to_string(),
                    xedoc_error_info: Some(XedocErrorInfo::ThreadRollbackFailed),
                }),
                CatalogSubmissionKind::PendingWork
                | CatalogSubmissionKind::Mailbox
                | CatalogSubmissionKind::Control => continue,
            };
            events.push(Event {
                id: id.clone(),
                msg,
            });
        }
        events
    }

    pub(super) fn close(&self) {
        let mut entries = self.entries.lock().unwrap();
        self.accepting.store(false, Ordering::Release);
        for entry in entries.values() {
            entry.cancellation.cancel();
        }
        entries.clear();
    }
}

impl Session {
    pub(crate) fn claim_deferred_submission(&self, id: &str) -> bool {
        match &self.deferred_model_catalog {
            Some(catalog) => catalog.submissions.claim(id),
            None => true,
        }
    }
}
