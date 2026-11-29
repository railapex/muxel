//! Gather the facts needed to close a terminal pane.

use super::{Instance, InstanceKind, MuxelApp, Project, TerminalView, activity_state};
use muxel_core::control::AgentState;
use muxel_core::pane_work::{PaneFacts, Report, close_reading, is_direct_job};
use muxel_core::recoverable_close::CloseEvidence;
use muxel_terminal::{ShellCloseCheck, TerminalStatusCoverage, TerminalStatusReason};

pub(super) struct CloseWork {
    pub(super) status: AgentState,
    pub(super) evidence: CloseEvidence,
    pub(super) attributable: bool,
    pub(super) shell_marks: u64,
}

fn report_source(reason: TerminalStatusReason) -> CloseEvidence {
    match reason {
        TerminalStatusReason::ProgramStatus(_) => CloseEvidence::Program,
        TerminalStatusReason::ProgramStatusError => CloseEvidence::ProviderError,
        TerminalStatusReason::ProviderHook => CloseEvidence::Hook,
        TerminalStatusReason::ProviderTitle => CloseEvidence::Title,
        TerminalStatusReason::ProviderScreen => CloseEvidence::Screen,
        TerminalStatusReason::BackgroundWork => CloseEvidence::Background,
        TerminalStatusReason::BlockedMarker | TerminalStatusReason::WorkingMarker => {
            CloseEvidence::Marker
        }
        TerminalStatusReason::Bell => CloseEvidence::Bell,
        TerminalStatusReason::RecentOutput => CloseEvidence::Output,
        TerminalStatusReason::ProcessExit | TerminalStatusReason::Quiet => CloseEvidence::Quiet,
    }
}

impl MuxelApp {
    pub(super) fn close_work(
        &self,
        instance: Option<&Instance>,
        view: Option<&TerminalView>,
        shell_check: &ShellCloseCheck,
    ) -> CloseWork {
        let facts = self.close_pane_facts(instance, view, shell_check);
        let (status, evidence, attributable) = close_reading(&facts);
        CloseWork {
            status,
            evidence,
            attributable,
            shell_marks: match facts {
                PaneFacts::Shell(shell) => shell.reading.marks,
                _ => 0,
            },
        }
    }

    fn close_pane_facts(
        &self,
        instance: Option<&Instance>,
        view: Option<&TerminalView>,
        shell_check: &ShellCloseCheck,
    ) -> PaneFacts {
        let Some(instance) = instance.filter(|instance| instance.kind == InstanceKind::Terminal)
        else {
            return PaneFacts::NotRunning;
        };
        let id = instance.id;
        if self.failed_launches.contains_key(&id) {
            return PaneFacts::Failed;
        }
        let Some(view) = view else {
            return if self.terminal_launching.contains_key(&id) {
                PaneFacts::Starting
            } else {
                PaneFacts::NotRunning
            };
        };
        if self.reconnecting.contains_key(&id) {
            return PaneFacts::Starting;
        }
        if view.exited() {
            return PaneFacts::Exited;
        }

        let program = instance.program.as_deref();
        let session = view.session();
        let runtime = view.runtime_snapshot();
        if muxel_core::is_known_agent_program(program)
            || runtime.coverage != TerminalStatusCoverage::ActivityOnly
        {
            return PaneFacts::Agent(Report {
                level: activity_state(runtime.status),
                source: report_source(runtime.reason),
                attributable: runtime.is_attributable_to(session.binding_revision()),
                background: runtime.background.is_some(),
                booting: super::unprompted_report_working(
                    &runtime,
                    session.has_submitted_turn(),
                    self.in_startup_window(id),
                ),
                restoring: self.restoring_activity.contains(&id),
            });
        }
        let via_client = !instance.literal_argv
            && (instance.tmux_session.is_some()
                || self
                    .workspace
                    .project(instance.project_id)
                    .is_some_and(Project::is_remote));
        if !via_client && is_direct_job(program, &instance.args) {
            return PaneFacts::Job;
        }
        // A client or explicit program can own the foreground while work runs elsewhere.
        let prompt_by_foreground = cfg!(unix) && program.is_none() && !via_client;
        PaneFacts::Shell(session.shell_close_facts(shell_check, prompt_by_foreground))
    }
}
