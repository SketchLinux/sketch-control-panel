//! Pending operator approval queue for `request_computer_use`.

use std::collections::HashMap;
use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::lease::SessionCapabilities;

/// Default seconds before an unanswered approval prompt expires.
pub const DEFAULT_APPROVAL_TIMEOUT_SECS: u64 = 120;

/// Pending request shown in the Control Center and floating bar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ApprovalRequest {
    #[schemars(with = "String")]
    pub id: Uuid,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
    pub reason: String,
    /// Requested lease duration in seconds; `None` means unlimited.
    pub duration_secs: Option<u64>,
    pub capabilities: SessionCapabilities,
}

/// Resolution of an [`ApprovalRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum ApprovalDecision {
    Approved {
        duration_secs: Option<u64>,
        capabilities: SessionCapabilities,
    },
    Denied {
        note: Option<String>,
    },
    TimedOut,
}

struct PendingEntry {
    request: ApprovalRequest,
    responder: oneshot::Sender<ApprovalDecision>,
}

/// Tracks in-flight approval requests and wakes waiting MCP callers.
#[derive(Default)]
pub struct ApprovalManager {
    entries: HashMap<Uuid, PendingEntry>,
}

impl ApprovalManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn enqueue(
        &mut self,
        now_ms: i64,
        reason: String,
        duration_secs: Option<u64>,
        capabilities: SessionCapabilities,
        timeout: Duration,
    ) -> (ApprovalRequest, oneshot::Receiver<ApprovalDecision>) {
        let id = Uuid::now_v7();
        let expires_at_ms = now_ms.saturating_add(timeout.as_millis().min(i64::MAX as u128) as i64);
        let request = ApprovalRequest {
            id,
            created_at_ms: now_ms,
            expires_at_ms,
            reason,
            duration_secs,
            capabilities,
        };
        let (tx, rx) = oneshot::channel();
        self.entries.insert(
            id,
            PendingEntry {
                request: request.clone(),
                responder: tx,
            },
        );
        (request, rx)
    }

    /// Resolves `id`, or the oldest pending request when `id` is `None`.
    pub fn resolve(
        &mut self,
        id: Option<Uuid>,
        decision: ApprovalDecision,
    ) -> Option<ApprovalRequest> {
        let target_id = match id {
            Some(id) => id,
            None => self
                .entries
                .values()
                .min_by_key(|entry| (entry.request.created_at_ms, entry.request.id))
                .map(|entry| entry.request.id)?,
        };
        let entry = self.entries.remove(&target_id)?;
        let _ = entry.responder.send(decision);
        Some(entry.request)
    }

    pub fn remove(&mut self, id: Uuid) -> Option<ApprovalRequest> {
        self.entries.remove(&id).map(|e| e.request)
    }

    pub fn expire(&mut self, now_ms: i64) -> Vec<ApprovalRequest> {
        let expired_ids: Vec<Uuid> = self
            .entries
            .iter()
            .filter_map(|(id, entry)| (now_ms >= entry.request.expires_at_ms).then_some(*id))
            .collect();
        let mut expired = Vec::with_capacity(expired_ids.len());
        for id in expired_ids {
            if let Some(entry) = self.entries.remove(&id) {
                let _ = entry.responder.send(ApprovalDecision::TimedOut);
                expired.push(entry.request);
            }
        }
        expired
    }

    pub fn list(&self) -> Vec<ApprovalRequest> {
        let mut list: Vec<ApprovalRequest> =
            self.entries.values().map(|e| e.request.clone()).collect();
        list.sort_by_key(|r| (r.created_at_ms, r.id));
        list
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}
