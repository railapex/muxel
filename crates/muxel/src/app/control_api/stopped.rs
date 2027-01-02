//! A conversation can explain why it stopped. This is never workspace state.
use super::{
    Answer, App, Context, CtlResult, ErrorCode, HookRead, Instance, MuxelApp, Pin, SharedString,
    TerminalView, Uuid, Value, ctl, departing, is_codex_program, json, now_ms,
};
use crate::i18n::t;

pub(crate) struct Report {
    pub(super) pane: Uuid,
    session_id: String,
    launch: Uuid,
    binding: u64,
    keys: u64,
    work: u64,
    pub(crate) kind: ctl::StopKind,
    pub(crate) text: String,
    pub(crate) line: SharedString,
    pub(crate) at: i64,
    pub(crate) shown: bool,
}

impl Report {
    pub(crate) fn current(&self, inst: &Instance, view: &TerminalView) -> bool {
        let session = view.session();
        !view.exited()
            && session.id == self.launch
            && session.binding_revision() == self.binding
            && session.accepted_keys() == self.keys
            && view.work_revision() == self.work
            && inst
                .session_id
                .as_ref()
                .is_some_and(|id| id.eq_ignore_ascii_case(&self.session_id))
            && !(is_codex_program(inst.program.as_deref())
                && session.title_in_conversation(&self.session_id) == Some(false))
    }
}

impl MuxelApp {
    // Capture the input and work boundaries before the off-thread Claude read.
    pub(super) fn prepare_report(
        &self,
        agent: &str,
        session_id: String,
        kind: ctl::StopKind,
        text: &str,
        cx: &App,
    ) -> CtlResult<Answer> {
        let text = kind.check_text(text)?;
        let pane = self.control_resolve(agent)?;
        let view = self
            .terminal_view(pane)
            .ok_or("stopped needs a running agent")?
            .read(cx);
        let session = view.session();
        let word = match kind {
            ctl::StopKind::Question => t("question"),
            ctl::StopKind::Review => t("review"),
            ctl::StopKind::Waiting => t("waiting"),
            ctl::StopKind::Done => t("done"),
            ctl::StopKind::Clear => SharedString::default(),
        };
        Ok(Answer::Stopped(Report {
            pane,
            session_id,
            launch: session.id,
            binding: session.binding_revision(),
            keys: session.accepted_keys(),
            work: view.work_revision(),
            kind,
            text: text.into(),
            line: if text.is_empty() {
                word
            } else {
                format!("{word} · {text}").into()
            },
            at: now_ms(),
            shown: false,
        }))
    }

    pub(super) fn control_stopped(
        &mut self,
        report: Report,
        read: Option<HookRead>,
        cx: &mut Context<Self>,
    ) -> CtlResult<Value> {
        if !self.settings.control_enabled {
            return Err(ctl::creation_refusal(ErrorCode::ControlDisabled));
        }
        if self.pending_inputs.departing()
            || self.restart_in_progress()
            || self.confirm_quit
            || self.show_quit_confirm
            || self.workspace_busy.is_some()
        {
            return Err(departing());
        }
        let pane = report.pane;
        if let Some(error) = self.closing_control_error(pane) {
            return Err(error);
        }
        let pin = Pin {
            session_id: report.session_id.clone(),
            read: None,
        };
        self.check_pin(pane, &pin, read.as_ref(), cx)?;
        let inst = self.workspace.instance(pane).ok_or("the pane closed")?;
        if !self
            .terminal_view(pane)
            .is_some_and(|v| report.current(inst, v.read(cx)))
        {
            return Err("the pane changed while checking the conversation".into());
        }
        let kind = report.kind;
        if kind == ctl::StopKind::Clear {
            self.reports.remove(&pane);
        } else {
            self.reports.insert(pane, report);
        }
        self.record_sidebar(pane, now_ms(), cx, false);
        cx.notify();
        Ok(json!({"agent":ctl::short_id(pane),"kind":kind}))
    }
}
