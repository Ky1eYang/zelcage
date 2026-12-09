//! In-memory session registry.
//!
//! `BTreeMap<SessionId, Arc<SessionEntry>>`: lookup O(log N); because session
//! ids are `UUIDv7` (time ordered), keyset pagination `id > cursor LIMIT n` is a
//! range scan of O(log N + n). Listing clones `Arc`s under the lock and
//! releases it before any serialisation or IO (`AGENTS.md` §2.2, §3.1).
//!
//! Lock order: `Registry` → `Session` → `Pane`. This module only takes the
//! registry lock and never awaits while holding it.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use protocol::{EgressPolicy, NetworkMode, SessionId};
use sandbox_runner::{AnchorClient, CgroupStats, ZellijCtl};
use serde::Serialize;
use tokio::sync::{Semaphore, mpsc, watch};

pub const MAX_PAGE: usize = 200;
const MAX_CONCURRENT_WAITS_PER_SESSION: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Starting,
    Running,
    Closing,
}

#[derive(Debug)]
pub enum SessionCmd {
    Close(tokio::sync::oneshot::Sender<Result<(), String>>),
    UpdateEgress {
        policy: EgressPolicy,
        reply: tokio::sync::oneshot::Sender<Result<(), String>>,
    },
}

/// Live handles for a running session (lock-free access to stats/state/anchor).
#[derive(Debug)]
pub struct SessionRuntime {
    pub ctl: ZellijCtl,
    pub anchor: Arc<AnchorClient>,
    pub state_rx: watch::Receiver<SessionState>,
    pub stats_rx: watch::Receiver<Option<CgroupStats>>,
    pub egress_rx: watch::Receiver<Option<EgressPolicy>>,
    pub wait_permits: Arc<Semaphore>,
    pub cmd_tx: mpsc::Sender<SessionCmd>,
}

/// Registry entry; mutable per-session state lives in the session actor and is
/// broadcast through lock-free `watch` channels.
#[derive(Debug)]
pub struct SessionEntry {
    pub session_id: SessionId,
    pub name: Option<String>,
    pub workspace: String,
    pub initial_cols: u16,
    pub initial_rows: u16,
    pub network_mode: NetworkMode,
    pub created_at_ms: u64,
    pub state: RwLock<SessionState>,
    pub runtime: Option<Arc<SessionRuntime>>,
}

/// JSON summary returned by `/api/sessions`.
#[derive(Debug, Clone, Serialize)]
pub struct SessionSummary {
    pub session_id: SessionId,
    pub name: Option<String>,
    pub workspace: String,
    pub initial_cols: u16,
    pub initial_rows: u16,
    pub network_mode: NetworkMode,
    pub created_at_ms: u64,
    pub state: SessionState,
    pub stats: Option<CgroupStats>,
}

impl SessionEntry {
    pub fn current_state(&self) -> SessionState {
        if let Some(rt) = &self.runtime {
            return *rt.state_rx.borrow();
        }
        self.state.read().map_or(SessionState::Closing, |s| *s)
    }

    pub fn current_egress_policy(&self) -> Option<EgressPolicy> {
        self.runtime
            .as_ref()
            .and_then(|rt| rt.egress_rx.borrow().clone())
    }

    pub fn summary(&self) -> SessionSummary {
        SessionSummary {
            session_id: self.session_id.clone(),
            name: self.name.clone(),
            workspace: self.workspace.clone(),
            initial_cols: self.initial_cols,
            initial_rows: self.initial_rows,
            network_mode: self.network_mode,
            created_at_ms: self.created_at_ms,
            state: self.current_state(),
            stats: self.runtime.as_ref().and_then(|rt| *rt.stats_rx.borrow()),
        }
    }

    pub fn new_wait_semaphore() -> Arc<Semaphore> {
        Arc::new(Semaphore::new(MAX_CONCURRENT_WAITS_PER_SESSION))
    }
}

#[derive(Debug, Default)]
pub struct Registry {
    inner: RwLock<BTreeMap<SessionId, Arc<SessionEntry>>>,
}

#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    #[error("session already exists")]
    Duplicate,
    #[error("registry lock poisoned")]
    Poisoned,
}

impl Registry {
    pub fn insert(&self, entry: SessionEntry) -> Result<Arc<SessionEntry>, RegistryError> {
        let entry = Arc::new(entry);
        let mut map = self.inner.write().map_err(|_| RegistryError::Poisoned)?;
        if map.contains_key(&entry.session_id) {
            return Err(RegistryError::Duplicate);
        }
        map.insert(entry.session_id.clone(), Arc::clone(&entry));
        Ok(entry)
    }

    /// O(log N).
    pub fn get(&self, id: &SessionId) -> Option<Arc<SessionEntry>> {
        self.inner.read().ok()?.get(id).cloned()
    }

    /// O(log N).
    pub fn remove(&self, id: &SessionId) -> Option<Arc<SessionEntry>> {
        self.inner.write().ok()?.remove(id)
    }

    pub fn len(&self) -> usize {
        self.inner.read().map_or(0, |m| m.len())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Keyset page: entries with id strictly greater than `after`, at most
    /// `limit` (clamped to [`MAX_PAGE`]). O(log N + limit).
    pub fn page(&self, after: Option<&SessionId>, limit: usize) -> Vec<Arc<SessionEntry>> {
        use std::ops::Bound;
        let limit = limit.clamp(1, MAX_PAGE);
        let Ok(map) = self.inner.read() else {
            return Vec::new();
        };
        let lower = after.map_or(Bound::Unbounded, Bound::Excluded);
        map.range((lower, Bound::Unbounded))
            .take(limit)
            .map(|(_, v)| Arc::clone(v))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(n: u32) -> SessionEntry {
        SessionEntry {
            session_id: SessionId::parse(&format!("{n:032x}")).unwrap(),
            name: None,
            workspace: "/tmp".into(),
            initial_cols: 120,
            initial_rows: 40,
            network_mode: NetworkMode::Host,
            created_at_ms: 0,
            state: RwLock::new(SessionState::Running),
            runtime: None,
        }
    }

    #[test]
    fn keyset_pagination() {
        let r = Registry::default();
        for i in 0..25 {
            r.insert(entry(i)).unwrap();
        }
        let p1 = r.page(None, 10);
        assert_eq!(p1.len(), 10);
        let p2 = r.page(Some(&p1[9].session_id), 10);
        assert_eq!(p2[0].session_id, entry(10).session_id);
        let p3 = r.page(Some(&p2[9].session_id), 10);
        assert_eq!(p3.len(), 5);
        assert!(r.insert(entry(3)).is_err());
    }
}
