//! Ring buffer of recent MCP tool calls and permission checks.

use std::collections::VecDeque;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Maximum number of audit entries retained in memory.
pub const AUDIT_CAPACITY: usize = 100;

/// Outcome badge for an audited action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AuditOutcome {
    Allowed,
    Paused,
    Denied,
    BlockedGeometry,
    Error,
}

/// One audited tool invocation or operator event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AuditEntry {
    pub seq: u64,
    pub timestamp_ms: i64,
    pub timestamp_iso: String,
    pub tool: String,
    pub summary: String,
    pub outcome: AuditOutcome,
}

/// Bounded ring buffer of [`AuditEntry`] records, newest first when listed.
#[derive(Debug, Clone)]
pub struct AuditLog {
    capacity: usize,
    next_seq: u64,
    entries: VecDeque<AuditEntry>,
}

impl Default for AuditLog {
    fn default() -> Self {
        Self::new(AUDIT_CAPACITY)
    }
}

impl AuditLog {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            next_seq: 1,
            entries: VecDeque::with_capacity(capacity.max(1)),
        }
    }

    pub fn record(
        &mut self,
        tool: impl Into<String>,
        summary: impl Into<String>,
        outcome: AuditOutcome,
    ) -> AuditEntry {
        let entry = AuditEntry {
            seq: self.next_seq,
            timestamp_ms: crate::now_ms(),
            timestamp_iso: crate::now_iso(),
            tool: tool.into(),
            summary: summary.into(),
            outcome,
        };
        self.next_seq += 1;
        if self.entries.len() >= self.capacity {
            self.entries.pop_back();
        }
        self.entries.push_front(entry.clone());
        entry
    }

    pub fn entries(&self) -> Vec<AuditEntry> {
        self.entries.iter().cloned().collect()
    }
}
