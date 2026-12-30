//! Resolve all names before probing tmux, then admit the batch in one UI update.

use super::*;
use crate::app::recoverable_close::AcceptedClose;
use muxel_core::recoverable_close::{CloseDecision, close_refusal, decide};

pub(in crate::app) struct CloseRequest {
    panes: Vec<(String, Uuid)>,
    force: bool,
    caller: Option<Uuid>,
}

fn refusal(agent: String, uuid: Option<Uuid>, error: ctl::Error) -> ctl::Refusal {
    ctl::Refusal {
        agent,
        uuid,
        code: error.code,
        reason: error.reason,
        error: error.message,
    }
}

fn close_refused(refused: Vec<ctl::Refusal>) -> ctl::Error {
    let reasons: Vec<_> = refused.iter().map(|r| r.error.as_str()).collect();
    let error = ctl::Error::from(format!("nothing was closed: {}", reasons.join("; ")));
    ctl::Error {
        code: refused[0].code,
        reason: refused[0].reason.clone(),
        refused,
        ..error
    }
}

impl MuxelApp {
    pub(super) fn control_close_request(
        &mut self,
        agents: Vec<String>,
        force: bool,
        caller: Option<Uuid>,
        cx: &App,
    ) -> Answer {
        if agents.is_empty() {
            return Answer::Now(Err("`close` needs at least one AGENT".into()));
        }
        let pending = self.pending_close_panes();
        let resolve = self.control_resolver();
        let mut seen = HashSet::new();
        let mut panes = Vec::new();
        let mut refused = Vec::new();
        for agent in agents {
            let iid = match resolve(&agent) {
                Ok(id) if seen.insert(id) => id,
                Ok(_) => continue,
                Err(error) => {
                    refused.push(refusal(agent, None, error));
                    continue;
                }
            };
            match self.control_closable(&agent, iid, &pending, cx) {
                Ok(()) => panes.push((agent, iid)),
                Err(error) => refused.push(refusal(agent, Some(iid), error)),
            }
        }
        if !refused.is_empty() {
            return Answer::Now(Err(close_refused(refused)));
        }
        Answer::Close(CloseRequest {
            panes,
            force,
            caller,
        })
    }

    /// A desktop or web question belongs to the person who started the close.
    fn pending_close_panes(&mut self) -> HashSet<Uuid> {
        let mut pending: HashSet<_> = self.close_requests.keys().copied().collect();
        for question in self.confirm.iter_mut().chain(self.web.questions()) {
            match &question.action {
                ConfirmAction::CloseBatch(ids)
                | ConfirmAction::SaveEditorBeforeClose { rest: ids, .. } => pending.extend(ids),
                _ => {}
            }
        }
        for choice in &self.pending_worktree_dispose {
            pending.extend(&choice.close_after);
            pending.extend(&choice.close_rest);
        }
        pending
    }

    fn control_closable(
        &self,
        agent: &str,
        iid: Uuid,
        pending: &HashSet<Uuid>,
        cx: &App,
    ) -> CtlResult<()> {
        if !self.settings.control_enabled {
            return Err(ctl::creation_refusal(ErrorCode::ControlDisabled));
        }
        if self.pending_inputs.departing() {
            return Err(departing());
        }
        if let Some(error) = self.closing_control_error(iid) {
            return Err(error);
        }
        if pending.contains(&iid) {
            return Err(
                ctl::Error::new(ErrorCode::Closing, "a close is waiting in muxel")
                    .with_reason("requested"),
            );
        }
        let inst = self.workspace.instance(iid).ok_or_else(just_closed)?;
        if matches!(agent.trim(), "focused" | "active" | ".")
            && (self.active_instance != Some(iid) || !self.on_screen(iid))
        {
            return Err(
                "the focused pane is out of sight or changed, name the pane explicitly".into(),
            );
        }
        match inst.kind {
            InstanceKind::Browser => {
                if self
                    .pending_browser_redock
                    .iter()
                    .any(|(id, ..)| *id == iid)
                {
                    return Err(ctl::Error::new(
                        ErrorCode::Busy,
                        "this page is moving between windows",
                    ));
                }
                return Ok(());
            }
            InstanceKind::Editor => {
                if self.has_unsaved_text(iid, cx) {
                    return Err(ctl::Error::new(
                        ErrorCode::Busy,
                        format!(
                            "'{}' has unsaved text, save it in muxel first",
                            inst.display_name()
                        ),
                    )
                    .with_reason("unsaved_text"));
                }
                return Ok(());
            }
            InstanceKind::Diff => return Err("only the user can close a diff".into()),
            InstanceKind::Terminal => {}
        }
        let fallback = self
            .terminal_view(iid)
            .is_some_and(|view| view.read(cx).launch_error().is_some());
        control_program_writable(inst, self.settings.control_allow_shells, fallback)
    }

    pub(super) fn control_close(
        &mut self,
        request: CloseRequest,
        reply: std::sync::mpsc::Sender<ctl::Response>,
        cx: &mut Context<Self>,
    ) {
        let ids: Vec<_> = request.panes.iter().map(|&(_, iid)| iid).collect();
        let probe = self.close_client_probe(&ids, cx);
        let workspace = self.current_workspace;
        cx.spawn(async move |this, cx| {
            let counts = match probe {
                Some(probe) => probe.await,
                None => Vec::new(),
            };
            let result = this
                .update(cx, |app, cx| {
                    if app.current_workspace != workspace {
                        return Err("the workspace changed before the panes closed".into());
                    }
                    app.close_client_counts.extend(counts);
                    app.finish_control_close(request, cx)
                })
                .unwrap_or_else(|_| Err("muxel is shutting down".into()));
            let _ = reply.send(match result {
                Ok(value) => ctl::Response::ok(value),
                Err(error) => ctl::Response::err(error),
            });
        })
        .detach();
    }

    fn control_close_step(
        &self,
        iid: Uuid,
        force: bool,
        check: &muxel_terminal::ShellCloseCheck,
        cx: &App,
    ) -> CtlResult<AcceptedClose> {
        let kind = self.workspace.instance(iid).ok_or_else(just_closed)?.kind;
        if kind == InstanceKind::Editor {
            return Ok(AcceptedClose::Now);
        }
        let facts = self.close_facts_in(iid, cx, check);
        if kind == InstanceKind::Browser {
            return Ok(AcceptedClose::Hold {
                forced: false,
                facts,
            });
        }
        if let Some((code, reason)) = close_refusal(facts) {
            if !force {
                let name = self
                    .workspace
                    .instance(iid)
                    .ok_or_else(just_closed)?
                    .display_name();
                let why = match (code, reason) {
                    (ErrorCode::Working, _) => "is working",
                    (ErrorCode::Blocked, _) => "is waiting on a question",
                    (ErrorCode::Starting, _) => "is starting",
                    (_, Some("settling")) => "is still settling",
                    (_, Some("awaiting_reply")) => "was just sent a prompt",
                    (_, Some("another_client")) => "may have another tmux client attached",
                    (_, Some("session_may_outlive")) => "may still be running in tmux",
                    _ => "may still be busy",
                };
                let mut error = ctl::Error::new(
                    code,
                    format!("'{name}' {why}, pass --force to close it anyway"),
                );
                error.reason = reason.map(str::to_owned);
                return Err(error);
            }
            return Ok(AcceptedClose::Hold {
                forced: true,
                facts,
            });
        }
        Ok(match decide(facts, true) {
            CloseDecision::Immediate => AcceptedClose::Now,
            CloseDecision::Hold { forced } => AcceptedClose::Hold { forced, facts },
            CloseDecision::Ask => unreachable!("a pane that asks has a refusal"),
        })
    }

    fn finish_control_close(
        &mut self,
        request: CloseRequest,
        cx: &mut Context<Self>,
    ) -> CtlResult<Value> {
        let mut steps = Vec::new();
        let mut refused = Vec::new();
        let pending = self.pending_close_panes();
        let check = muxel_terminal::ShellCloseCheck::default();
        for (agent, iid) in request.panes {
            // Keep the original identities. Permissions and work can both
            // change while a remote host is answering.
            let step = self
                .control_closable(&agent, iid, &pending, cx)
                .and_then(|()| self.control_close_step(iid, request.force, &check, cx));
            match step {
                Ok(step) => steps.push((iid, step)),
                Err(error) => refused.push(refusal(agent, Some(iid), error)),
            }
        }
        if !refused.is_empty() {
            return Err(close_refused(refused));
        }
        let caller = request
            .caller
            .and_then(|id| self.workspace.instance(id))
            .map_or("muxel ctl", Instance::display_name)
            .to_owned();
        self.record_control_close(&caller, &steps);
        let ids = self.accept_control_close(steps, caller, cx);
        let until = ids.iter().find_map(|id| self.closing_until(*id));
        let panes: Vec<_> = ids.into_iter().map(|iid| {
            json!({"agent": ctl::short_id(iid), "uuid": iid, "undo_until": self.closing_until(iid)})
        }).collect();
        Ok(json!({"closed":true,"undo_until":until,"panes":panes}))
    }

    fn record_control_close(&mut self, caller: &str, steps: &[(Uuid, AcceptedClose)]) {
        let mut names = Vec::new();
        let mut forced = Vec::new();
        for &(iid, step) in steps {
            let name = self.workspace.instance(iid).unwrap().display_name();
            names.push(name);
            let how = match step {
                AcceptedClose::Now => "now",
                AcceptedClose::Hold { forced: true, .. } => {
                    forced.push(name);
                    "forced"
                }
                AcceptedClose::Hold { .. } => "held",
                AcceptedClose::Stays => unreachable!("all panes admitted"),
            };
            muxel_store::append_event_log(&format!(
                "ctl-close: {caller} closed {name} [{iid}] {how}"
            ));
        }
        let title = tf(
            "{caller} closed {names}",
            &[("caller", caller), ("names", &names.join(", "))],
        );
        let subtitle = if forced.is_empty() {
            t("closed through muxel ctl").to_string()
        } else {
            tf(
                "closed through muxel ctl, forced: {names}",
                &[("names", &forced.join(", "))],
            )
        };
        self.add_event(NotifKind::Success, title, subtitle);
    }
}
