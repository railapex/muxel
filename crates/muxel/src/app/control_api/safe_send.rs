//! A waiting send holds a place, not the terminal. Only the ordinary send
//! path can acquire the input box, paste, and authorize an Enter.
use super::{
    Answer, App, Context, CtlResult, Duration, ErrorCode, Hold, Instant, MuxelApp, PendingInput,
    PendingKind, Pin, SendInFlight, TerminalSession, Uuid, Value, WeakEntity, catch_up,
    check_admitted, check_send_state, ctl, departing, json, read_hook, settle,
};
use muxel_store::send_store::SendStore;
use sha2::{Digest as _, Sha256};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, mpsc};

mod journal;
use journal::JournalKey;

const KEYS_PER_PANE: usize = 64;
/// Leave at least half the control connections for queries and immediate commands.
const MAX_WAITS: usize = 8;

#[derive(Default)]
pub(in crate::app) struct ControlSends {
    keys: HashMap<Uuid, VecDeque<Entry>>,
    waiting: HashMap<Uuid, WaitSlot>,
    store: Option<Arc<SendStore>>,
    loading: bool,
    failed: bool,
    revision: u64,
    writes: Arc<journal::Writes>,
    unresolved: VecDeque<(u64, PasteGuard)>,
    executor: Option<gpui::BackgroundExecutor>,
    parked: Vec<GuardedSend>,
}

// Discovery also invalidates lookups on launch and metadata refresh. A wait
// cares only about a replacement, even one reversed between two polls.
struct WaitSlot {
    attempt: Uuid,
    detached: bool,
    session_id: Option<String>,
    replaced: bool,
}

impl WaitSlot {
    fn new(guard: &PasteGuard, session_id: Option<&str>) -> Self {
        Self {
            attempt: guard.attempt,
            detached: guard.detached,
            session_id: session_id.map(str::to_owned),
            replaced: false,
        }
    }

    fn changed(&self, pane: Uuid, workspace: &muxel_core::Workspace) -> bool {
        self.replaced
            || workspace
                .instance(pane)
                .is_none_or(|inst| inst.session_id != self.session_id)
    }
}

struct Entry {
    attempt: Uuid,
    key: String,
    digest: Option<[u8; 32]>,
    kept: Option<Arc<JournalKey>>,
    recorded: bool,
    restored: bool,
    waiting_on: &'static str,
    typing: bool,
    result: Option<CtlResult<Value>>,
}

#[derive(Clone)]
pub(super) struct PasteGuard {
    pane: Uuid,
    attempt: Uuid,
    keyed: bool,
    detached: bool,
    deadline: Option<Instant>,
    binding: Option<u64>,
}

pub(in crate::app) struct GuardedSend {
    guard: PasteGuard,
    text: String,
    force: bool,
    launch: Option<Uuid>,
    epoch: Option<u64>,
    conversation: Option<String>,
    options: ctl::SendOptions,
    explicit_launch: bool,
    explicit_session: bool,
    restored: bool,
}

fn busy(reason: &str, message: &str) -> ctl::Error {
    ctl::Error::new(ErrorCode::Busy, message).with_reason(reason)
}

fn cancelled() -> ctl::Error {
    ctl::Error::new(
        ErrorCode::Cancelled,
        "the waiting send was cancelled before typing",
    )
}

fn conversation_changed() -> ctl::Error {
    ctl::Error::new(
        ErrorCode::SessionMismatch,
        "the conversation changed while waiting. Check status before sending again",
    )
    .with_reason(ctl::CONVERSATION_CHANGED)
}

fn expired(reason: &str) -> ctl::Error {
    ctl::Error::new(
        ErrorCode::TimedOut,
        "the agent wasn't ready before the deadline. Nothing was typed",
    )
    .with_reason(reason)
}

impl ControlSends {
    pub(in crate::app) fn observe_conversation(
        &mut self,
        pane: Uuid,
        workspace: &muxel_core::Workspace,
    ) {
        if let Some(wait) = self.waiting.get_mut(&pane) {
            wait.replaced = wait.changed(pane, workspace);
        }
    }

    /// A duplicate is answered before looking at the pane. Even a replaced
    /// launch can't turn a lost reply into a second paste.
    fn reserve(
        &mut self,
        send: &GuardedSend,
        workspace: &muxel_core::Workspace,
    ) -> Option<CtlResult<Value>> {
        let guard = &send.guard;
        if (guard.keyed || self.loading)
            && let Err(error) = self.available()
        {
            return Some(Err(error));
        }
        if guard.detached && self.store.is_none() {
            return Some(Err(ctl::Error::new(
                ErrorCode::ParameterUnsupported,
                "detached sends need a configured workspace store. Nothing was saved or typed",
            )
            .with_reason("journal_unavailable")));
        }
        let key = send.options.once.as_ref().map(|key| {
            let digest: [u8; 32] = Sha256::digest(send.text.as_bytes()).into();
            (key, digest)
        });
        if let Some((key, digest)) = key
            && let Some(first) = self.keys.get(&guard.pane).and_then(|keys| {
                keys.iter()
                    .find(|entry| entry.key == *key && !entry.dropped())
            })
        {
            return Some(if first.withdrawing() {
                Err(journal::journal_error())
            } else if first.digest.is_none() {
                Err(ctl::Error::from(
                    "this older key has no message fingerprint. Check once-status and the pane before sending again",
                ).with_reason("text_unverifiable"))
            } else if first.digest != Some(digest) {
                Err(ctl::Error::new(
                    ErrorCode::KeyReused,
                    "this key already names different text in this pane",
                ))
            } else {
                match &first.result {
                    Some(Ok(receipt)) => {
                        let mut reply = receipt.clone();
                        reply["duplicate"] = json!(true);
                        Ok(reply)
                    }
                    Some(Err(original)) => {
                        let mut error = ctl::Error::new(ErrorCode::Duplicate,
                            "the first send failed after it may have typed. Inspect the pane before further input")
                            .after_paste();
                        error.original =
                            Some(Box::new(json!(ctl::Response::err(original.clone()))));
                        Err(error)
                    }
                    None if guard.detached && first.recorded && !first.typing => {
                        let mut receipt = first.receipt(guard.pane);
                        receipt["duplicate"] = json!(true);
                        Ok(receipt)
                    }
                    None => {
                        let error =
                            busy("once_pending", "a send with this key is still in progress");
                        Err(if first.typing {
                            error.after_paste()
                        } else {
                            error
                        })
                    }
                }
            });
        }
        if guard.deadline.is_some() {
            if self.waiting.contains_key(&guard.pane) {
                return Some(Err(busy("queued", "another send is waiting for this pane")));
            }
            if !guard.detached
                && self.waiting.values().filter(|wait| !wait.detached).count() >= MAX_WAITS
            {
                return Some(Err(busy("queue_full", "too many sends are waiting")));
            }
        }
        if let Some((key, digest)) = key {
            let keys = self.keys.entry(guard.pane).or_default();
            keys.retain(|entry| entry.key != *key);
            if keys.len() >= KEYS_PER_PANE
                && keys.iter().filter(|e| e.result.is_none()).count() >= KEYS_PER_PANE
            {
                return Some(Err(busy(
                    "queue_full",
                    "too many sends in progress for this pane",
                )));
            }
            keys.push_back(Entry {
                attempt: guard.attempt,
                key: key.clone(),
                digest: Some(digest),
                kept: None,
                recorded: false,
                restored: false,
                waiting_on: "starting",
                typing: false,
                result: None,
            });
        }
        if guard.deadline.is_some() {
            let session_id = workspace
                .instance(guard.pane)
                .and_then(|inst| inst.session_id.as_deref());
            self.waiting
                .insert(guard.pane, WaitSlot::new(guard, session_id));
        }
        None
    }

    fn check(&self, guard: &PasteGuard, reason: &str) -> CtlResult<()> {
        if let Some(deadline) = guard.deadline {
            let wait = self.waiting.get(&guard.pane).ok_or_else(cancelled)?;
            if wait.attempt != guard.attempt
                || wait.detached != guard.detached
                || (guard.detached
                    && self.keys.get(&guard.pane).is_none_or(|keys| {
                        !keys
                            .iter()
                            .any(|entry| entry.attempt == guard.attempt && !entry.withdrawing())
                    }))
            {
                return Err(cancelled());
            }
            if wait.replaced {
                return Err(conversation_changed());
            }
            if Instant::now() >= deadline {
                return Err(expired(reason));
            }
        }
        Ok(())
    }

    pub(super) fn before_paste(&mut self, guard: &PasteGuard) -> CtlResult<()> {
        self.check(guard, "admission")?;
        if guard.keyed {
            let entry = self
                .keys
                .get_mut(&guard.pane)
                .and_then(|entries| entries.iter_mut().find(|e| e.attempt == guard.attempt))
                .ok_or_else(cancelled)?;
            if entry.typing != guard.detached || entry.result.is_some() {
                return Err(cancelled());
            }
            entry.typing = true;
        }
        Ok(())
    }

    fn finish(&mut self, guard: &PasteGuard, result: &CtlResult<Value>) {
        if self
            .waiting
            .get(&guard.pane)
            .is_some_and(|wait| wait.attempt == guard.attempt && wait.detached == guard.detached)
        {
            self.waiting.remove(&guard.pane);
        }
        if let Some(keys) = self.keys.get_mut(&guard.pane)
            && let Some(index) = keys.iter().position(|entry| entry.attempt == guard.attempt)
        {
            if keys[index].result.is_some() {
                return;
            }
            if super::release_claim_after_result(result) && keys[index].kept.is_none() {
                keys.remove(index);
            } else {
                if !keys[index].withdrawing()
                    && let Some(key) = &mut keys[index].kept
                {
                    Arc::make_mut(key).end(result);
                }
                keys[index].result = Some(result.clone());
                // A refused attempt mustn't evict a receipt for a send that typed.
                if keys.len() > KEYS_PER_PANE
                    && keys.iter().filter(|e| e.result.is_some()).count() > KEYS_PER_PANE
                    && let Some(oldest) = keys.iter().position(|entry| entry.result.is_some())
                {
                    keys.remove(oldest);
                }
            }
        }
    }
}

impl PasteGuard {
    pub(super) fn check_binding(&self, app: &MuxelApp, session: &TerminalSession) -> CtlResult<()> {
        if self
            .binding
            .is_some_and(|revision| session.binding_revision() != revision)
            || (self.deadline.is_some()
                && app
                    .control_sends
                    .waiting
                    .get(&self.pane)
                    .is_none_or(|wait| {
                        wait.attempt != self.attempt || wait.changed(self.pane, &app.workspace)
                    }))
        {
            return Err(conversation_changed());
        }
        Ok(())
    }

    /// Unattended input needs positive evidence of an empty prompt, even
    /// in a shell or a tmux pane where an ordinary send can proceed blind.
    pub(super) fn check_prompt(
        &self,
        app: &MuxelApp,
        session: &TerminalSession,
        cx: &App,
    ) -> CtlResult<Option<muxel_terminal::InputBoxAgent>> {
        use muxel_terminal::InputBox;
        if self.deadline.is_none() {
            return Ok(None);
        }
        self.check_binding(app, session)?;
        let draft = || {
            ctl::Error::new(ErrorCode::DraftPresent, "there is unsent input in the pane")
                .with_reason(ctl::TYPED_TEXT)
        };
        if session.unsent_text() {
            return Err(draft());
        }
        let visible = app
            .terminal_view(self.pane)
            .and_then(|view| view.read(cx).input_box_with_agent());
        match visible {
            Some((agent, InputBox::Empty)) if !session.output_unparsed() => Ok(Some(agent)),
            Some((_, InputBox::Text(_) | InputBox::Settling)) => Err(draft()),
            _ => Err(
                ctl::Error::new(ErrorCode::Blocked, "waiting for a visible, empty input box")
                    .with_reason(ctl::PROMPT_HIDDEN),
            ),
        }
    }
}

fn can_keep_waiting(error: &ctl::Error) -> bool {
    error.pasted != Some(true)
        && matches!(
            error.code,
            Some(
                ErrorCode::ClaimedElsewhere
                    | ErrorCode::DraftPresent
                    | ErrorCode::Blocked
                    | ErrorCode::Starting
                    | ErrorCode::Working
            )
        )
}

impl GuardedSend {
    pub(super) fn new(
        pane: Uuid,
        text: String,
        force: bool,
        launch: Option<Uuid>,
        conversation: Option<String>,
        options: ctl::SendOptions,
    ) -> Self {
        Self {
            guard: PasteGuard {
                pane,
                attempt: Uuid::new_v4(),
                binding: None,
                keyed: options.once.is_some(),
                detached: options.detach,
                deadline: options
                    .when_idle
                    .then(|| Instant::now() + Duration::from_secs(options.wait_secs())),
            },
            text,
            force,
            launch,
            epoch: None,
            explicit_session: conversation.is_some(),
            conversation,
            options,
            explicit_launch: launch.is_some(),
            restored: false,
        }
    }

    /// Bind once, including when admission sees a pane still starting.
    fn bind(&mut self, app: &MuxelApp, cx: &App) -> CtlResult<Arc<TerminalSession>> {
        let pane = self.guard.pane;
        // A starting pane can already have a launch and a binding revision,
        // even before the provider names the conversation.
        if self.options.when_idle
            && let Some(view) = app.terminal_view(pane)
        {
            let session = view.read(cx).session();
            self.launch.get_or_insert(session.id);
            self.guard
                .binding
                .get_or_insert_with(|| session.binding_revision());
            self.guard.check_binding(app, session)?;
        }
        let session = app.control_writable(pane, cx)?;
        ctl::check_launch_id(self.launch, Some(session.id))?;
        self.launch = Some(session.id);
        let epoch = *self.epoch.get_or_insert_with(|| session.input_epoch());
        check_admitted(&session, session.id, epoch)?;
        if self.options.when_idle && self.conversation.is_none() {
            self.conversation = app
                .control_conversation(pane, cx)
                .candidate()
                .map(str::to_owned);
        }
        if self.conversation.is_some() {
            app.check_pin_supported(pane, &session)?;
        }
        Ok(session)
    }

    fn prepare(
        &mut self,
        app: &MuxelApp,
        pending: Option<&PendingInput>,
        reason: &str,
        cx: &App,
    ) -> CtlResult<Arc<TerminalSession>> {
        if app.pending_inputs.departing() {
            return Err(departing());
        }
        if pending.is_some_and(|op| op.caller_gone() || op.interrupted()) {
            return Err(cancelled());
        }
        app.control_sends.check(&self.guard, reason)?;
        let session = self.bind(app, cx)?;
        let pane = self.guard.pane;
        app.control_trust_guard(pane, self.force, cx)?;
        if self.options.when_idle {
            if let Some(expected) = &self.conversation {
                let now = app.control_conversation(pane, cx);
                if !matches!(now, super::conversation::Conversation::Hook(_)) {
                    let pin = Pin {
                        session_id: expected.clone(),
                        read: None,
                    };
                    app.check_pin(pane, &pin, None, cx)?;
                }
            }
            SendInFlight::check(pane)?;
            self.guard.check_prompt(app, &session, cx)?;
            check_send_state(app.control_send_admission(pane, false, cx))?;
        }
        Ok(session)
    }

    async fn send(
        &mut self,
        this: &WeakEntity<MuxelApp>,
        pending: Option<&PendingInput>,
        cx: &mut gpui::AsyncApp,
    ) -> CtlResult<Value> {
        let pane = self.guard.pane;
        let mut reason = "starting";
        loop {
            let ready = this
                .read_with(cx, |app, cx| self.prepare(app, pending, reason, cx))
                .unwrap_or_else(|_| Err(departing()));
            let error = match ready {
                Err(error) => error,
                Ok(session) => {
                    catch_up(
                        this,
                        pane,
                        &session,
                        |view| self.force || !view.prompt_hidden(),
                        cx,
                    )
                    .await;
                    if !self.options.when_idle && !self.force {
                        settle(this, pane, cx).await;
                    }
                    let read = if self.conversation.is_some() {
                        read_hook(this, pane, cx).await
                    } else {
                        None
                    };
                    let pressed = this
                        .update(cx, |app, cx| -> CtlResult<_> {
                            self.prepare(app, pending, reason, cx)?;
                            let in_flight = SendInFlight::begin(pane, self.force)?;
                            let pin = self
                                .conversation
                                .clone()
                                .map(|session_id| Pin { session_id, read });
                            let hold = Hold { in_flight, pin };
                            let mut typing = app.control_send(
                                pane,
                                self.text.clone(),
                                self.force,
                                self.launch,
                                Some(hold),
                                cx,
                            )?;
                            if let Some(op) = pending {
                                typing.pending = op.clone();
                            }
                            typing.send_guard = Some(self.guard.clone());
                            Ok(app.press_with_claim(typing, cx))
                        })
                        .unwrap_or_else(|_| Err(departing()));
                    match pressed {
                        Ok(task) => match task.await {
                            Err(error) if can_keep_waiting(&error) => error,
                            result => return result,
                        },
                        Err(error) => error,
                    }
                }
            };
            if !self.options.when_idle {
                return Err(error);
            }
            let next = match (error.code, error.reason.as_deref()) {
                (Some(ErrorCode::NotRunning), _) if self.restored && self.launch.is_none() => {
                    "not_running"
                }
                (Some(ErrorCode::Starting), _) => "starting",
                (Some(ErrorCode::Working), Some("just_submitted")) => "just_submitted",
                (Some(ErrorCode::Working), _) => "working",
                (Some(ErrorCode::DraftPresent), _) => "draft_present",
                (Some(ErrorCode::Blocked), Some(ctl::PROMPT_HIDDEN)) => "prompt_hidden",
                (Some(ErrorCode::Blocked), Some("folder_trust")) => return Err(error),
                (Some(ErrorCode::Blocked), _) => "blocked",
                (Some(ErrorCode::ClaimedElsewhere), _) => "send_in_flight",
                (Some(ErrorCode::SessionMismatch), Some(ctl::CONVERSATION_UNCONFIRMED)) => {
                    "conversation_unconfirmed"
                }
                _ => return Err(error),
            };
            if next != reason && self.guard.detached {
                let _ = this.update(cx, |app, _| {
                    if let Some(entry) = app.control_sends.entry_mut(&self.guard) {
                        entry.waiting_on = next;
                    }
                });
            }
            reason = next;
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
        }
    }
}

impl MuxelApp {
    pub(super) fn guard_send(&mut self, mut send: GuardedSend, cx: &App) -> Answer {
        if let Err(error) = send.options.validate(send.force) {
            return Answer::Now(Err(error.into()));
        }
        if send.text.trim().is_empty() {
            return Answer::Now(Err("nothing to send".into()));
        }
        if let Some(repeat) = self.control_sends.reserve(&send, &self.workspace) {
            return Answer::Now(repeat);
        }
        if let Err(error) = send.bind(self, cx)
            && !(send.options.when_idle && error.code == Some(ErrorCode::Starting))
        {
            let result = Err(error);
            self.control_sends.finish(&send.guard, &result);
            return Answer::Now(result);
        }
        Answer::Guarded(Box::new(send))
    }

    pub(super) fn run_guarded_send(
        &mut self,
        mut send: GuardedSend,
        reply: mpsc::Sender<ctl::Response>,
        written: Option<async_channel::Receiver<()>>,
        cx: &mut Context<Self>,
    ) {
        let Ok(pending) = self
            .pending_inputs
            .begin(PendingKind::CtlSend, Some(send.guard.pane))
        else {
            self.control_sends.finish(&send.guard, &Err(departing()));
            let _ = reply.send(ctl::Response::err(departing()));
            return;
        };
        if send.guard.detached {
            self.enqueue_detached(send, pending, reply, written, cx);
            return;
        }
        pending.attach_caller(reply, written, ctl::Response::err(departing()));
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let result = send.send(&this, Some(&pending), cx).await;
            let _ = this.update(cx, |app, _| app.control_sends.finish(&send.guard, &result));
            pending.answer(match result {
                Ok(value) => ctl::Response::ok(value),
                Err(error) => ctl::Response::err(error),
            });
        })
        .detach();
    }
}
