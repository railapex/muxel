//! Why panes show an error in place of their terminal, and what Restart does there.

use std::collections::{HashMap, HashSet};
use std::ops::Deref;
use uuid::Uuid;

/// The error of each pane whose launch failed without a terminal. Runtime-only,
/// cleared on success / teardown.
#[derive(Default)]
pub(super) struct FailedLaunches {
    errors: HashMap<Uuid, String>,
    /// Only these panes would otherwise have installed a local fallback shell.
    ssh_clients: HashSet<Uuid>,
    /// The panes whose Restart failed or was held up, perhaps before their session
    /// ended.
    restarts: HashSet<Uuid>,
}

impl FailedLaunches {
    pub(super) fn insert(&mut self, pane: Uuid, error: String) {
        self.ssh_clients.remove(&pane);
        self.restarts.remove(&pane);
        self.errors.insert(pane, error);
    }

    pub(super) fn mark_ssh_client(&mut self, pane: Uuid) {
        self.ssh_clients.insert(pane);
    }

    pub(super) fn ssh_client_failed(&self, pane: &Uuid) -> bool {
        self.ssh_clients.contains(pane)
    }

    pub(super) fn failed_ssh_clients(&self) -> impl Iterator<Item = &Uuid> {
        self.ssh_clients.iter()
    }

    pub(super) fn insert_restart(&mut self, pane: Uuid, error: String) {
        self.ssh_clients.remove(&pane);
        self.errors.insert(pane, error);
        self.restarts.insert(pane);
    }

    /// The next Restart in `pane` ends its session, whatever terminal is there by then.
    pub(super) fn owe_restart(&mut self, pane: Uuid) {
        self.restarts.insert(pane);
    }

    pub(super) fn remove(&mut self, pane: &Uuid) {
        self.ssh_clients.remove(pane);
        self.errors.remove(pane);
        self.restarts.remove(pane);
    }

    pub(super) fn clear(&mut self) {
        self.ssh_clients.clear();
        self.errors.clear();
        self.restarts.clear();
    }

    /// Whether a Restart in `pane` was cut short, so that the next one still has to
    /// end its session.
    pub(super) fn restart_owed(&self, pane: &Uuid) -> bool {
        self.restarts.contains(pane)
    }
}

impl Deref for FailedLaunches {
    type Target = HashMap<Uuid, String>;

    fn deref(&self) -> &Self::Target {
        &self.errors
    }
}
