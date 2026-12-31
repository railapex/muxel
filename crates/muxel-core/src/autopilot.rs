//! Auto-continue: nudge a stalled agent to keep going when its plan isn't done.
//!
//! Agents that lay out a multi-phase plan sometimes finish the first phase and
//! stop, waiting, even though the todo list still has unchecked items. This is the
//! pure, I/O-free brain behind the pane's **Auto** toggle: given what an agent
//! pane is doing and what's on its screen, it decides whether to type `continue`.
//!
//! Everything here is deterministic and unit-tested. The app (`muxel` crate)
//! samples each auto-enabled pane every tick, feeds its status and visible screen
//! to [`AutoContinue::step`], and acts on the returned [`AutoAction`]. No timers,
//! no I/O. The app reads the last turn only when another message is possible.

use chrono::{DateTime, Utc};
use serde_json::Value;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

/// What gets typed (then Enter) when the agent is nudged, unless the user has set
/// their own in Settings → General ([`crate::Settings::auto_continue_message`]).
pub const AUTO_CONTINUE_MESSAGE: &str = "continue";

/// The auto-continue message to save for what the user typed into the setting.
/// It is typed into the agent's prompt and followed by Enter, so a line break
/// inside it would submit half of it, and any other control character is a key
/// there: what they part is joined with spaces. Blank restores the default, since
/// an empty message would only press Enter on an empty prompt.
pub fn auto_continue_message(typed: &str) -> String {
    let joined = typed
        .split(char::is_control)
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if joined.is_empty() {
        AUTO_CONTINUE_MESSAGE.to_string()
    } else {
        joined
    }
}

/// A pane's own auto-continue message for what the user typed into its popup,
/// given the `default` from Settings. `None` means the pane follows the default:
/// a blank entry, or one that says the same as the default (the popup opens
/// pre-filled with it, so saving it untouched mustn't pin today's default to the
/// pane).
pub fn pane_auto_continue_message(typed: &str, default: &str) -> Option<String> {
    if typed.trim().is_empty() {
        return None;
    }
    let message = auto_continue_message(typed);
    (message != auto_continue_message(default)).then_some(message)
}

/// Whether a pane's saved message (`pane`) is its own rather than the `default`
/// from Settings — what the pane's **Auto** button marks with a `*` while it's on.
/// Compared as typed, since a default changed later can come to say the same thing.
pub fn has_own_auto_continue_message(pane: Option<&str>, default: &str) -> bool {
    pane.is_some_and(|message| auto_continue_message(message) != auto_continue_message(default))
}

/// Minimum gaps in ticks between retries while the agent makes no progress.
/// The app samples about once a second. Only a known limit or connection
/// failure keeps Auto on after the last retry.
pub const WAITS: [u32; 4] = [5, 30, 120, 600];

/// How long Auto waits for a limit or a lost connection to clear.
pub const HELD_TICKS: u32 = 24 * 60 * 60;

/// How many consecutive ticks the *whole visible screen* must be unchanged before
/// the pane counts as genuinely idle rather than mid-work.
///
/// This is the real "is it working?" test, and it doesn't depend on any status
/// marker: a working agent repaints every tick — a rotating spinner glyph,
/// streaming output — so its screen is never still, while a paused one is frozen.
/// Waiting for stillness is what stops auto-continue from firing over an agent that
/// is plainly busy but whose "working" marker muxel happened not to recognize.
/// ("Still" ignores digits — see [`screen_digest`] — so a lone ticking counter on
/// an otherwise idle screen doesn't masquerade as work.)
pub const STABLE_TICKS_REQUIRED: u32 = 3;

/// How many ticks Auto waits before it tells the user what it waits for.
pub const WAITING_TICKS: u32 = 60;

/// What an agent pane is doing, coarsened from its lifecycle status: the two
/// paused states (idle / finished-a-turn) collapse to one, since auto-continue
/// treats them alike.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneActivity {
    /// Generating or running tools — nothing to do but wait.
    Working,
    /// Waiting on a permission/approval prompt. Never auto-continued: it needs a
    /// real yes/no, and `continue` isn't an answer to it.
    Blocked,
    /// Idle or finished a turn, with nothing in the way of the message — the state a
    /// nudge acts on.
    Paused,
    /// Paused, with text in the input box that hasn't been sent, or muxel can't tell yet
    /// that there's none. The message would go out with it.
    Drafted,
    /// Paused, and muxel can't read an input box here. The agent may be asking something,
    /// have ended or still be starting.
    Boxless,
}

/// What an agent's input box holds, as far as muxel can read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoxSeen<'a> {
    /// Nothing but the agent's own suggestion.
    Empty,
    /// It looks empty, but something that went in may not be drawn yet.
    Settling,
    /// Text that hasn't been sent.
    Text(&'a str),
    /// There's no box that muxel can read. That's no empty one.
    Unread,
}

/// Whether an error explains what changed after Auto's last message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turn {
    /// No known error. Judge progress by the settled screen, as for a pane without a transcript.
    NoError,
    /// An ordinary API failure, subject to the normal retry limit.
    Failed,
    /// It has reached a limit or has no connection, so it can't go on for now.
    Held,
}

/// What the app should do with a pane this tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoAction {
    /// Leave it alone.
    None,
    /// Type [`AUTO_CONTINUE_MESSAGE`] and press Enter.
    Continue,
    /// Find out what the agent did after the last message, and say so with
    /// [`AutoContinue::judge`]. The number stands for the screen that it's about.
    Look(u64),
    /// The last messages brought no work, so the next ones come further apart. Still on.
    /// The app tells the user, once until the agent works again.
    Slowing,
    /// It has waited for a while on an agent that doesn't have the keyboard in tmux. Still
    /// on. The app tells the user, once until the agent has it back.
    WaitsForKeyboard,
    /// It has waited for a while on text in the input box. Still on. The app tells the
    /// user, once until the agent works again.
    WaitsForText,
    /// The same, while muxel can't read an input box.
    WaitsForBox,
    /// Auto-continue disarmed itself: message after message brought no work. The app
    /// tells the user and clears the toggle.
    StopStalled,
    /// Auto-continue disarmed itself: the agent says it has finished / has nothing
    /// left it can do. Nudging further just produces another "nothing to do" reply,
    /// so it stops. The app tells the user and clears the toggle.
    StopDone,
}

/// A message and the conversation in which Auto typed it.
#[derive(Clone, Debug)]
pub struct AutoMessage {
    pub text: String,
    pub sent: DateTime<Utc>,
    pub binding: u64,
}

/// Per-pane auto-continue state. Runtime-only (never persisted): arming an agent
/// to keep itself going is not something to silently resume on a fresh launch.
#[derive(Clone, Debug, Default)]
pub struct AutoContinue {
    /// Whether the pane's Auto toggle is on.
    pub enabled: bool,
    /// Screen digest last tick, to notice repaints (the stillness signal).
    last_screen: Option<u64>,
    /// Consecutive ticks the screen has been unchanged (see [`STABLE_TICKS_REQUIRED`]).
    stable_ticks: u32,
    /// The screen digest at the last nudge. Only a *change* from this can be work: an
    /// agent that repeats itself verbatim is getting nowhere, whatever it does.
    last_nudge_screen: Option<u64>,
    /// How many messages the agent has got since it last worked.
    sent: u32,
    /// Ticks since the last of them, and since the first.
    since_last: u32,
    since_first: u32,
    message: Option<AutoMessage>,
    /// The settled screen that the app was asked about ([`AutoAction::Look`]).
    looking: Option<u64>,
    /// What it found there, and at which tick after the message.
    seen: Option<(u64, u32, Turn)>,
    /// Whether the agent can't go on for now ([`Turn::Held`]).
    held: bool,
    /// Whether the user knows that the messages come further apart.
    told_slowing: bool,
    /// For how many ticks the agent has waited without the keyboard.
    keyless_ticks: u32,
    /// Whether the user was told of that.
    keyless_told: bool,
    /// Whether the last screen that could be read had work left. `None` when the agent has
    /// done something since.
    work_left: Option<bool>,
    /// What hasn't been sent: the text in the input box, or how much was typed where muxel
    /// can't read one. Blank while it can't tell yet that there's nothing.
    unsent: Option<String>,
    /// Whether muxel has read an input box here. Then it's Claude or Codex, whatever the
    /// pane was started with.
    box_read: bool,
    /// For how many ticks there has been no box to read, with work left.
    boxless_ticks: u32,
    /// What the user was told that it waits for: this `unsent`, or `None` for a box that
    /// muxel can read.
    told: Option<Option<String>>,
}

impl AutoContinue {
    /// Turn auto-continue on, ready to fire on the next pause with work left.
    pub fn enable(&mut self) {
        *self = Self {
            enabled: true,
            ..Self::default()
        };
    }

    /// Turn it off and forget everything.
    pub fn disable(&mut self) {
        *self = Self::default();
    }

    /// Drop everything known about the agent and its screen, while leaving the on/off
    /// state untouched.
    ///
    /// Call this whenever the pane's terminal is replaced under it — a restart, or
    /// a remote reattach that replays the old scrollback. Without it, the fresh
    /// screen is compared against the dead terminal's, so `continue`
    /// can fire again for work the agent already did. After it, the new
    /// terminal is judged from scratch: it must settle, then it nudges at most once
    /// for the current state.
    pub fn rebaseline(&mut self) {
        if self.enabled {
            self.enable();
        }
    }

    /// A tick in which something else in tmux has the keyboard, such as a split or copy mode.
    /// Nothing is typed then, and the screen counts as still only from when the agent has it
    /// back. That can last, so the user is told if there's work left, or if muxel can't tell.
    /// `waiting` is whether the agent is paused, and `screen` what it shows, if that's in sight.
    pub fn without_keyboard(&mut self, waiting: bool, screen: Option<&str>) -> AutoAction {
        if !self.enabled {
            return AutoAction::None;
        }
        self.count_tick();
        self.last_screen = None;
        self.stable_ticks = 0;
        if !waiting {
            self.keyless_ticks = 0;
            self.work_left = None;
            return AutoAction::None;
        }
        if let Some(screen) = screen {
            self.work_left = Some(has_work(screen));
        }
        if self.work_left == Some(false) {
            return AutoAction::None;
        }
        self.keyless_ticks = self.keyless_ticks.saturating_add(1);
        // One who knows already that it waits here for something isn't told of this, too.
        if self.keyless_told || self.told.is_some() || self.keyless_ticks < WAITING_TICKS {
            return AutoAction::None;
        }
        self.keyless_told = true;
        AutoAction::WaitsForKeyboard
    }

    /// What a paused agent's input box makes of its state. `typed` is for an agent whose box
    /// muxel can't read: the input revision if text was typed there since the last Enter.
    /// `None` for Claude, Codex, and a shell or host that they can be started from.
    pub fn paused(&mut self, seen: BoxSeen<'_>, typed: Option<Option<u64>>) -> PaneActivity {
        self.box_read |= seen != BoxSeen::Unread;
        let typed = typed.filter(|_| !self.box_read);
        let unsent = match (seen, typed) {
            (BoxSeen::Text(text), _) => Some(text.to_owned()),
            (BoxSeen::Settling, _) => Some(String::new()),
            (BoxSeen::Unread, Some(Some(revision))) => Some(revision.to_string()),
            (BoxSeen::Empty | BoxSeen::Unread, _) => None,
        };
        if self.unsent != unsent {
            // [`Self::step`] isn't shown what's in the box, but nobody is still there.
            self.unsent = unsent;
            self.stable_ticks = 0;
        }
        match (seen, typed) {
            _ if self.unsent.is_some() => PaneActivity::Drafted,
            (BoxSeen::Unread, None) => PaneActivity::Boxless,
            _ => PaneActivity::Paused,
        }
    }

    /// The same while the agent works. In a shell any output looks like work, such as a clock
    /// on the screen, and that ends no wait. What does is a box that can be read again, with
    /// something else in it: the next wait is told again.
    pub fn working(&mut self, seen: BoxSeen<'_>, typed: Option<Option<u64>>) -> PaneActivity {
        match self.paused(seen, typed) {
            PaneActivity::Boxless => {}
            PaneActivity::Drafted if self.told.as_ref() == Some(&self.unsent) => {}
            _ => {
                self.boxless_ticks = 0;
                self.told = None;
            }
        }
        PaneActivity::Working
    }

    /// Whether muxel has read an input box here.
    pub fn box_read(&self) -> bool {
        self.box_read
    }

    /// Even before the first readable box, a custom launcher can show a
    /// plan or a purchase choice. Check before typing and again before Enter.
    pub fn needs_box(&self, screen: &str) -> bool {
        self.box_read()
            || self.held()
            || crate::control::cursor_on_a_choice(screen)
            || limit_on_screen(screen)
    }

    /// `action` once it has waited long enough, and only once.
    fn tell(&mut self, waited: u32, action: AutoAction) -> AutoAction {
        if self.told.is_some() || waited < WAITING_TICKS {
            return AutoAction::None;
        }
        self.told = Some(self.unsent.clone());
        action
    }

    /// Note what the app types for [`AutoAction::Continue`], and when.
    pub fn note_message(&mut self, text: String, sent: DateTime<Utc>, binding: u64) {
        self.message = Some(AutoMessage {
            text,
            sent,
            binding,
        });
    }

    /// The last message that was typed in this conversation.
    pub fn last_message(&self) -> Option<&AutoMessage> {
        self.message.as_ref()
    }

    /// An in-place conversation switch invalidates both a saved answer and
    /// one still being read. It doesn't count as progress on the task.
    pub fn observe_binding(&mut self, binding: u64) {
        if self.message.as_ref().is_some_and(|m| m.binding != binding) {
            self.message = None;
            self.looking = None;
            self.seen = None;
            self.held = false;
            self.last_screen = None;
        }
    }

    /// Whether the agent can't go on for now.
    pub fn held(&self) -> bool {
        self.held
    }

    /// Say what the agent did, as [`AutoAction::Look`] asked for `screen`. Ignored once
    /// that's no longer what's asked.
    pub fn judge(&mut self, screen: u64, turn: Turn) {
        if self.looking != Some(screen) {
            return;
        }
        self.looking = None;
        self.seen = Some((screen, self.since_last, turn));
        self.held = turn == Turn::Held;
    }

    fn count_tick(&mut self) {
        if self.sent > 0 {
            self.since_last = self.since_last.saturating_add(1);
            self.since_first = self.since_first.saturating_add(1);
        }
    }

    /// Decide what to do with the pane this tick, given what it's doing and the
    /// text on its `screen`, without what's in an input box that muxel can read: nobody
    /// has said that yet. Advances the internal state (stillness, waits).
    ///
    /// Two ideas do the work, neither leaning on a status marker being recognized:
    ///
    /// - **Is it idle?** — the whole screen must hold still for
    ///   [`STABLE_TICKS_REQUIRED`] ticks. A working agent repaints (spinner,
    ///   elapsed counter) every tick, so it never settles; this is what keeps a
    ///   nudge from landing on a busy agent even when muxel misreads its status.
    /// - **Should it nudge again?** — at once if the agent worked after the last
    ///   message ([`Turn`]). If it didn't, the messages come further and further apart
    ///   ([`WAITS`]) and end, unless a limit or a lost connection holds it up. The app
    ///   looks that up only once the pane has settled, so an agent that errors out and
    ///   re-pauses in under a tick is noticed as well.
    pub fn step(&mut self, activity: PaneActivity, screen: &str) -> AutoAction {
        if !self.enabled {
            return AutoAction::None;
        }
        self.count_tick();
        self.keyless_ticks = 0;
        self.keyless_told = false;
        self.work_left = (activity != PaneActivity::Working).then(|| has_work(screen));

        // Track screen stillness every tick, whatever the status.
        let digest = screen_digest(screen);
        if self.last_screen == Some(digest) {
            self.stable_ticks = self.stable_ticks.saturating_add(1);
        } else {
            self.stable_ticks = 0;
            self.last_screen = Some(digest);
        }

        match activity {
            PaneActivity::Working | PaneActivity::Blocked => return AutoAction::None,
            PaneActivity::Boxless => {
                // Something else can move on the screen all the while, such as a clock.
                if has_work(screen) {
                    self.boxless_ticks = self.boxless_ticks.saturating_add(1);
                }
                return self.tell(self.boxless_ticks, AutoAction::WaitsForBox);
            }
            PaneActivity::Drafted => {
                self.boxless_ticks = 0;
                // Somebody who's still writing isn't told.
                if !has_work(screen) {
                    return AutoAction::None;
                }
                return self.tell(self.stable_ticks, AutoAction::WaitsForText);
            }
            PaneActivity::Paused => {
                self.boxless_ticks = 0;
                self.told = None;
            }
        }
        // Act only on a pane that is both reported paused (not Working, and never a
        // Blocked permission prompt) AND has stopped repainting — a working agent
        // fails the stillness test even if its status was misclassified.
        if self.stable_ticks < STABLE_TICKS_REQUIRED {
            return AutoAction::None;
        }
        // The agent explicitly says it's out of work it can do — stop, rather than
        // nudge a "there's nothing further I can do" reply into producing another,
        // reworded, forever. Only after we've actually been nudging (so enabling Auto
        // on an already-finished pane just stays quietly idle, ready if work appears).
        if looks_finished(screen) {
            if self.last_nudge_screen.is_some() {
                self.disable();
                return AutoAction::StopDone;
            }
            return AutoAction::None;
        }
        if !should_continue(screen) {
            return AutoAction::None; // the plan looks done and it isn't asking
        }

        if let Some(action) = self.after_the_last_message(digest) {
            return action;
        }
        self.last_nudge_screen = Some(digest);
        // The agent gets a moment to answer, even if nothing on the screen changes.
        self.stable_ticks = 0;
        self.seen = None;
        self.looking = None;
        self.since_last = 0;
        self.sent += 1;
        AutoAction::Continue
    }

    /// What there is to do before the next message, on the settled screen `digest`.
    /// `None` once it's due.
    fn after_the_last_message(&mut self, digest: u64) -> Option<AutoAction> {
        let last = self.sent.checked_sub(1)?;
        let wait = WAITS[(last as usize).min(WAITS.len() - 1)];
        let due = self.since_last >= wait;
        let turn = match self.seen {
            // Before the next message it looks again, in case the agent has worked since.
            Some((screen, at, turn))
                if screen == digest && (!due || self.since_last - at <= WAITS[0]) =>
            {
                turn
            }
            _ if self.looking == Some(digest) => return Some(AutoAction::None),
            _ => {
                self.looking = Some(digest);
                return Some(AutoAction::Look(digest));
            }
        };
        // New analysis is progress even without a tool. A different error
        // isn't. Only progress gives the agent a fresh set of retries.
        if turn == Turn::NoError && self.last_nudge_screen != Some(digest) {
            self.sent = 0;
            self.since_first = 0;
            self.told_slowing = false;
            return None;
        }
        // A limit permits more attempts, on the same clock. Switching
        // between a limit and an ordinary error never buys more time.
        let exhausted = self.sent as usize > WAITS.len() && self.since_last >= WAITS[1];
        if self.since_first >= HELD_TICKS || (turn != Turn::Held && exhausted) {
            self.disable();
            return Some(AutoAction::StopStalled);
        }
        if wait >= WAITS[2] && !self.told_slowing {
            self.told_slowing = true;
            return Some(AutoAction::Slowing);
        }
        (!due).then_some(AutoAction::None)
    }
}

/// Whether `words` begin like the lines in which Claude and Codex say that a limit has
/// been reached or that Claude has no connection. Only the beginning counts: an agent
/// can also quote them.
fn says_held(words: &str) -> bool {
    let words = words.replace('’', "'");
    words
        .strip_prefix("You've hit your ")
        .is_some_and(|rest| rest.contains("limit"))
        || words.starts_with("API Error: Can't reach the API server")
}

/// What Claude did after `message`, which was typed at `since`, from its session file
/// (or the end of it). Fall back to the screen if the message or answer is
/// missing, or a later prompt has superseded the turn.
pub fn turn_in_claude_transcript(jsonl: &str, message: &str, since: DateTime<Utc>) -> Option<Turn> {
    // A slash command is kept as its name.
    let command = format!(
        "<command-name>{}</command-name>",
        message.split_whitespace().next()?
    );
    let is_message = |text: &str| text.trim() == message.trim() || text.contains(&command);
    let mut found = false;
    let mut turn = None;
    for line in jsonl.lines() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let flag = |name: &str| entry[name].as_bool() == Some(true);
        if flag("isSidechain") || flag("isMeta") {
            continue;
        }
        let content = &entry["message"]["content"];
        let blocks = || content.as_array().into_iter().flatten();
        match entry["type"].as_str() {
            Some("user") if crate::readaloud::claude_prompt(content) => {
                if found {
                    return None;
                }
                let typed = entry["timestamp"]
                    .as_str()
                    .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
                    .is_some_and(|at| at >= since);
                found = typed
                    && (content.as_str().is_some_and(is_message)
                        || blocks().any(|block| block["text"].as_str().is_some_and(is_message)));
            }
            Some("assistant") if found => {
                for block in blocks() {
                    match block["type"].as_str() {
                        Some("tool_use" | "server_tool_use") => turn = Some(Turn::NoError),
                        Some("text") => {
                            turn = Some(if !flag("isApiErrorMessage") {
                                Turn::NoError
                            } else if block["text"].as_str().is_some_and(says_held) {
                                Turn::Held
                            } else {
                                Turn::Failed
                            });
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    turn
}

/// What an agent did after the last message, as far as its screen (or the end of its
/// buffer) tells.
pub fn turn_on_screen(screen: &str) -> Turn {
    match crate::readaloud::last_words(screen) {
        Some(words) if says_held(&words) => Turn::Held,
        Some(words) if words.starts_with("API Error:") => Turn::Failed,
        _ => Turn::NoError,
    }
}

/// Whether a line on `screen` says that a limit has been reached or that Claude has no
/// connection. Without an input box beside it, there can be a choice about it, such as to
/// buy more, which Auto must never answer.
fn limit_on_screen(screen: &str) -> bool {
    let lines: Vec<&str> = screen.lines().collect();
    (0..lines.len()).any(|at| says_held(&crate::readaloud::first_words(&lines[at..])))
}

/// Hash the screen — for both stillness and progress — **ignoring ASCII digits**.
///
/// A paused agent's screen can still carry a live counter — an elapsed-time
/// readout, a "2 shells still running" timer — that ticks every second. Counting
/// those digits would make the screen look like it's always changing, i.e. always
/// working, so an idle agent would never be nudged (exactly the "phase completed
/// but it didn't continue" case) and no two nudges would ever compare equal.
/// Digits are the only thing dropped: letters, punctuation, and crucially a
/// rotating spinner glyph are all kept, so genuine activity still reads as
/// activity and a busy agent is still left alone.
fn screen_digest(screen: &str) -> u64 {
    let mut h = DefaultHasher::new();
    for c in screen.chars().filter(|c| !c.is_ascii_digit()) {
        c.hash(&mut h);
    }
    h.finish()
}

/// Whether the screen shows a todo list with unfinished work: an `N pending`
/// summary with N ≥ 1, or at least one empty checkbox. Deliberately narrow — a
/// bare word like "pending" in prose must not trip it, so only the numeric
/// summary and the checkbox glyphs count.
pub fn has_pending_tasks(screen: &str) -> bool {
    if count_before(screen, "pending").is_some_and(|n| n >= 1) {
        return true;
    }
    screen.chars().any(is_empty_checkbox)
}

/// Phrases an agent uses when it *voluntarily* stops mid-task to check in — a
/// "shall I keep going?" moment, or a soft "I'd hold here, but I could do X" that
/// offers more work. Seeing one is reason to nudge even with no todo list on
/// screen, since the agent has plainly parked something it could still do. Matched
/// case-insensitively. These express *willingness*, the opposite of the *inability*
/// in [`DONE_PHRASES`]; and since a finished screen is caught first (see
/// [`AutoContinue::step`]), a completion message that happens to say "hold" still
/// stops rather than being mistaken for one of these offers.
const CHECKPOINT_PHRASES: &[&str] = &[
    "pause here",
    "hold here",
    "shall i continue",
    "should i continue",
    "shall i proceed",
    "should i proceed",
    "want me to continue",
    "want me to proceed",
    "unless you want",
    "unless you'd like",
    "if you want me to",
    "if you'd like me to",
];

/// Whether the agent has stopped to ask (or recommend) whether to keep going —
/// e.g. "My recommendation is to pause here." or "Shall I continue?".
pub fn is_checkpoint_pause(screen: &str) -> bool {
    let lower = screen.to_lowercase();
    CHECKPOINT_PHRASES.iter().any(|p| lower.contains(p))
}

/// Phrases that mean the agent has run out of work it can responsibly do — it's
/// finished, or holding for the user to unblock it. These express *inability* or
/// *completion* ("nothing further I can do", "no responsible work left"), which is
/// the opposite of a check-in's *willingness* ("want me to keep going?"), so the
/// two don't overlap: a paused agent is either offering to continue or declaring
/// it's done. Matched case-insensitively.
const DONE_PHRASES: &[&str] = &[
    "no responsible work left",
    "no work left",
    "nothing left to do",
    "nothing left for me",
    "nothing more to do",
    "nothing more i can do",
    "nothing further i can",
    "nothing further to do",
    "nothing else i can do",
    "nothing i can responsibly do",
];

/// Whether the agent says it has nothing left it can do (finished, or blocked and
/// holding for the user) — the signal to stop nudging rather than loop on it.
pub fn looks_finished(screen: &str) -> bool {
    let lower = screen.to_lowercase();
    DONE_PHRASES.iter().any(|p| lower.contains(p))
}

/// Whether an idle pane's screen is one auto-continue should act on: either a
/// todo list with work left, or the agent explicitly checking in about continuing.
fn should_continue(screen: &str) -> bool {
    has_pending_tasks(screen) || is_checkpoint_pause(screen)
}

/// Whether there's something that waiting holds up.
fn has_work(screen: &str) -> bool {
    !looks_finished(screen) && should_continue(screen)
}

/// Empty (unchecked) todo-box glyphs an agent might render.
fn is_empty_checkbox(c: char) -> bool {
    matches!(c, '☐' | '⬜' | '▢' | '◻' | '◽' | '□')
}

/// Parse the number immediately before `word`, e.g. `count_before("+1 pending", "pending") == Some(1)`.
/// Skips whitespace between the number and the word; stops at the first non-digit.
fn count_before(hay: &str, word: &str) -> Option<u32> {
    let idx = hay.find(word)?;
    let digits: String = hay[..idx]
        .chars()
        .rev()
        .skip_while(|c| c.is_whitespace())
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if digits.is_empty() {
        return None;
    }
    digits.chars().rev().collect::<String>().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::{
        AUTO_CONTINUE_MESSAGE, AutoAction, AutoContinue, BoxSeen, PaneActivity,
        STABLE_TICKS_REQUIRED, Turn, WAITING_TICKS, auto_continue_message,
        has_own_auto_continue_message, has_pending_tasks, is_checkpoint_pause, limit_on_screen,
        looks_finished, pane_auto_continue_message, turn_in_claude_transcript, turn_on_screen,
    };
    use chrono::{DateTime, Duration, Utc};
    use serde_json::{Value, json};

    #[test]
    fn only_a_pane_message_unlike_the_default_counts_as_its_own() {
        assert!(has_own_auto_continue_message(
            Some("finish phase 3"),
            "continue"
        ));
        // Following Settings, or saying what Settings says, is not its own.
        assert!(!has_own_auto_continue_message(None, "continue"));
        assert!(!has_own_auto_continue_message(
            Some("keep going"),
            "keep going"
        ));
        // Compared the way it is typed: line breaks and padding don't matter.
        assert!(!has_own_auto_continue_message(
            Some(" keep\n going "),
            "keep going"
        ));
    }

    #[test]
    fn a_pane_message_overrides_only_when_it_differs_from_the_default() {
        assert_eq!(
            pane_auto_continue_message("finish phase 3\nthen stop", "continue"),
            Some("finish phase 3 then stop".to_string())
        );
        // Saving the pre-filled default, or clearing the field, follows Settings.
        assert_eq!(pane_auto_continue_message("  continue ", "continue"), None);
        assert_eq!(pane_auto_continue_message("", "keep going"), None);
        assert_eq!(pane_auto_continue_message(" \n ", "keep going"), None);
        // "continue" is an override once the default says something else.
        assert_eq!(
            pane_auto_continue_message("continue", "keep going"),
            Some("continue".to_string())
        );
    }

    #[test]
    fn auto_continue_message_is_one_line_and_never_blank() {
        assert_eq!(
            auto_continue_message("  keep going, next phase  "),
            "keep going, next phase"
        );
        // A line break would press Enter mid-message.
        assert_eq!(
            auto_continue_message("continue\n  with phase 2\r\n"),
            "continue with phase 2"
        );
        // So would a lone return, and Escape is a key of its own.
        assert_eq!(
            auto_continue_message("continue\rwith\tphase 2\u{1b}"),
            "continue with phase 2"
        );
        for blank in ["", "   ", "\n\n"] {
            assert_eq!(auto_continue_message(blank), AUTO_CONTINUE_MESSAGE);
        }
    }

    // A todo panel like the one Claude renders, mid-plan.
    const MID_PLAN: &str = "\
Boogieing…
  ☐ Phase 2: Items, NPC services, alchemy
  ☐ Phase 3: Player economy (trade/stalls)
  … +1 pending, 5 completed
";
    // The same plan, one phase further along.
    const PROGRESSED: &str = "\
Boogieing…
  ☐ Phase 3: Player economy (trade/stalls)
  … +0 pending, 6 completed
";
    const ALL_DONE: &str = "\
Wrapped up.
  ☑ Phase 6: Social extras
  0 pending, 6 completed
";

    #[test]
    fn pending_is_detected_from_count_or_checkbox() {
        assert!(has_pending_tasks(MID_PLAN));
        // Checkbox alone, no summary.
        assert!(has_pending_tasks("  ☐ do the thing"));
        // Numeric summary alone, no glyph.
        assert!(has_pending_tasks("3 pending, 1 completed"));
    }

    #[test]
    fn a_finished_plan_and_bare_prose_do_not_count() {
        assert!(!has_pending_tasks(ALL_DONE));
        assert!(!has_pending_tasks("0 pending, 6 completed"));
        // The word in prose, with no number and no checkbox, must not trip it.
        assert!(!has_pending_tasks("the payment is pending confirmation"));
        assert!(!has_pending_tasks(""));
    }

    /// Hold the pane paused on one unchanging screen until it acts (clearing the
    /// stillness gate), or `None` if it never does within a generous window. Nothing but
    /// the screen tells what the agent did.
    fn nudge_after_settling(a: &mut AutoContinue, screen: &str) -> AutoAction {
        nudge_after_reply(a, screen, Turn::NoError)
    }

    fn nudge_after_reply(a: &mut AutoContinue, screen: &str, turn: Turn) -> AutoAction {
        for _ in 0..2 * (super::STABLE_TICKS_REQUIRED + 1) {
            match a.step(PaneActivity::Paused, screen) {
                AutoAction::None => {}
                AutoAction::Look(screen) => a.judge(screen, turn),
                act => return act,
            }
        }
        AutoAction::None
    }

    #[test]
    fn disabled_does_nothing() {
        let mut a = AutoContinue::default();
        for _ in 0..10 {
            assert_eq!(a.step(PaneActivity::Paused, MID_PLAN), AutoAction::None);
        }
    }

    #[test]
    fn settles_before_the_first_nudge() {
        let mut a = AutoContinue::default();
        a.enable();
        // The screen must hold still first; only then does it fire.
        for _ in 0..super::STABLE_TICKS_REQUIRED {
            assert_eq!(a.step(PaneActivity::Paused, MID_PLAN), AutoAction::None);
        }
        assert_eq!(a.step(PaneActivity::Paused, MID_PLAN), AutoAction::Continue);
        // Same still screen, now cooling down → no repeat.
        assert_eq!(a.step(PaneActivity::Paused, MID_PLAN), AutoAction::None);
    }

    #[test]
    fn a_working_agent_is_never_nudged() {
        // The over-fire bug: the agent is plainly busy — its spinner glyph rotates
        // every tick — but muxel misread the status as Paused and the todo list has
        // pending work. It must NOT nudge, because the screen never holds still.
        // (The rotating glyph is a non-digit change, so it survives the digit-blind
        // stillness test that ignores the elapsed-seconds counter beside it.)
        let spinner = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
        let mut a = AutoContinue::default();
        a.enable();
        for t in 0..30 {
            let g = spinner[t % spinner.len()];
            let screen = format!("{MID_PLAN}\n✳ Implementing… ({t}s) {g}");
            assert_eq!(a.step(PaneActivity::Paused, &screen), AutoAction::None);
        }
        assert!(a.enabled);
    }

    #[test]
    fn an_idle_agent_with_a_ticking_background_timer_is_still_nudged() {
        // The "phase completed but it didn't continue" case: the turn has ended
        // (status Done) with pending tasks, but a background "N shells still running"
        // elapsed counter ticks every second. Only digits change, so the pane counts
        // as still and gets nudged — a live timer must not read as the agent working.
        let mut a = AutoContinue::default();
        a.enable();
        let mut fired = false;
        for t in 10..40 {
            let screen = format!("{MID_PLAN}\nSautéed for 11m {t}s · 2 shells still running");
            if a.step(PaneActivity::Paused, &screen) == AutoAction::Continue {
                fired = true;
                break;
            }
        }
        assert!(
            fired,
            "an idle agent behind a ticking timer should still be nudged"
        );
    }

    #[test]
    fn a_permission_prompt_is_never_answered() {
        // A Blocked prompt sits perfectly still, so it clears the stillness gate —
        // but `continue` is not a yes/no, so it must never be typed at one.
        let mut a = AutoContinue::default();
        a.enable();
        for _ in 0..super::STABLE_TICKS_REQUIRED + 5 {
            assert_eq!(a.step(PaneActivity::Blocked, MID_PLAN), AutoAction::None);
        }
    }

    /// What Auto does in five times the ticks that it waits for the keyboard.
    fn told_without_keyboard(a: &mut AutoContinue, screen: Option<&str>) -> Vec<AutoAction> {
        (0..5 * WAITING_TICKS)
            .map(|_| a.without_keyboard(true, screen))
            .filter(|action| *action != AutoAction::None)
            .collect()
    }

    #[test]
    fn a_wait_for_the_keyboard_is_told_once_until_the_agent_has_it_back() {
        // In sight beside a split, and covered: by copy mode, a window or a zoomed split.
        for screen in [Some(MID_PLAN), None] {
            let mut a = AutoContinue::default();
            a.enable();
            for _ in 0..2 {
                assert_eq!(nudge_after_settling(&mut a, MID_PLAN), AutoAction::Continue);
                for _ in 1..WAITING_TICKS {
                    assert_eq!(a.without_keyboard(true, screen), AutoAction::None);
                }
                assert_eq!(
                    told_without_keyboard(&mut a, screen),
                    [AutoAction::WaitsForKeyboard]
                );
                assert!(a.enabled);
                a.step(PaneActivity::Working, PROGRESSED);
            }
        }
    }

    #[test]
    fn a_wait_for_the_keyboard_that_holds_nothing_up_is_not_told() {
        let mut a = AutoContinue::default();
        assert_eq!(told_without_keyboard(&mut a, Some(MID_PLAN)), []);
        a.enable();
        a.step(PaneActivity::Paused, ALL_DONE);
        assert_eq!(told_without_keyboard(&mut a, Some(ALL_DONE)), []);
        assert_eq!(told_without_keyboard(&mut a, None), []);
        // While it works or asks, the pane says so itself.
        for _ in 0..5 * WAITING_TICKS {
            assert_eq!(a.without_keyboard(false, Some(MID_PLAN)), AutoAction::None);
        }
        // What it did there, nobody has seen.
        assert_eq!(
            told_without_keyboard(&mut a, None),
            [AutoAction::WaitsForKeyboard]
        );
    }

    #[test]
    fn a_finished_agent_stops_the_loop_even_while_rewording() {
        // Screenshot: the agent has run out of work it can do and keeps rewording
        // "there's nothing further I can do" every time it's nudged. The screen
        // changes each turn, so screen-change progress alone would loop forever —
        // the completion language is what stops it.
        assert!(looks_finished(
            "Holding — nothing has changed. Without one of those there's no responsible work left for me to do."
        ));
        assert!(looks_finished(
            "Still holding; otherwise there's nothing further I can responsibly do here."
        ));
        // A "want me to keep going?" check-in is willingness, not completion.
        assert!(!looks_finished("Want me to take on the mount visual next?"));

        let mut a = AutoContinue::default();
        a.enable();
        // First nudge on a normal pending screen.
        assert_eq!(nudge_after_settling(&mut a, MID_PLAN), AutoAction::Continue);
        // The agent replies that it's done — auto stops rather than nudging the
        // reworded "nothing further" replies forever.
        let done = "There's no responsible work left for me to do.";
        assert_eq!(nudge_after_settling(&mut a, done), AutoAction::StopDone);
        assert!(
            !a.enabled,
            "it should turn itself off when the agent is done"
        );
    }

    #[test]
    fn responsive_check_ins_keep_going_when_the_todo_counts_hold() {
        // The screenshot case: every remaining task is blocked on the user, so the
        // agent keeps answering with fresh analysis and a "want me to take on X?"
        // without any checkbox moving. Different screen each time = real responses,
        // so it must keep nudging rather than give up as an old todo-count guard did.
        let topics = [
            "storage", "alchemy", "trade", "pets", "pvp", "guilds", "cash",
        ];
        let mut a = AutoContinue::default();
        a.enable();
        assert_eq!(nudge_after_settling(&mut a, MID_PLAN), AutoAction::Continue);
        let message = entry("user", 0, json!("continue"));
        for topic in topics.iter().cycle().take(20) {
            // Same pending todos (MID_PLAN), different message body each round.
            let reply = format!("Roadmap: want me to take on {topic} next?");
            let jsonl = format!("{message}\n{}", said(1, &reply));
            let turn = turn_in_claude_transcript(&jsonl, "continue", at(0)).unwrap();
            let screen = format!("{MID_PLAN}\n{reply}");
            assert_eq!(
                nudge_after_reply(&mut a, &screen, turn),
                AutoAction::Continue
            );
        }
        assert!(a.enabled, "a responsive agent must not be given up on");
    }

    #[test]
    fn refires_after_progress_but_only_once_the_new_state_settles() {
        // Fixes "it only typed continue once": after a nudge the agent produces a
        // new screen and re-pauses, without muxel ever catching a Working sample.
        // The changed screen earns another nudge — once it has settled.
        let mut a = AutoContinue::default();
        a.enable();
        assert_eq!(nudge_after_settling(&mut a, MID_PLAN), AutoAction::Continue);
        assert_eq!(
            nudge_after_settling(&mut a, PROGRESSED),
            AutoAction::Continue
        );
    }

    #[test]
    fn a_checkpoint_pause_is_continued_even_without_a_todo_list() {
        // The agent voluntarily stopped to check in.
        assert!(is_checkpoint_pause(
            "My recommendation is to pause here.\nfollow-up ideas to consider…"
        ));
        assert!(is_checkpoint_pause("Done with that. Shall I continue?"));
        assert!(is_checkpoint_pause("WANT ME TO PROCEED with the refactor?"));
        // A soft hold that still offers more work is a check-in, not a stop — and it
        // must NOT read as finished, since it isn't declaring inability.
        let soft_hold = "I'd hold here unless you want that scaled run.";
        assert!(is_checkpoint_pause(soft_hold));
        assert!(!looks_finished(soft_hold));
        // Ordinary prose (and a completion sign-off) must not trip it.
        assert!(!is_checkpoint_pause(
            "This section is about something else."
        ));
        assert!(!is_checkpoint_pause(
            "All phases complete. Let me know if you need anything."
        ));

        let mut a = AutoContinue::default();
        a.enable();
        let screen = "My recommendation is to pause here.\nfollow-up ideas…";
        assert_eq!(nudge_after_settling(&mut a, screen), AutoAction::Continue);
    }

    #[test]
    fn rebaseline_re_arms_a_replaced_terminal_without_flipping_the_toggle() {
        let mut a = AutoContinue::default();
        a.enable();
        // Settle and fire once, leaving it waiting to retry on this screen.
        assert_eq!(nudge_after_settling(&mut a, MID_PLAN), AutoAction::Continue);

        // The terminal is replaced (a remote reattach). Re-baseline: it must forget
        // the old screen and start settling the new one from scratch — so the first
        // few ticks on the replayed scrollback do NOT immediately re-fire.
        a.rebaseline();
        assert!(a.enabled, "the Auto toggle must stay on across a reattach");
        for _ in 0..super::STABLE_TICKS_REQUIRED {
            assert_eq!(a.step(PaneActivity::Paused, MID_PLAN), AutoAction::None);
        }
        // Then exactly one nudge for the reattached state.
        assert_eq!(a.step(PaneActivity::Paused, MID_PLAN), AutoAction::Continue);

        // On a pane where Auto is off, re-baselining leaves it off.
        let mut off = AutoContinue::default();
        off.rebaseline();
        assert!(!off.enabled);
    }

    #[test]
    fn a_finished_plan_is_left_alone() {
        let mut a = AutoContinue::default();
        a.enable();
        // Settles, but there's nothing pending → never nudged.
        for _ in 0..super::STABLE_TICKS_REQUIRED + 5 {
            assert_eq!(a.step(PaneActivity::Paused, ALL_DONE), AutoAction::None);
        }
    }

    /// Each message gets one reply. Re-reading it while waiting gives the
    /// same answer until Auto sends another. Record the messages, notice and stop.
    fn run(
        a: &mut AutoContinue,
        ticks: u32,
        reply: impl Fn(u32, usize) -> (Turn, bool),
    ) -> (Vec<u32>, Vec<u32>, Option<u32>) {
        let (mut sent, mut told) = (Vec::new(), Vec::new());
        let mut other = false;
        let mut answer = Turn::NoError;
        for tick in 0..ticks {
            let screen = if other { PROGRESSED } else { MID_PLAN };
            match a.step(PaneActivity::Paused, screen) {
                AutoAction::None => {}
                AutoAction::Continue => {
                    sent.push(tick);
                    let (turn, changed) = reply(tick, sent.len());
                    answer = turn;
                    other ^= changed;
                }
                AutoAction::Look(screen) => a.judge(screen, answer),
                AutoAction::Slowing => told.push(tick),
                AutoAction::StopStalled => return (sent, told, Some(tick)),
                action => panic!("{action:?}"),
            }
        }
        (sent, told, None)
    }

    #[test]
    fn messages_that_bring_no_work_come_further_apart_and_end() {
        // A different API error each time, or the exact same reply.
        for (turn, changed) in [(Turn::Failed, true), (Turn::NoError, false)] {
            let mut a = AutoContinue::default();
            a.enable();
            let (sent, told, end) = run(&mut a, 2000, |_, _| (turn, changed));
            let apart: Vec<u32> = sent.windows(2).map(|pair| pair[1] - pair[0]).collect();
            assert_eq!(apart.len(), 4, "{turn:?}: {sent:?}");
            for (apart, wait) in apart.iter().zip([5, 30, 120, 600]) {
                assert!((wait..wait + 5).contains(apart), "{turn:?}: {sent:?}");
            }
            assert_eq!(told.len(), 1, "{turn:?}: {told:?}");
            assert!(sent[2] < told[0] && told[0] < sent[3], "{turn:?}: {told:?}");
            let end = end.expect("it never stood down");
            assert!(end - sent[4] < 60, "{turn:?}: {end}");
            assert!(!a.enabled, "it should turn itself off when it gives up");
        }
    }

    #[test]
    fn a_limit_is_waited_out_for_a_day_and_the_next_one_too() {
        const HOUR: u32 = 60 * 60;
        let mut a = AutoContinue::default();
        a.enable();
        // Two limits of 20 hours, with work in between, and a third that lasts.
        let working = [20 * HOUR..21 * HOUR, 41 * HOUR..42 * HOUR];
        let turn = |tick: u32, _| match working.iter().any(|hour| hour.contains(&tick)) {
            true => (Turn::NoError, true),
            false => (Turn::Held, false),
        };
        let (sent, told, end) = run(&mut a, 100 * HOUR, turn);
        let in_hour = |hour: u32| {
            let sent = sent.iter().filter(|&&tick| tick / HOUR == hour);
            sent.count()
        };
        assert!((5..=6).contains(&in_hour(10)), "{}", in_hour(10));
        assert!(in_hour(20) > 300, "{}", in_hour(20));
        assert_eq!(told.len(), 3, "once for each limit: {told:?}");
        let end = end.expect("it never stood down");
        let day = (42 + 24) * HOUR;
        assert!((day - 60..day + HOUR).contains(&end), "{end}");
    }

    #[test]
    fn a_switch_in_the_same_terminal_discards_cached_and_pending_answers() {
        for cached in [true, false] {
            let mut a = AutoContinue::default();
            a.enable();
            assert_eq!(nudge_after_settling(&mut a, MID_PLAN), AutoAction::Continue);
            a.note_message("continue".into(), at(0), 1);
            let screen = (0..10)
                .find_map(|_| match a.step(PaneActivity::Paused, PROGRESSED) {
                    AutoAction::Look(screen) => Some(screen),
                    AutoAction::None => None,
                    other => panic!("unexpected {other:?}"),
                })
                .expect("no lookup");
            if cached {
                a.judge(screen, Turn::Held);
            }
            a.observe_binding(2);
            if !cached {
                a.judge(screen, Turn::Held);
            }
            assert!(!a.held());
            assert!(a.last_message().is_none());
            assert_eq!(
                nudge_after_settling(&mut a, PROGRESSED),
                AutoAction::Continue
            );
        }
    }

    #[test]
    fn alternating_api_errors_and_limits_do_not_buy_more_retries() {
        for changed in [false, true] {
            let mut a = AutoContinue::default();
            a.enable();
            let (sent, told, end) = run(&mut a, 2000, |_, attempt| {
                let turn = if attempt % 2 == 1 {
                    Turn::Held
                } else {
                    Turn::Failed
                };
                (turn, changed)
            });
            // The fifth reply was a limit. The next ordinary error must stop Auto.
            assert_eq!(sent.len(), 6, "{sent:?}");
            assert_eq!(told.len(), 1);
            assert!(end.is_some());
        }
    }

    #[test]
    fn an_intervening_error_does_not_restart_the_day_at_a_limit() {
        let mut a = AutoContinue::default();
        a.enable();
        let day = 24 * 60 * 60;
        let (_, _, end) = run(&mut a, day + 60, |_, attempt| {
            let turn = if attempt == 3 {
                Turn::Failed
            } else {
                Turn::Held
            };
            (turn, false)
        });
        assert!((day..day + 10).contains(&end.expect("the wait restarted")));
    }

    fn at(minutes: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000, 0).unwrap() + Duration::minutes(minutes)
    }

    fn entry(kind: &str, minutes: i64, content: Value) -> Value {
        json!({ "type": kind, "timestamp": at(minutes).to_rfc3339(), "message": { "content": content } })
    }

    fn said(minutes: i64, text: &str) -> Value {
        entry(
            "assistant",
            minutes,
            json!([{ "type": "text", "text": text }]),
        )
    }

    const LIMIT: &str = "You've hit your weekly limit · resets 1pm (UTC)";

    #[test]
    fn claudes_session_file_says_what_it_did_after_the_message() {
        let turn = |entries: &[Value]| {
            let lines: Vec<String> = entries.iter().map(Value::to_string).collect();
            turn_in_claude_transcript(&lines.join("\n"), "continue", at(0))
        };
        let message = entry("user", 0, json!("continue"));
        let tool = entry(
            "assistant",
            1,
            json!([{ "type": "tool_use", "name": "Read", "input": {} }]),
        );
        let result = entry(
            "user",
            1,
            json!([{ "type": "tool_result", "content": "ok" }]),
        );
        let error = |text: &str| {
            let mut error = said(1, text);
            error["isApiErrorMessage"] = json!(true);
            error
        };
        let mut subagent = tool.clone();
        subagent["isSidechain"] = json!(true);
        let no_connection =
            "API Error: Can't reach the API server — check your internet or DNS (ENOTFOUND)";
        for (what, entries, expected) in [
            (
                "a tool, then a last word",
                vec![
                    message.clone(),
                    tool.clone(),
                    result.clone(),
                    said(2, "Done."),
                ],
                Some(Turn::NoError),
            ),
            (
                "only an answer",
                vec![message.clone(), said(1, "Nothing to add.")],
                Some(Turn::NoError),
            ),
            (
                "the next prompt got the limit",
                vec![
                    message.clone(),
                    said(1, "On it."),
                    entry("user", 2, json!("change plans")),
                    error(LIMIT),
                ],
                None,
            ),
            (
                "a prompt in blocks ends the turn before any answer",
                vec![
                    message.clone(),
                    entry("user", 1, json!([{"type":"text","text":"switch tasks"}])),
                    tool.clone(),
                ],
                None,
            ),
            (
                "tool results and metadata don't start another turn",
                vec![
                    message.clone(),
                    tool.clone(),
                    result,
                    json!({"type":"user","isMeta":true,"message":{"content":"hint"}}),
                    error(LIMIT),
                ],
                Some(Turn::Held),
            ),
            (
                "a limit",
                vec![message.clone(), error(LIMIT)],
                Some(Turn::Held),
            ),
            (
                "no connection",
                vec![message.clone(), error(no_connection)],
                Some(Turn::Held),
            ),
            (
                "an error that muxel doesn't know",
                vec![message.clone(), error("API Error: something else")],
                Some(Turn::Failed),
            ),
            (
                "an answer that quotes a limit",
                vec![message.clone(), said(1, LIMIT)],
                Some(Turn::NoError),
            ),
            (
                "a tool from before the message, or of a subagent",
                vec![tool.clone(), message.clone(), subagent, said(2, "Waiting.")],
                Some(Turn::NoError),
            ),
            ("no answer yet", vec![message.clone()], None),
            (
                "the same message in an old conversation",
                vec![
                    entry("user", -60, json!("continue")),
                    said(-59, "Nothing to add."),
                ],
                None,
            ),
            (
                "another conversation",
                vec![entry("user", 1, json!("fix the tests")), tool.clone()],
                None,
            ),
            (
                "a message in blocks",
                vec![
                    entry("user", 0, json!([{ "type": "text", "text": "continue" }])),
                    tool.clone(),
                ],
                Some(Turn::NoError),
            ),
        ] {
            assert_eq!(turn(&entries), expected, "{what}");
        }
        // Torn at the start, as the end of a longer file is.
        let torn = format!("ontent\":1}}\n{message}\n{tool}");
        assert_eq!(
            turn_in_claude_transcript(&torn, "continue", at(0)),
            Some(Turn::NoError)
        );
        let command = "<command-message>next</command-message>\n<command-name>/next</command-name>";
        let command = format!("{}\n{tool}", entry("user", 0, json!(command)));
        assert_eq!(
            turn_in_claude_transcript(&command, "/next phase", at(0)),
            Some(Turn::NoError)
        );
    }

    #[test]
    fn a_limit_counts_on_screen_only_as_the_agents_last_words() {
        let rule = "─".repeat(40);
        let claude = |turn: &str| {
            format!(
                "❯ fix it\n\n● Done.\n\n❯ continue\n{turn}\n\n  ☐ Phase 2\n\n{rule}\n❯\n{rule}\n  ⏵⏵ auto mode on\n"
            )
        };
        let codex = "› continue\n\n■ You’ve hit your usage limit. Visit https://example.com to purchase more credits or try again at 1:15 PM.\n\n› Ask Codex to do anything\n\n  98% context left\n";
        let screens = [
            (
                claude(&format!("\n● {LIMIT}\n\n✻ Worked for 1s")),
                Turn::Held,
            ),
            (claude(&format!("  ⎿  {LIMIT}")), Turn::Held),
            (
                claude("\n● You've hit    \n  your session limit"),
                Turn::Held,
            ),
            (
                claude("\n● You've hit your weekly\n  limit · resets 1pm"),
                Turn::Held,
            ),
            (codex.to_string(), Turn::Held),
            (codex.replace('›', "»"), Turn::Held),
            (claude("\n● API Error: request failed"), Turn::Failed),
            (claude("\n● Phase 2 is next."), Turn::NoError),
            // It says so itself, or the log that it reads does.
            (
                claude(&format!("\n● The log says:\n  {LIMIT}")),
                Turn::NoError,
            ),
            (
                claude(&format!(
                    "\n● Bash(tail log)\n  ⎿  {LIMIT}\n\n● That was it."
                )),
                Turn::NoError,
            ),
            // Before the message, or in advance.
            (
                format!("❯ fix it\n\n● {LIMIT}\n\n❯ continue\n\n● On it.\n\n{rule}\n❯\n{rule}\n"),
                Turn::NoError,
            ),
            (
                claude("\n● You've used 89% of your weekly limit"),
                Turn::NoError,
            ),
        ];
        for (screen, turn) in screens {
            assert_eq!(turn_on_screen(&screen), turn, "{screen}");
            assert!(turn != Turn::Held || limit_on_screen(&screen), "{screen}");
        }
    }

    #[test]
    fn steady_progress_never_stalls() {
        let mut a = AutoContinue::default();
        a.enable();
        // A different list each pause: keeps nudging, never trips the stall guard.
        for i in 0..12 {
            let screen = if i % 2 == 0 { MID_PLAN } else { PROGRESSED };
            assert_eq!(nudge_after_settling(&mut a, screen), AutoAction::Continue);
        }
        assert!(a.enabled);
    }

    #[test]
    fn only_an_empty_box_takes_the_message() {
        use PaneActivity::{Boxless, Drafted, Paused};
        // The box, what was typed since Enter for an agent without one, and what that makes.
        let cases = [
            (BoxSeen::Empty, None, Paused),
            (BoxSeen::Settling, None, Drafted),
            (BoxSeen::Text("half a prompt"), None, Drafted),
            (BoxSeen::Unread, None, Boxless),
            (BoxSeen::Unread, Some(None), Paused),
            (BoxSeen::Unread, Some(Some(7)), Drafted),
        ];
        for (seen, typed, activity) in cases {
            let mut a = AutoContinue::default();
            assert_eq!(a.paused(seen, typed), activity, "{seen:?} {typed:?}");
        }
        // Claude in a program of the user's own. A question takes the place of its box.
        let mut a = AutoContinue::default();
        assert_eq!(a.paused(BoxSeen::Empty, Some(None)), Paused);
        assert_eq!(a.paused(BoxSeen::Unread, Some(None)), Boxless);
    }

    #[test]
    fn a_wait_is_told_once_and_ends_by_itself() {
        let waits = [
            (PaneActivity::Drafted, AutoAction::WaitsForText),
            (PaneActivity::Boxless, AutoAction::WaitsForBox),
        ];
        for (activity, told) in waits {
            let mut a = AutoContinue::default();
            a.enable();
            for _ in 0..2 {
                let did: Vec<_> = (0..5 * WAITING_TICKS)
                    .map(|_| a.step(activity, MID_PLAN))
                    .filter(|action| *action != AutoAction::None)
                    .collect();
                assert_eq!(did, [told]);
                assert!(a.enabled);
                assert_eq!(nudge_after_settling(&mut a, MID_PLAN), AutoAction::Continue);
            }
            // Nobody needs to know while there's nothing left to do.
            let mut a = AutoContinue::default();
            a.enable();
            for _ in 0..5 * WAITING_TICKS {
                assert_eq!(a.step(activity, ALL_DONE), AutoAction::None);
            }
        }
    }

    #[test]
    fn a_wait_is_told_once_a_turn_whatever_moves_on_the_screen() {
        const UNREAD: BoxSeen = BoxSeen::Unread;
        const DRAFT: BoxSeen = BoxSeen::Text("half a prompt");
        const NEXT: BoxSeen = BoxSeen::Text("and then");
        // A clock on the screen looks like work for 2 of 15 seconds, as in a shell.
        let told = |a: &mut AutoContinue, (seen, typed)| {
            (0..5 * WAITING_TICKS)
                .filter(|tick| {
                    let activity = match tick % 15 {
                        0 | 1 => a.working(seen, typed),
                        _ => a.paused(seen, typed),
                    };
                    a.step(activity, MID_PLAN) != AutoAction::None
                })
                .count()
        };
        // What it waits for, what's there while the agent works, and what it waits for then.
        // The next text can be there before Auto has seen an empty box.
        for (first, works, then) in [
            ((DRAFT, None), (BoxSeen::Empty, None), (DRAFT, None)),
            ((DRAFT, None), (NEXT, None), (NEXT, None)),
            ((UNREAD, None), (BoxSeen::Empty, None), (UNREAD, None)),
            ((UNREAD, None), (DRAFT, None), (DRAFT, None)),
            (
                (UNREAD, Some(Some(7))),
                (UNREAD, Some(None)),
                (UNREAD, Some(Some(9))),
            ),
            (
                (UNREAD, Some(Some(7))),
                (UNREAD, Some(Some(9))),
                (UNREAD, Some(Some(9))),
            ),
        ] {
            let mut a = AutoContinue::default();
            a.enable();
            assert_eq!(told(&mut a, first), 1, "{first:?}");
            let activity = a.working(works.0, works.1);
            a.step(activity, MID_PLAN);
            assert_eq!(told(&mut a, then), 1, "{then:?} after {first:?}");
        }
    }

    #[test]
    fn a_key_after_a_long_rest_is_not_told_at_once() {
        for unsent in ["", "half a prompt"] {
            let mut a = AutoContinue::default();
            a.enable();
            a.paused(BoxSeen::Empty, None);
            for _ in 0..2 * WAITING_TICKS {
                a.step(PaneActivity::Blocked, MID_PLAN);
            }
            let seen = match unsent {
                "" => BoxSeen::Settling,
                text => BoxSeen::Text(text),
            };
            for _ in 0..WAITING_TICKS / 2 {
                let activity = a.paused(seen, None);
                assert_eq!(a.step(activity, MID_PLAN), AutoAction::None, "{seen:?}");
            }
        }
    }

    #[test]
    fn a_wait_is_no_progress() {
        let mut a = AutoContinue::default();
        a.enable();
        let mut continues = 0;
        for _ in 0..2000 {
            match a.step(PaneActivity::Paused, MID_PLAN) {
                AutoAction::Continue => {
                    continues += 1;
                    for activity in [PaneActivity::Drafted, PaneActivity::Boxless] {
                        for _ in 0..2 * STABLE_TICKS_REQUIRED {
                            a.step(activity, MID_PLAN);
                        }
                    }
                }
                AutoAction::Look(screen) => a.judge(screen, Turn::NoError),
                AutoAction::StopStalled => break,
                AutoAction::None | AutoAction::Slowing => {}
                other => panic!("{other:?}"),
            }
        }
        assert!(!a.enabled);
        assert_eq!(continues, 5);
    }
}
