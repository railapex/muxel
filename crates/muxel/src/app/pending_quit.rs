use super::control_api::ControlTurn;
use super::pending_input::PendingKind;
use super::{ConfirmAction, MuxelApp, PopOut, popout_terminal_views};
use crate::i18n::{t, tf};
use gpui::{App, Context, SharedString, Window};
use muxel_terminal::TerminalSession;
use std::collections::HashSet;
use std::sync::Arc;
use uuid::Uuid;

/// The workspace somebody chose in the picker.
#[derive(Clone)]
pub(super) enum NextWorkspace {
    Listed(Uuid),
    /// Not made yet, only named.
    New(String),
}

impl MuxelApp {
    pub(super) fn live_sessions(
        &self,
        cx: &App,
    ) -> impl Iterator<Item = (Uuid, Arc<TerminalSession>)> {
        let popped = popout_terminal_views(&self.terminals, &self.popouts, PopOut::terminal_view)
            .map(|(iid, _, view)| (iid, view));
        self.terminals
            .iter()
            .chain(popped)
            .map(|(iid, view)| (*iid, view.read(cx).session().clone()))
    }

    /// The editors with unsaved text, or only those of project `of`, each as its project's
    /// name and its own. A pane that is closing was already asked about.
    pub(super) fn unsaved_editors(
        &self,
        of: Option<Uuid>,
        cx: &App,
    ) -> Vec<(SharedString, SharedString)> {
        // On its way between two windows, an editor is only its text.
        let rebuilt = self
            .pending_editor_rebuild
            .iter()
            .map(|(id, text)| (id, text));
        let redocked = self
            .pending_editor_redock
            .iter()
            .map(|(id, text, _)| (id, text));
        let moving: HashSet<Uuid> = rebuilt
            .chain(redocked)
            .filter(|(_, text)| text.dirty)
            .map(|(id, _)| *id)
            .collect();
        let unsaved = |id: Uuid| {
            moving.contains(&id)
                || self
                    .close_editor(id)
                    .is_some_and(|editor| editor.read(cx).is_dirty(cx))
        };
        self.workspace
            .instances
            .iter()
            .filter(|pane| of.is_none_or(|project| pane.project_id == project))
            .filter(|pane| !self.is_closing(pane.id) && unsaved(pane.id))
            .map(|pane| {
                let project = self.workspace.project(pane.project_id);
                let project = project.map(|project| SharedString::from(&project.name));
                let name = SharedString::from(pane.display_name());
                (project.unwrap_or_default(), name)
            })
            .collect()
    }

    /// Go to the workspace chosen in the picker. The editors here are dropped then, so
    /// ask first if one has unsaved text.
    pub(super) fn choose_workspace(
        &mut self,
        next: NextWorkspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let stays = matches!(next, NextWorkspace::Listed(id) if self.current_workspace == Some(id));
        let unsaved = self.unsaved_editors(None, cx);
        if stays || unsaved.is_empty() {
            self.go_to_workspace(next, window, cx);
            return;
        }
        self.request_confirm_with_details(
            t("Switch workspace"),
            t("Unsaved changes will be lost."),
            t("Switch"),
            unsaved,
            ConfirmAction::SwitchWorkspace(next),
            cx,
        );
    }

    /// Ask before project `pid` is removed. Its editors go with it, so name those with
    /// unsaved text.
    pub(super) fn ask_remove_project(
        &mut self,
        pid: Uuid,
        title: SharedString,
        remove: SharedString,
        cx: &mut Context<Self>,
    ) {
        let unsaved = self.unsaved_editors(Some(pid), cx);
        let mut message = t("The project and its panes will be removed.");
        if !unsaved.is_empty() {
            message = format!("{message} {}", t("Unsaved changes will be lost.")).into();
        }
        let action = ConfirmAction::DeleteProject(pid);
        self.request_confirm_with_details(title, message, remove, unsaved, action, cx);
    }

    pub(super) fn go_to_workspace(
        &mut self,
        next: NextWorkspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match next {
            NextWorkspace::Listed(id) => self.enter_workspace(id, window, cx),
            NextWorkspace::New(name) => {
                self.workspace_name_input
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.create_workspace(name, window, cx);
            }
        }
    }

    pub(super) fn quit_pending_input_rows(&self, cx: &App) -> Vec<String> {
        self.pending_input_rows(cx, true)
    }

    pub(super) fn pending_restart_cancel_rows(&self, cx: &App) -> Vec<String> {
        self.pending_input_rows(cx, false)
    }

    fn pending_input_rows(&self, cx: &App, for_confirmation: bool) -> Vec<String> {
        let mut rows: Vec<_> = self
            .pending_inputs
            .pending()
            .into_iter()
            .map(|entry| {
                let operation = match entry.kind {
                    PendingKind::CtlSend => t("ctl send"),
                    PendingKind::CtlKeys => t("ctl keys or answer"),
                    PendingKind::AutoContinue => t("Auto-continue"),
                    PendingKind::WorkflowFix(_) => t("Workflow fix prompt"),
                    PendingKind::Dictation => t("Dictation"),
                    PendingKind::Upload => t("Upload paste"),
                    PendingKind::WakeSweep => t("Wake sweep"),
                };
                self.pending_input_row(&operation, entry.pane)
            })
            .collect();
        let mut terminal_rows = Vec::new();
        for (iid, session) in self.live_sessions(cx) {
            // Quitting also ends a launch task its agent hasn't begun. A pane
            // that is closing has already given its task up.
            let with_the_agent = for_confirmation
                && !self.is_closing(iid)
                && self
                    .control_turns
                    .get(&iid)
                    .is_some_and(ControlTurn::with_the_agent);
            if with_the_agent || session.pending_startup_input() {
                terminal_rows.push(self.pending_input_row(&t("Startup prompt"), Some(iid)));
            }
            if for_confirmation {
                for _ in 0..session.untracked_tmux_input_count() {
                    terminal_rows.push(self.pending_input_row(&t("Queued tmux input"), Some(iid)));
                }
            }
        }
        // For an abandoned Restart, these rows come from the actual interruption.
        if for_confirmation {
            for (&iid, ticket) in &self.terminal_launching {
                if ticket.has_pending_startup() {
                    terminal_rows.push(self.pending_input_row(&t("Startup prompt"), Some(iid)));
                }
            }
        }
        terminal_rows.sort_unstable();
        rows.extend(terminal_rows);
        rows
    }

    fn pending_input_row(&self, operation: &str, pane: Option<Uuid>) -> String {
        if let Some(instance) = pane.and_then(|iid| self.workspace.instance(iid)) {
            let name = instance.display_name();
            tf(
                "{operation}: {pane}",
                &[("operation", operation), ("pane", name)],
            )
        } else {
            operation.to_owned()
        }
    }

    pub(super) fn interrupt_pending_input(&mut self, cx: &mut Context<Self>) -> Vec<String> {
        let interrupted = self.pending_inputs.depart();
        if let Some(engine) = &mut self.workflow_engine {
            let now = super::unix_now();
            for entry in interrupted {
                if let PendingKind::WorkflowFix(ticket) = entry.kind {
                    engine.note_cancelled_fix(ticket, now);
                }
            }
        }
        let mut cancelled = Vec::new();
        for (&iid, ticket) in &mut self.terminal_launching {
            if ticket.interrupt_startup() {
                cancelled.push(iid);
            }
        }
        let mut cancelled_rows: Vec<_> = cancelled
            .into_iter()
            .map(|iid| self.pending_input_row(&t("Startup prompt"), Some(iid)))
            .collect();
        for (pane, session) in self.live_sessions(cx) {
            for _ in 0..session.interrupt_pending_input() {
                cancelled_rows.push(self.pending_input_row(&t("Queued tmux input"), Some(pane)));
            }
        }
        // Dropping it turns the microphone off.
        self.stt_recording = None;
        self.stt_state = super::SttState::Idle;
        self.stt_hold = false;
        cancelled_rows.sort_unstable();
        cancelled_rows
    }
}
