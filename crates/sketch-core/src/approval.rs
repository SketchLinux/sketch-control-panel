//! Pending operator approval queue for `request_computer_use`.

use std::collections::HashMap;
use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::lease::{SessionCapabilities, SessionTargetMode};
use crate::types::{NestedWorkspaceInfo, NestedWorkspaceSpec};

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
    /// Target environment requested by the agent (`Host` or `Nested`). The operator can override this at approval time.
    #[serde(default)]
    pub preferred_target: SessionTargetMode,
    /// Optional parameters when approved as a nested `niri` workspace.
    #[serde(default)]
    pub nested_spec: NestedWorkspaceSpec,
    /// Nested workspace the requester already uses. A nested approval gives this
    /// workspace a new lease when it is still running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renew_session: Option<String>,
}

/// Parameters passed to [`ApprovalManager::enqueue`].
#[derive(Debug, Clone)]
pub struct EnqueueApproval {
    pub reason: String,
    pub duration_secs: Option<u64>,
    pub capabilities: SessionCapabilities,
    pub preferred_target: SessionTargetMode,
    pub nested_spec: NestedWorkspaceSpec,
    pub renew_session: Option<String>,
}

/// Resolution of an [`ApprovalRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum ApprovalDecision {
    Approved {
        #[serde(default)]
        target: SessionTargetMode,
        duration_secs: Option<u64>,
        capabilities: SessionCapabilities,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        nested_workspace: Option<Box<NestedWorkspaceInfo>>,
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

/// A request taken out of the queue. It can no longer expire or be resolved a
/// second time, and the requester still waits for [`ClaimedApproval::respond`].
pub struct ClaimedApproval {
    pub request: ApprovalRequest,
    responder: oneshot::Sender<ApprovalDecision>,
}

impl ClaimedApproval {
    /// Sends the decision to the requester. Returns `false` when the requester
    /// no longer waits for it.
    pub fn respond(self, decision: ApprovalDecision) -> bool {
        self.responder.send(decision).is_ok()
    }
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
        params: EnqueueApproval,
        timeout: Duration,
    ) -> (ApprovalRequest, oneshot::Receiver<ApprovalDecision>) {
        let id = Uuid::now_v7();
        let expires_at_ms = now_ms.saturating_add(timeout.as_millis().min(i64::MAX as u128) as i64);
        let request = ApprovalRequest {
            id,
            created_at_ms: now_ms,
            expires_at_ms,
            reason: params.reason,
            duration_secs: params.duration_secs,
            capabilities: params.capabilities,
            preferred_target: params.preferred_target,
            nested_spec: params.nested_spec,
            renew_session: params.renew_session,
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

    /// Takes `id` out of the queue, or the oldest pending request when `id` is
    /// `None`. Returns `None` when `id` is given and is not pending.
    pub fn claim(&mut self, id: Option<Uuid>) -> Option<ClaimedApproval> {
        let target_id = match id {
            Some(id) => id,
            None => self
                .entries
                .values()
                .min_by_key(|entry| (entry.request.created_at_ms, entry.request.id))
                .map(|entry| entry.request.id)?,
        };
        let entry = self.entries.remove(&target_id)?;
        Some(ClaimedApproval {
            request: entry.request,
            responder: entry.responder,
        })
    }

    /// Resolves `id`, or the oldest pending request when `id` is `None`.
    pub fn resolve(
        &mut self,
        id: Option<Uuid>,
        decision: ApprovalDecision,
    ) -> Option<ApprovalRequest> {
        let claimed = self.claim(id)?;
        let request = claimed.request.clone();
        claimed.respond(decision);
        Some(request)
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
