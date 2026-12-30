//! Only detached keys go to disk. Each state replaces the previous one.
//! In particular the record authorizing a paste no longer holds the text.
use super::super::{ClaimSite, DeferredClaim, Typing, now_ms};
use super::{
    Answer, App, Context, ControlSends, CtlResult, Duration, Entry, ErrorCode, GuardedSend,
    Instant, KEYS_PER_PANE, MuxelApp, PasteGuard, PendingInput, SendStore, Uuid, Value, WeakEntity,
    busy, cancelled, ctl, departing, expired, json, read_hook,
};
use gpui::Task;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, mpsc};

fn boot_id() -> Uuid {
    static BOOT: OnceLock<Uuid> = OnceLock::new();
    *BOOT.get_or_init(Uuid::new_v4)
}

pub(super) fn journal_error() -> ctl::Error {
    ctl::Error::from("could not verify the send journal. Check once-status before resending")
        .with_reason("journal_unavailable")
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct JournalKey {
    pane: Uuid,
    key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    enqueue_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    text_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    queued_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ended_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    boot_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ended_boot_id: Option<Uuid>,
    #[serde(flatten)]
    stage: Stage,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum Stage {
    Queued { receipt: Value, send: Wait },
    Typing,
    Done { result: ctl::Response },
    Dropped { result: ctl::Response },
}

#[derive(Clone, Serialize, Deserialize)]
struct Wait {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    launch_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    restart_guard: Option<String>,
    // Preserve a v1 caller's choice for builds that can wake panes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    no_wake: bool,
    queued_ms: i64,
    expires_at: i64,
}

fn response(result: &CtlResult<Value>) -> ctl::Response {
    match result {
        Ok(value) => ctl::Response::ok(value.clone()),
        Err(error) => ctl::Response::err(error.clone()),
    }
}

impl JournalKey {
    fn queued(send: &GuardedSend, entry: &Entry, restart_id: Option<&str>) -> Self {
        let pane = send.guard.pane;
        let key = entry.key.clone();
        let queued_ms = now_ms();
        let expires_at = queued_ms + (send.options.wait_secs() * 1000) as i64;
        let receipt = json!({"queued":true,"agent":ctl::short_id(pane),"uuid":pane,
            "once":key,"expires_at":expires_at,"boot_id":boot_id()});
        let wait = Wait {
            text: restart_id.map(|_| send.text.clone()),
            session_id: send
                .conversation
                .as_ref()
                .filter(|_| send.explicit_session)
                .cloned(),
            launch_id: send.launch,
            restart_guard: restart_id
                .filter(|_| !send.explicit_session)
                .map(str::to_owned),
            no_wake: false,
            queued_ms,
            expires_at,
        };
        Self {
            pane,
            key,
            enqueue_id: Some(send.guard.attempt),
            text_hash: entry.digest.map(hex::encode),
            queued_ms: Some(queued_ms),
            ended_ms: None,
            boot_id: Some(boot_id()),
            ended_boot_id: None,
            stage: Stage::Queued {
                receipt,
                send: wait,
            },
        }
    }

    pub(super) fn end(&mut self, result: &CtlResult<Value>) {
        self.ended_ms = Some(now_ms());
        self.ended_boot_id = Some(boot_id());
        self.stage = if super::super::release_claim_after_result(result) {
            Stage::Dropped {
                result: response(result),
            }
        } else {
            Stage::Done {
                result: response(result),
            }
        };
    }

    /// A restart gets no second chance at an uncertain paste. A wait without
    /// a conversation, or for an old launch, can only be reported as dropped.
    fn restore(mut self, now: i64) -> CtlResult<(Entry, Option<GuardedSend>)> {
        if !ctl::valid_once_key(&self.key) {
            return Err(journal_error());
        }
        let mut digest = self
            .text_hash
            .as_deref()
            .map(|hash| {
                let mut digest = [0; 32];
                hex::decode_to_slice(hash, &mut digest).map_err(|_| journal_error())?;
                Ok::<_, ctl::Error>(digest)
            })
            .transpose()?;
        let mut resume = None;
        let mut attempt = Uuid::new_v4();
        let result = match &self.stage {
            Stage::Done { result } | Stage::Dropped { result } => {
                Some(result.clone().into_result())
            }
            Stage::Typing => Some(Ok(json!({
                "uuid":self.pane, "agent":ctl::short_id(self.pane), "sent":null,
                "pasted":null,"outcome":"interrupted","submission_confirmed":null,
                "next":format!("muxel ctl screen {}", self.pane),
            }))),
            Stage::Queued { send, .. } => {
                self.queued_ms = Some(send.queued_ms);
                // Early v1 records lack a digest. Recover it while the
                // original text is still present, before any transition.
                if let Some(text) = &send.text {
                    let actual: [u8; 32] = Sha256::digest(text.as_bytes()).into();
                    if let Some(saved) = digest {
                        if saved != actual {
                            return Err(journal_error());
                        }
                    } else {
                        digest = Some(actual);
                        self.text_hash = Some(hex::encode(actual));
                    }
                }
                let conversation = send.session_id.as_ref().or(send.restart_guard.as_ref());
                let remaining = send.expires_at.saturating_sub(now);
                if remaining <= 0 {
                    Some(Err(expired("restarted")))
                } else if let ctl::WaitDecision::Drop(reason) = ctl::wait_decision(
                    conversation
                        .map(String::as_str)
                        .filter(|id| !id.trim().is_empty()),
                    None,
                    None,
                    None,
                    false,
                ) {
                    Some(Err(super::dropped(reason)))
                } else if let (Some(id), Some(text), None) =
                    (conversation, &send.text, send.launch_id)
                    && !text.trim().is_empty()
                    && remaining <= (ctl::DETACHED_TIMEOUT_SECS * 1000) as i64
                {
                    let mut request = GuardedSend::new(
                        self.pane,
                        text.clone(),
                        false,
                        None,
                        Some(id.clone()),
                        ctl::SendOptions {
                            once: Some(self.key.clone()),
                            when_idle: true,
                            detach: true,
                            timeout_secs: None,
                        },
                    );
                    request.guard.deadline =
                        Some(Instant::now() + Duration::from_millis(remaining as u64));
                    attempt = request.guard.attempt;
                    resume = Some(request);
                    None
                } else {
                    Some(Err(ctl::Error::new(
                        ErrorCode::Cancelled,
                        "the send could not follow the original conversation through restart",
                    )
                    .with_reason("restarted")))
                }
            }
        };
        if let Some(result) = &result
            && matches!(self.stage, Stage::Queued { .. } | Stage::Typing)
        {
            self.end(result);
        }
        Ok((
            Entry {
                attempt,
                key: self.key.clone(),
                digest,
                typing: false,
                result,
                kept: Some(Arc::new(self)),
                recorded: true,
                restored: true,
                waiting_on: "starting",
            },
            resume,
        ))
    }
}

impl Entry {
    /// The snapshot has no prompt, but the previous file could still run
    /// this wait. Do not publish a refusal or give up the key yet.
    pub(super) fn withdrawing(&self) -> bool {
        self.result.is_none()
            && self
                .kept
                .as_ref()
                .is_some_and(|key| matches!(key.stage, Stage::Dropped { .. }))
    }

    pub(super) fn dropped(&self) -> bool {
        self.result
            .as_ref()
            .is_some_and(super::super::release_claim_after_result)
    }

    pub(super) fn receipt(&self, pane: Uuid) -> Value {
        let expires = self.kept.as_deref().and_then(|key| match &key.stage {
            Stage::Queued { send, .. } => Some(send.expires_at),
            _ => None,
        });
        json!({"queued":true,"agent":ctl::short_id(pane),"uuid":pane,
            "once":self.key,"expires_at":expires,"boot_id":boot_id()})
    }

    fn state(&self) -> ctl::SendState {
        use ctl::SendState::*;
        if self.withdrawing() {
            Uncertain
        } else if self.dropped() {
            Dropped
        } else if self.result.is_some() {
            Done
        } else if self.typing {
            Typing
        } else if self.recorded {
            Queued
        } else {
            Pending
        }
    }

    fn summary(&self, pane: Uuid) -> Value {
        let state = self.state();
        let mut row = json!({"agent":ctl::short_id(pane),"uuid":pane,"key":self.key,"state":state,
            "restored":self.restored});
        if state == ctl::SendState::Queued {
            row["waiting_on"] = json!(self.waiting_on);
            row["expires_at"] = self.receipt(pane)["expires_at"].clone();
        }
        row
    }
}

#[derive(Deserialize)]
struct Journal {
    version: u32,
    #[serde(default)]
    keys: Vec<JournalKey>,
}

// Writes can finish out of order. Only a newer, complete save can
// clear a failed write, including a failed removal of a pane's records.
#[derive(Default)]
pub(super) struct Writes {
    saved: AtomicU64,
    failed: AtomicU64,
}

struct Snapshot {
    file: Arc<SendStore>,
    writes: Arc<Writes>,
    revision: u64,
    keys: Vec<Arc<JournalKey>>,
}

impl Snapshot {
    fn save(self) -> CtlResult<()> {
        let result = self.write();
        let revision = if result.is_ok() {
            &self.writes.saved
        } else {
            &self.writes.failed
        };
        revision.fetch_max(self.revision, Ordering::Release);
        result
    }

    fn write(&self) -> CtlResult<()> {
        #[derive(Serialize)]
        struct Document<'a> {
            version: u32,
            keys: Vec<&'a JournalKey>,
        }
        let bytes = serde_json::to_vec(&Document {
            version: 1,
            keys: self.keys.iter().map(Arc::as_ref).collect(),
        })
        .map_err(|_| journal_error())?;
        self.file
            .save(self.revision, &bytes)
            .map_err(|_| journal_error())
    }
}

impl ControlSends {
    fn load(file: Arc<SendStore>, live: &HashSet<Uuid>) -> CtlResult<(Self, Vec<GuardedSend>)> {
        let bytes = file.load().map_err(|_| journal_error())?;
        let mut restored = Self {
            store: Some(file),
            ..Self::default()
        };
        let mut waits = Vec::new();
        if let Some(bytes) = bytes {
            let journal: Journal = serde_json::from_slice(&bytes).map_err(|_| journal_error())?;
            if journal.version != 1 {
                return Err(journal_error());
            }
            let now = now_ms();
            let mut seen = HashSet::new();
            let mut queued = Vec::new();
            for record in journal.keys {
                let pane = record.pane;
                if !live.contains(&pane) {
                    continue;
                }
                if !seen.insert((pane, record.key.clone())) {
                    return Err(journal_error());
                }
                let (entry, resume) = record.restore(now)?;
                if let Some(send) = resume {
                    queued.push((entry.kept.as_ref().and_then(|key| key.queued_ms), send));
                }
                restored.keys.entry(pane).or_default().push_back(entry);
            }
            // A v1 writer can admit a second wait during the first one's
            // final checks. Only the oldest may resume in each pane.
            queued.sort_by_key(|(at, _)| *at);
            for (_, send) in queued {
                let guard = &send.guard;
                if let std::collections::hash_map::Entry::Vacant(slot) =
                    restored.waiting.entry(guard.pane)
                {
                    slot.insert(super::WaitSlot::new(guard, send.conversation.as_deref()));
                    waits.push(send);
                } else {
                    let error = busy("queued", "another send is waiting for this pane");
                    restored.finish(guard, &Err(error));
                }
            }
            // Drop expired text and turn uncertain typing into a final receipt
            // before making any restored wait eligible.
            restored.snapshot()?.save()?;
        }
        Ok((restored, waits))
    }

    /// The existing workspace sweep includes panes still held for Undo.
    /// Only a permanent removal needs a new journal snapshot.
    pub(in crate::app) fn prune(&mut self, live: &HashSet<Uuid>, cx: &App) {
        let mut changed = false;
        self.waiting.retain(|pane, _| live.contains(pane));
        self.keys.retain(|pane, entries| {
            if live.contains(pane) {
                return true;
            }
            changed |= entries.iter().any(|entry| entry.kept.is_some());
            false
        });
        if changed && let Ok(snapshot) = self.snapshot() {
            cx.background_executor()
                .spawn(async move {
                    if snapshot.save().is_err() {
                        log::warn!("could not remove closed panes from the send journal");
                    }
                })
                .detach();
        }
    }

    fn snapshot(&mut self) -> CtlResult<Snapshot> {
        let file = self.store.clone().ok_or_else(journal_error)?;
        self.revision += 1;
        let keys = self
            .keys
            .values()
            .flatten()
            .filter_map(|entry| entry.kept.clone())
            .collect();
        Ok(Snapshot {
            file,
            writes: self.writes.clone(),
            revision: self.revision,
            keys,
        })
    }

    fn queue_snapshot(&mut self, send: &GuardedSend, restartable: bool) -> CtlResult<Snapshot> {
        let guard = &send.guard;
        // Reservation knows the saved conversation even if bind is still
        // waiting for a terminal before it can obtain a live pin.
        let wait = self
            .waiting
            .get(&guard.pane)
            .filter(|wait| wait.attempt == guard.attempt)
            .ok_or_else(cancelled)?;
        let restart_id = wait
            .known
            .get()
            .map(String::as_str)
            .filter(|id| restartable && !id.trim().is_empty());
        let entries = self.keys.get_mut(&guard.pane).ok_or_else(cancelled)?;
        let entry = entries
            .iter_mut()
            .find(|e| e.attempt == guard.attempt)
            .ok_or_else(cancelled)?;
        entry.kept = Some(Arc::new(JournalKey::queued(send, entry, restart_id)));
        // Other v1 readers stop at 64 keys, including waits and pastes.
        // Make room before saving so they cannot miss this newest key.
        if entries.len() > KEYS_PER_PANE
            && entries.iter().filter(|e| e.kept.is_some()).count() > KEYS_PER_PANE
            && let Some(oldest) = entries
                .iter()
                .position(|e| e.kept.is_some() && e.result.is_some())
        {
            entries.remove(oldest);
        }
        self.snapshot()
    }

    fn failed_enqueue(&mut self, guard: PasteGuard, error: &ctl::Error) {
        // Even a failed directory sync can leave the wait on disk. Only
        // snapshots taken AFTER this change retire that possible wait.
        if let Some(record) = self.entry_mut(&guard).and_then(|entry| entry.kept.as_mut()) {
            Arc::make_mut(record).end(&Err(error.clone()));
            self.waiting.remove(&guard.pane);
            self.unresolved.push_back((self.revision + 1, guard));
        }
    }

    pub(in crate::app::control_api) fn reconcile(&mut self) {
        let saved = self.writes.saved.load(Ordering::Acquire);
        while let Some((_, guard)) = self
            .unresolved
            .pop_front_if(|(revision, _)| *revision <= saved)
        {
            if let Some(entry) = self.entry_mut(&guard)
                && entry.result.is_none()
                && let Some(Stage::Dropped { result }) = entry.kept.as_ref().map(|key| &key.stage)
            {
                let result = result.clone().into_result();
                self.finish(&guard, &result);
            }
        }
    }

    pub(in crate::app) fn workspace_saved(&mut self) {
        self.reconcile();
        // Don't queue more retries while a covering write is in flight.
        let failed = self.writes.failed.load(Ordering::Acquire);
        let dirty = (failed == self.revision && failed > self.writes.saved.load(Ordering::Acquire))
            || self
                .unresolved
                .back()
                .is_some_and(|(revision, _)| *revision > self.revision);
        if dirty
            && let Some(executor) = self.executor.clone()
            && let Ok(snapshot) = self.snapshot()
        {
            executor
                .spawn(async move {
                    if snapshot.save().is_err() {
                        log::warn!("could not retry a send journal save");
                    }
                })
                .detach();
        }
    }

    pub(super) fn available(&self) -> CtlResult<()> {
        if self.loading {
            Err(busy(
                "restoring",
                "the workspace is loading its send receipts",
            ))
        } else if self.failed {
            Err(journal_error())
        } else {
            Ok(())
        }
    }

    pub(super) fn entry_mut(&mut self, guard: &PasteGuard) -> Option<&mut Entry> {
        self.keys
            .get_mut(&guard.pane)?
            .iter_mut()
            .find(|entry| entry.attempt == guard.attempt)
    }

    pub(in crate::app::control_api) fn status(&self, pane: Uuid, key: &str) -> CtlResult<Value> {
        self.available()?;
        let Some(entry) = self
            .keys
            .get(&pane)
            .and_then(|entries| entries.iter().find(|e| e.key == key))
        else {
            return Ok(
                json!({"agent":ctl::short_id(pane),"uuid":pane,"key":key,"state":"unused","boot_id":boot_id()}),
            );
        };
        let mut row = entry.summary(pane);
        row["boot_id"] = json!(boot_id());
        if let Some(result) = &entry.result {
            row["result"] = json!(response(result));
        }
        Ok(row)
    }

    pub(in crate::app::control_api) fn list(
        &self,
        pane: Option<Uuid>,
        states: &[ctl::SendState],
        this_boot: bool,
    ) -> CtlResult<Value> {
        self.available()?;
        let mut rows = Vec::new();
        for (&id, entries) in &self.keys {
            if pane.is_some_and(|pane| pane != id) {
                continue;
            }
            for entry in entries {
                let Some(key) = &entry.kept else { continue };
                if this_boot && ![key.boot_id, key.ended_boot_id].contains(&Some(boot_id())) {
                    continue;
                }
                if !states.is_empty() && !states.contains(&entry.state()) {
                    continue;
                }
                let mut row = entry.summary(id);
                row["boot_id"] = json!(key.boot_id);
                row["queued_at"] = json!(key.queued_ms);
                row["ended_at"] = json!(key.ended_ms);
                match &entry.result {
                    Some(Ok(value)) => row["outcome"] = value["outcome"].clone(),
                    Some(Err(error)) => {
                        row["code"] = json!(error.code);
                        row["reason"] = json!(error.reason);
                    }
                    None => {}
                }
                rows.push((key.queued_ms, &entry.key, row));
            }
        }
        rows.sort_by_key(|(at, key, _)| (*at, *key));
        let sends: Vec<_> = rows.into_iter().map(|(_, _, row)| row).collect();
        Ok(json!({"sends":sends,"boot_id":boot_id()}))
    }
}

impl MuxelApp {
    /// Hold the same workspace lock on background saves, and never install
    /// another workspace's receipts if a load finishes late.
    pub(in crate::app) fn restore_control_sends(&mut self, id: Uuid, cx: &mut Context<Self>) {
        let Some(file) = self
            .workspace_lock
            .clone()
            .and_then(|lock| SendStore::new(id, lock))
            .map(Arc::new)
        else {
            return;
        };
        self.control_sends = ControlSends {
            store: Some(file.clone()),
            loading: true,
            ..Default::default()
        };
        let live = self
            .workspace
            .instances
            .iter()
            .map(|instance| instance.id)
            .collect();
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let store = file.clone();
            let loaded = cx
                .background_executor()
                .spawn(async move { ControlSends::load(store, &live) })
                .await;
            let _ = this.update(cx, |app, cx| {
                if !app
                    .control_sends
                    .store
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &file))
                {
                    return;
                }
                match loaded {
                    Ok((mut state, waits)) => {
                        state.executor = Some(cx.background_executor().clone());
                        app.control_sends = state;
                        for send in waits {
                            app.run_detached(send, cx);
                        }
                    }
                    Err(_) => {
                        app.control_sends.loading = false;
                        app.control_sends.failed = true;
                        log::warn!("could not load saved sends. Keyed sends are unavailable");
                    }
                }
            });
        })
        .detach();
    }

    pub(in crate::app) fn remove_control_sends(
        &mut self,
        id: Uuid,
        lease: Option<Arc<muxel_store::FileLock>>,
        cx: &App,
    ) {
        let current = if self.current_workspace == Some(id) {
            std::mem::take(&mut self.control_sends).store
        } else {
            None
        };
        if let Some(file) = current.or_else(|| SendStore::new(id, lease?).map(Arc::new)) {
            cx.background_executor()
                .spawn(async move {
                    if file.remove().is_err() {
                        log::warn!("could not remove a workspace's send journal");
                    }
                })
                .detach();
        }
    }

    pub(super) fn enqueue_detached(
        &mut self,
        send: GuardedSend,
        pending: PendingInput,
        reply: mpsc::Sender<ctl::Response>,
        written: Option<async_channel::Receiver<()>>,
        cx: &mut Context<Self>,
    ) {
        let pane = send.guard.pane;
        let restartable = send.launch.is_none()
            && self.workspace.instance(pane).is_some_and(|instance| {
                let session = self
                    .terminal_view(pane)
                    .map(|view| view.read(cx).session().as_ref());
                self.never_confirmed(instance, session).is_none()
            });
        let snapshot = self.control_sends.queue_snapshot(&send, restartable);
        // A late save may have committed even when the caller never gets a reply.
        pending.attach_caller(reply, written, ctl::Response::err(journal_error()));
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let saved = cx
                .background_executor()
                .spawn(async move { snapshot?.save() })
                .await;
            let _ = this.update(cx, |app, cx| {
                let Some(entry) = app.control_sends.entry_mut(&send.guard) else {
                    pending.answer(ctl::Response::err(journal_error()));
                    return;
                };
                if let Err(error) = saved {
                    app.control_sends.failed_enqueue(send.guard, &error);
                    pending.answer(ctl::Response::err(error));
                    return;
                }
                entry.recorded = true;
                pending.answer(ctl::Response::ok(entry.receipt(send.guard.pane)));
                app.run_detached(send, cx);
            });
        })
        .detach();
    }

    pub(in crate::app) fn resume_control_sends(&mut self, cx: &mut Context<Self>) {
        for send in std::mem::take(&mut self.control_sends.parked) {
            if self
                .control_sends
                .entry_mut(&send.guard)
                .is_some_and(|entry| entry.state() == ctl::SendState::Queued)
            {
                self.run_detached(send, cx);
            }
        }
    }

    fn run_detached(&mut self, mut send: GuardedSend, cx: &mut Context<Self>) {
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let result = send.send(&this, None, cx).await;
            let snapshot = this
                .update(cx, |app, cx| {
                    // A workspace switch, a cancellation, or quitting before typing:
                    // no late write may replace the new owner's record.
                    let departing = app.pending_inputs.departing();
                    let entry = app.control_sends.entry_mut(&send.guard)?;
                    if entry.result.is_some() || entry.withdrawing() {
                        return None;
                    }
                    if departing && !entry.typing {
                        // Only a worker that actually stopped needs resuming.
                        // Keep its original deadline, launch and conversation.
                        if app.restart_preparing {
                            app.control_sends.parked.push(send);
                        }
                        return None;
                    }
                    if super::super::release_claim_after_result(&result) {
                        app.withdraw_detached(send.guard, result, cx).detach();
                        return None;
                    }
                    app.control_sends.finish(&send.guard, &result);
                    app.control_sends.snapshot().ok()
                })
                .ok()
                .flatten();
            if let Some(snapshot) = snapshot
                && cx
                    .background_executor()
                    .spawn(async move { snapshot.save() })
                    .await
                    .is_err()
            {
                log::warn!("could not save a detached send result");
            }
        })
        .detach();
    }

    /// Commit the transition after settling any tmux claim. The slow write
    /// can outlast a permission, prompt or pin, so run the usual checks again.
    pub(in crate::app::control_api) fn record_then_press(
        &mut self,
        mut typing: Typing,
        at: Option<i64>,
        deferred: Option<(Arc<ClaimSite>, DeferredClaim)>,
        cx: &mut Context<Self>,
    ) -> Task<CtlResult<Value>> {
        let Some(guard) = typing.send_guard.as_ref().filter(|guard| guard.detached) else {
            return self.control_press(typing, at, deferred, cx);
        };
        let sends = &mut self.control_sends;
        let mut prepare = || -> CtlResult<(Snapshot, Stage)> {
            sends.available()?;
            sends.check(guard, "admission")?;
            let entry = sends.entry_mut(guard).ok_or_else(cancelled)?;
            if !entry.recorded || entry.typing || entry.result.is_some() {
                return Err(cancelled());
            }
            entry.typing = true;
            let record = Arc::make_mut(entry.kept.as_mut().ok_or_else(cancelled)?);
            let wait = std::mem::replace(&mut record.stage, Stage::Typing);
            Ok((sends.snapshot()?, wait))
        };
        let (snapshot, wait) = match prepare() {
            Ok(prepared) => prepared,
            Err(error) => return Task::ready(Err(error)),
        };
        let guard = guard.clone();
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            cx.background_executor()
                .spawn(async move { snapshot.save() })
                .await?;
            if let Some(pin) = &mut typing.pin {
                pin.read = read_hook(&this, typing.iid, cx).await;
            }
            let pressed = this
                .update(cx, |app, cx| app.control_press(typing, at, deferred, cx))
                .map_err(|_| departing())?;
            let result = pressed.await;
            // A draft or question may have appeared during the save. Only
            // a definite refusal before the paste can return to the queue.
            if result.as_ref().is_err_and(super::can_keep_waiting) {
                let snapshot = this
                    .update(cx, |app, _| {
                        let sends = &mut app.control_sends;
                        sends.check(&guard, "admission")?;
                        let entry = sends.entry_mut(&guard).ok_or_else(cancelled)?;
                        let record = Arc::make_mut(entry.kept.as_mut().ok_or_else(cancelled)?);
                        record.stage = wait;
                        entry.typing = false;
                        sends.snapshot()
                    })
                    .map_err(|_| departing())??;
                cx.background_executor()
                    .spawn(async move { snapshot.save() })
                    .await?;
            }
            result
        })
    }

    fn withdraw_detached(
        &mut self,
        guard: PasteGuard,
        result: CtlResult<Value>,
        cx: &mut Context<Self>,
    ) -> Task<CtlResult<Value>> {
        let sends = &mut self.control_sends;
        let Some(entry) = sends.entry_mut(&guard) else {
            return Task::ready(Err(journal_error()));
        };
        if !entry.withdrawing() {
            let Some(record) = &mut entry.kept else {
                return Task::ready(Err(journal_error()));
            };
            Arc::make_mut(record).end(&result);
            // Another full save can settle this withdrawal even when its
            // own write fails. Never require a second cancellation to do so.
            sends
                .unresolved
                .push_back((sends.revision + 1, guard.clone()));
        }
        let snapshot = sends.snapshot();
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            if let Err(error) = cx
                .background_executor()
                .spawn(async move { snapshot?.save() })
                .await
            {
                log::warn!("could not confirm a detached send withdrawal");
                return Err(error);
            }
            this.update(cx, |app, _| {
                let sends = &mut app.control_sends;
                let entry = sends.entry_mut(&guard).ok_or_else(journal_error)?;
                // A retry can be completing an earlier timeout or refusal.
                let Some(Stage::Dropped { result }) =
                    entry.kept.as_ref().map(|record| &record.stage)
                else {
                    return Err(journal_error());
                };
                let key = entry.key.clone();
                let cancelled = result.code == Some(ErrorCode::Cancelled);
                let result = result.clone().into_result();
                sends.finish(&guard, &result);
                let mut status = sends.status(guard.pane, &key)?;
                status["cancelled"] = json!(cancelled);
                Ok(status)
            })
            .map_err(|_| journal_error())?
        })
    }

    pub(in crate::app::control_api) fn cancel_detached(
        &mut self,
        pane: Uuid,
        key: &str,
        cx: &mut Context<Self>,
    ) -> Answer {
        let sends = &mut self.control_sends;
        let mut status = match sends.status(pane, key) {
            Ok(row) => row,
            Err(error) => return Answer::Now(Err(error)),
        };
        let Some(attempt) = sends
            .keys
            .get(&pane)
            .filter(|_| status["state"] == "queued" || status["state"] == "uncertain")
            .and_then(|entries| entries.iter().find(|entry| entry.key == key))
            .map(|entry| entry.attempt)
        else {
            status["cancelled"] = json!(false);
            return Answer::Now(Ok(status));
        };
        let guard = PasteGuard {
            pane,
            attempt,
            binding: None,
            detached: true,
            keyed: true,
            deadline: None,
        };
        Answer::Saving(self.withdraw_detached(guard, Err(cancelled()), cx))
    }
}

#[cfg(test)]
mod tests {
    use super::{GuardedSend, JournalKey, Uuid, ctl, json};

    #[test]
    fn only_unexpired_conversation_waits_can_restart() {
        let pane = Uuid::new_v4();
        let mut record = json!({
            "pane":pane,"key":"mail","state":"queued","receipt":{},
            "send":{"queued_ms":1000,"expires_at":4000,"text":"message","restart_guard":"first"}
        });
        let read = |value, now| {
            serde_json::from_value::<JournalKey>(value)
                .unwrap()
                .restore(now)
                .unwrap()
        };
        let (_, restored) = read(record.clone(), 2000);
        assert_eq!(restored.unwrap().conversation.as_deref(), Some("first"));
        let (expired, request) = read(record.clone(), 4000);
        assert!(request.is_none());
        assert_eq!(expired.state(), ctl::SendState::Dropped);
        assert!(
            !serde_json::to_string(expired.kept.as_deref().unwrap())
                .unwrap()
                .contains("message")
        );
        record["send"]["launch_id"] = json!(Uuid::new_v4());
        assert!(read(record.clone(), 2000).1.is_none());
        record["send"]["launch_id"] = json!(null);
        record["send"]["restart_guard"] = json!(null);
        let (unbound, request) = read(record, 2000);
        assert!(request.is_none());
        let failure = unbound.result.unwrap().unwrap_err();
        assert_eq!(failure.reason.as_deref(), Some("conversation_unconfirmed"));
    }

    #[test]
    fn an_interrupted_paste_stays_used_through_a_second_restart() {
        let pane = Uuid::new_v4();
        // The fingerprint of "again" remains after the text is gone.
        let record: JournalKey = serde_json::from_value(json!({
            "pane":pane,"key":"mail","state":"typing",
            "text_hash":"b4c9e14061c2fd453b36700e3b0da008db2189c711ac629f0f583089164e267d"
        }))
        .unwrap();
        let (first, send) = record.restore(100).unwrap();
        assert!(send.is_none());
        let second = serde_json::to_value(first.kept.as_deref().unwrap()).unwrap();
        assert_eq!(second["state"], "done");
        let (entry, retry) = serde_json::from_value::<JournalKey>(second)
            .unwrap()
            .restore(200)
            .unwrap();
        assert!(retry.is_none());
        let mut ledger = super::ControlSends::default();
        ledger.keys.entry(pane).or_default().push_back(entry);
        let request = GuardedSend::new(
            pane,
            "again".into(),
            false,
            None,
            None,
            ctl::SendOptions {
                once: Some("mail".into()),
                ..Default::default()
            },
        );
        let receipt = ledger
            .reserve(&request, &muxel_core::Workspace::default())
            .expect("key still held")
            .unwrap();
        assert_eq!(receipt["duplicate"], true);
        assert_eq!(receipt["outcome"], "interrupted");
        assert!(receipt["sent"].is_null());
        assert!(receipt["pasted"].is_null());
    }
}
