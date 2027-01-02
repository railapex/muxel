//! Resolve all names before probing tmux, then admit the batch in one UI update.

use super::*;
use crate::app::recoverable_close::AcceptedClose;
use muxel_core::recoverable_close::{CloseDecision, close_refusal, decide};

pub(in crate::app) struct CloseRequest {
    panes: Vec<Result<(String, Uuid), ctl::Refusal>>,
    focused: Option<Uuid>,
    force: bool,
    keep_opened: bool,
    web: bool,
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

/// A click in a webview moves the native keyboard before the next tick
/// updates GPUI's pane focus. Only trust GPUI while it owns the keyboard.
#[cfg(any(target_os = "windows", target_os = "macos"))]
fn window_has_keyboard(window: &Window) -> bool {
    use wry::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return false;
    };
    match handle.as_raw() {
        #[cfg(target_os = "windows")]
        RawWindowHandle::Win32(host) => {
            use windows_webview::Win32::UI::Input::KeyboardAndMouse::GetFocus;
            // SAFETY: read the input queue on the window's UI thread.
            unsafe { GetFocus().0 as isize == host.hwnd.get() }
        }
        #[cfg(target_os = "macos")]
        RawWindowHandle::AppKit(host) => {
            use objc2::{msg_send, runtime::AnyObject};
            let view = host.ns_view.as_ptr().cast::<AnyObject>();
            // SAFETY: GPUI supplies its live NSView on the main thread.
            // Both selectors return borrowed objects used only for this check.
            unsafe {
                let owner: *mut AnyObject = msg_send![view, window];
                if owner.is_null() {
                    return false;
                }
                let responder: *mut AnyObject = msg_send![owner, firstResponder];
                responder == view
            }
        }
        _ => false,
    }
}

impl MuxelApp {
    /// The toolbar target can belong to a different window. An overlay or a
    /// window that has lost focus leaves no safe default for a destructive act.
    fn close_keyboard_pane(&self, cx: &mut App) -> Option<Uuid> {
        let front = cx.active_window()?;
        front
            .update(cx, |_, window, cx| {
                if !window.is_window_active() || self.open_over_panes(window) {
                    return None;
                }
                // GPUI test windows have neither native handles nor webviews.
                #[cfg(any(target_os = "windows", target_os = "macos"))]
                if !cfg!(test) && !window_has_keyboard(window) {
                    return None;
                }
                if let Some((&iid, popout)) =
                    self.popouts.iter().find(|(_, p)| front == p.window.into())
                {
                    return popout
                        .view
                        .focus_handle(cx)
                        .contains_focused(window, cx)
                        .then_some(iid);
                }
                let iid = self.pane_with_keyboard(window, cx)?;
                self.can_have_keyboard(iid, window).then_some(iid)
            })
            .ok()
            .flatten()
    }

    pub(super) fn control_close_request(
        &mut self,
        agents: Vec<String>,
        force: bool,
        keep_opened: bool,
        caller: Option<Uuid>,
        cx: &mut App,
    ) -> Answer {
        if agents.is_empty() {
            return Answer::Now(Err("`close` needs at least one AGENT".into()));
        }
        let alias = |name: &str| matches!(name.trim(), "focused" | "active" | ".");
        let focused = if agents.iter().any(|name| alias(name)) {
            self.close_keyboard_pane(cx)
        } else {
            None
        };
        let pending = self.pending_close_panes();
        let resolve = self.control_resolver(focused);
        let mut seen = HashSet::new();
        let mut panes = Vec::new();
        for agent in agents {
            if focused.is_none() && alias(&agent) {
                panes.push(Err(refusal(
                    agent,
                    None,
                    ctl::Error::new(
                        ErrorCode::UnknownAgent,
                        "cannot tell which pane has the keyboard, name the pane explicitly",
                    ),
                )));
                continue;
            }
            let iid = match resolve(&agent) {
                Ok(id) if seen.insert(id) => id,
                Ok(_) => continue,
                Err(error) => {
                    panes.push(Err(refusal(agent, None, error)));
                    continue;
                }
            };
            panes.push(match self.control_closable(iid, &pending, cx) {
                Ok(()) => Ok((agent, iid)),
                Err(error) => Err(refusal(agent, Some(iid), error)),
            });
        }
        let web = !keep_opened && self.web.is_used();
        if !keep_opened && !web {
            // Only permitted sessions can bring a file along. An explicitly
            // named file already has its own result, under the supplied name.
            let permitted = panes.iter().flatten().map(|(_, id)| *id).collect();
            let mut dirty = self.unsaved_opened(permitted, cx);
            dirty.retain(|r| r.uuid.is_none_or(|id| !seen.contains(&id)));
            if !dirty.is_empty()
                || panes.iter().any(|p| {
                    p.as_ref()
                        .is_err_and(|r| r.reason.as_deref() == Some("unsaved_text"))
                })
            {
                dirty.extend(panes.into_iter().filter_map(Result::err));
                return Answer::Now(Err(close_refused(dirty)));
            }
        }
        Answer::Close(CloseRequest {
            panes,
            focused,
            force,
            keep_opened,
            web,
            caller,
        })
    }

    fn unsaved_opened(&self, ids: HashSet<Uuid>, cx: &App) -> Vec<ctl::Refusal> {
        let pending = HashSet::new();
        self.opened_by_sessions(ids)
            .filter(|p| p.kind == InstanceKind::Editor)
            .filter_map(|p| {
                let error = self.control_closable(p.id, &pending, cx).err()?;
                Some(refusal(ctl::short_id(p.id), Some(p.id), error))
            })
            .collect()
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

    fn control_closable(&self, iid: Uuid, pending: &HashSet<Uuid>, cx: &App) -> CtlResult<()> {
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
                // Layout adoption handles docked editors only. An explicit
                // close can also name a pop-out or a pane between windows.
                if self
                    .close_editor(iid)
                    .is_some_and(|view| view.read(cx).is_dirty(cx))
                    || self
                        .pending_editor_rebuild
                        .iter()
                        .any(|(id, editor)| *id == iid && editor.dirty)
                    || self
                        .pending_editor_redock
                        .iter()
                        .any(|(id, editor, _)| *id == iid && editor.dirty)
                {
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
        let ids: Vec<_> = request
            .panes
            .iter()
            .flatten()
            .map(|(_, iid)| *iid)
            .collect();
        let probe = self.close_probe(&ids, true, !request.keep_opened && !request.web, cx);
        let workspace = self.current_workspace;
        cx.spawn(async move |this, cx| {
            let (counts, disk) = match probe {
                Some(probe) => probe.await,
                None => Default::default(),
            };
            let result = this
                .update(cx, |app, cx| {
                    if app.current_workspace != workspace {
                        return Err("the workspace changed before the panes closed".into());
                    }
                    app.close_client_counts.extend(counts);
                    app.finish_control_close(request, disk, cx)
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
        if kind == InstanceKind::Browser {
            return Ok(AcceptedClose::Hold {
                forced: false,
                facts: None,
            });
        }
        let facts = self.close_facts_in(iid, cx, check);
        let refusal = close_refusal(facts).or_else(|| self.close_input_refusal(iid, cx));
        if let Some((code, reason)) = refusal {
            if !force {
                let name = self
                    .workspace
                    .instance(iid)
                    .ok_or_else(just_closed)?
                    .display_name();
                let why = match (code, reason) {
                    (ErrorCode::Working, _) => "is working",
                    (ErrorCode::DraftPresent, _) => "may have unsent text",
                    (_, Some(ctl::PROMPT_HIDDEN)) => "has no visible prompt",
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
                facts: Some(facts),
            });
        }
        Ok(match decide(facts, true) {
            CloseDecision::Immediate => AcceptedClose::Now,
            CloseDecision::Hold { forced } => AcceptedClose::Hold {
                forced,
                facts: Some(facts),
            },
            CloseDecision::Ask => unreachable!("a pane that asks has a refusal"),
        })
    }

    fn finish_control_close(
        &mut self,
        request: CloseRequest,
        disk: close_opened::Checked,
        cx: &mut Context<Self>,
    ) -> CtlResult<Value> {
        let mut steps = Vec::new();
        let mut refused = Vec::new();
        let pending = self.pending_close_panes();
        let check = muxel_terminal::ShellCloseCheck::default();
        let lost_focus = request
            .focused
            .filter(|&id| self.close_keyboard_pane(cx) != Some(id));
        for pane in request.panes {
            let (agent, iid) = match pane {
                Ok(pair) => pair,
                Err(error) => {
                    refused.push(error);
                    continue;
                }
            };
            if lost_focus == Some(iid) {
                refused.push(refusal(
                    agent,
                    Some(iid),
                    ctl::Error::new(
                        ErrorCode::UnknownAgent,
                        "the focused pane changed, name the pane explicitly",
                    ),
                ));
                continue;
            }
            // Keep the original identities. Permissions and work can both
            // change while a remote host is answering.
            let step = self
                .control_closable(iid, &pending, cx)
                .and_then(|()| self.control_close_step(iid, request.force, &check, cx));
            match step {
                Ok(step) => steps.push((iid, step)),
                Err(error) => refused.push(refusal(agent, Some(iid), error)),
            }
        }
        if !refused.is_empty() {
            return Err(close_refused(refused));
        }
        let web = request.web || self.web.is_used();
        let opened = if request.keep_opened || web {
            HashMap::new()
        } else {
            let ids: Vec<_> = steps.iter().map(|&(id, _)| id).collect();
            let dirty = self.unsaved_opened(ids.iter().copied().collect(), cx);
            if !dirty.is_empty() {
                return Err(close_refused(dirty));
            }
            let mut kept: Vec<_> = pending.into_iter().collect();
            kept.extend(self.close_keyboard_pane(cx));
            self.close_opened(&ids, &kept, disk, cx)
        };
        let caller = request
            .caller
            .and_then(|id| self.workspace.instance(id))
            .map_or("muxel ctl", Instance::display_name)
            .to_owned();
        self.record_control_close(&caller, &steps);
        let extra: Vec<_> = opened
            .iter()
            .flat_map(|(&owner, panes)| panes.iter().map(move |p| (p.id, owner)))
            .collect();
        let ids = self.accept_control_close(steps, opened, caller, cx);
        let until = ids.iter().find_map(|id| self.closing_until(*id));
        let mut panes: Vec<_> = ids.into_iter().map(|iid| {
            json!({"agent": ctl::short_id(iid), "uuid": iid, "undo_until": self.closing_until(iid)})
        }).collect();
        panes.extend(extra.into_iter().map(|(id, owner)| {
            json!({"agent": ctl::short_id(id), "uuid": id, "opened_by": owner, "undo_until": self.closing_until(owner)})
        }));
        let mut result = json!({"closed":true,"undo_until":until,"panes":panes});
        if web && !request.keep_opened {
            result["opened_kept"] = json!("web_panel_connected");
        }
        Ok(result)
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
