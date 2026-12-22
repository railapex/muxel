//! Which conversation an agent is in, as far as muxel can prove it. `status`
//! reports it as `session_id`, and a `send --session-id` types only into it.
//!
//! The id muxel stores for a pane is the last one it learned, which the agent may
//! have left since. Two agents say so when they do, if muxel runs them directly
//! on this computer: Codex names its thread in the window title, and Claude runs
//! muxel's `SessionStart` hook, whose record is a file. That file is read off the
//! UI thread, as late as possible, and compared with the pane on it, in the
//! update that types.

use super::{
    Answer, App, CtlResult, MuxelApp, TerminalSession, is_claude_program, is_codex_program,
};
use crate::session_binding;
use gpui::{AsyncApp, WeakEntity};
use muxel_core::InstanceKind;
use muxel_core::control::{self as ctl, AgentInfo, ErrorCode};
use serde_json::Value;
use std::sync::Arc;
use std::time::SystemTime;
use uuid::Uuid;

/// What muxel holds of a pane's conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Conversation {
    /// Nothing muxel can vouch for.
    Unknown,
    /// The agent names this one now.
    Named(String),
    /// Claude's, if a [`HookRead`] bears it out.
    Hook(ClaudeHook),
}

/// The conversation a pane's Claude was in when muxel last heard from its hook.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ClaudeHook {
    pane: Uuid,
    session_id: String,
    launch: Uuid,
    launched_at: SystemTime,
    /// The last hook record muxel took from this launch.
    handled: Option<String>,
}

/// What the hook's files said for `hook`.
#[derive(Debug)]
pub(super) struct HookRead {
    hook: ClaudeHook,
    confirmed: bool,
}

impl ClaudeHook {
    /// Reads files: not for the UI thread.
    pub(super) fn read(self) -> HookRead {
        let confirmed = muxel_store::data_dir().is_some_and(|data| {
            session_binding::claude_hook_confirms(
                &data,
                self.pane,
                &self.session_id,
                self.launched_at,
                self.handled.as_deref(),
            )
            .unwrap_or_else(|error| {
                log::warn!("could not read a Claude session hook record: {error}");
                false
            })
        });
        HookRead {
            hook: self,
            confirmed,
        }
    }
}

impl Conversation {
    /// The conversation the agent is confirmed to be in.
    pub(super) fn confirmed(&self, read: Option<&HookRead>) -> Option<&str> {
        match self {
            Self::Unknown => None,
            Self::Named(id) => Some(id),
            Self::Hook(now) => {
                let read = read?;
                let confirmed = if read.hook == *now {
                    read.confirmed
                } else {
                    // Since the read, muxel took a record from this launch. That
                    // record names the conversation now stored.
                    read.hook.launch == now.launch
                        && now.handled.is_some()
                        && read.hook.handled != now.handled
                };
                confirmed.then_some(now.session_id.as_str())
            }
        }
    }
}

/// The conversation a send was given with `--session-id`, and what Claude's hook
/// said of it as the send came in.
#[derive(Debug)]
pub(super) struct Pin {
    pub(super) session_id: String,
    pub(super) read: Option<HookRead>,
}

impl MuxelApp {
    pub(super) fn control_conversation(&self, iid: Uuid, cx: &App) -> Conversation {
        self.held_conversation(iid, cx)
            .unwrap_or(Conversation::Unknown)
    }

    fn held_conversation(&self, iid: Uuid, cx: &App) -> Option<Conversation> {
        let inst = self.workspace.instance(iid)?;
        let local = self.workspace.project(inst.project_id)?.remote.is_none();
        let view = self.terminal_view(iid)?.read(cx);
        let session = view.session();
        if !local
            || inst.kind != InstanceKind::Terminal
            || inst.literal_argv
            || inst.tmux_session.is_some()
            || session.delivers_through_tmux()
            || view.exited()
            || view.launch_error().is_some()
        {
            return None;
        }
        let session_id = inst.session_id.clone()?;
        let program = inst.program.as_deref();
        if is_codex_program(program) {
            session
                .title_names_conversation(&session_id)
                .then_some(Conversation::Named(session_id))
        } else if is_claude_program(program) {
            let handled = self
                .claude_hook_seen
                .get(&iid)
                .filter(|(launch, _)| *launch == session.id)
                .map(|(_, record)| record.clone());
            Some(Conversation::Hook(ClaudeHook {
                pane: iid,
                session_id,
                launch: session.id,
                launched_at: session.launched_at(),
                handled,
            }))
        } else {
            None
        }
    }

    /// What has to be read before a send for a conversation can be checked.
    pub(super) fn control_hook(&self, iid: Uuid, cx: &App) -> Option<ClaudeHook> {
        match self.control_conversation(iid, cx) {
            Conversation::Hook(hook) => Some(hook),
            Conversation::Unknown | Conversation::Named(_) => None,
        }
    }

    /// Check a pinned send, in the update that types.
    pub(super) fn check_pin(
        &self,
        iid: Uuid,
        pin: &Pin,
        read: Option<&HookRead>,
        cx: &App,
    ) -> CtlResult<()> {
        ctl::check_session_id(
            Some(&pin.session_id),
            self.control_conversation(iid, cx).confirmed(read),
        )
    }

    /// tmux takes a paste when it gets to it, after muxel's last look at the
    /// conversation, so a pinned send can't be kept to it there.
    pub(super) fn check_pin_supported(
        &self,
        iid: Uuid,
        session: &Arc<TerminalSession>,
    ) -> CtlResult<()> {
        let through_tmux = session.delivers_through_tmux()
            || self
                .workspace
                .instance(iid)
                .is_some_and(|inst| inst.tmux_session.is_some());
        if through_tmux {
            return Err(ctl::Error::new(
                ErrorCode::ParameterUnsupported,
                "--session-id can't be used with an agent kept in tmux: tmux takes the text after muxel's last check",
            )
            .with_reason("tmux_delivery"));
        }
        Ok(())
    }

    /// Give `agents` the `session_id`s known here, and return what `read_sessions`
    /// still has to read for the rest. An agent gets one only beside a
    /// `launch_id`: without that it isn't running, and no send reaches it.
    pub(super) fn known_sessions(&self, agents: &mut [AgentInfo], cx: &App) -> Vec<SessionRead> {
        let mut reads = Vec::new();
        for (index, agent) in agents.iter_mut().enumerate() {
            if agent.launch_id.is_none() {
                continue;
            }
            match self.control_conversation(agent.uuid, cx) {
                Conversation::Unknown => {}
                Conversation::Named(id) => agent.session_id = Some(id),
                Conversation::Hook(hook) => reads.push(SessionRead { index, hook }),
            }
        }
        reads
    }

    /// Answer with `reply(agents)`, each with the `session_id` it's confirmed in.
    pub(super) fn answer_with_sessions(
        &self,
        mut agents: Vec<AgentInfo>,
        cx: &App,
        reply: impl FnOnce(Vec<AgentInfo>) -> Value + Send + 'static,
    ) -> Answer {
        let reads = self.known_sessions(&mut agents, cx);
        if reads.is_empty() {
            return Answer::Now(Ok(reply(agents)));
        }
        Answer::Later(Box::new(move || {
            read_sessions(&mut agents, reads);
            Ok(reply(agents))
        }))
    }
}

/// What a pinned send to `iid` has to read now: nothing unless it's a Claude.
pub(super) async fn read_hook(
    app: &WeakEntity<MuxelApp>,
    iid: Uuid,
    cx: &mut AsyncApp,
) -> Option<HookRead> {
    let hook = app
        .read_with(cx, |app, cx| app.control_hook(iid, cx))
        .ok()??;
    let read = cx
        .background_executor()
        .spawn(async move { hook.read() })
        .await;
    Some(read)
}

/// A Claude whose `session_id` waits for its hook's files: `agents[index]`.
pub(super) struct SessionRead {
    index: usize,
    hook: ClaudeHook,
}

/// Finish what `known_sessions` began. Reads files: not for the UI thread.
pub(super) fn read_sessions(agents: &mut [AgentInfo], reads: Vec<SessionRead>) {
    for SessionRead { index, hook } in reads {
        let read = hook.read();
        agents[index].session_id = read.confirmed.then_some(read.hook.session_id);
    }
}
