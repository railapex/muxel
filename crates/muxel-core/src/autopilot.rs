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
//! no I/O, no agent-specific coupling beyond the todo-list heuristics below.

use crate::control::pending_question;
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

/// What gets typed (then Enter) when the agent is nudged, unless the user has set
/// their own in Settings → General ([`crate::Settings::auto_continue_message`]).
pub const AUTO_CONTINUE_MESSAGE: &str = "continue";

/// The auto-continue message to save for what the user typed into the setting.
/// It is typed into the agent's prompt and followed by Enter, so a line break
/// inside it would submit half of it: lines are joined with spaces. Blank restores
/// the default, since an empty message would only press Enter on an empty prompt.
pub fn auto_continue_message(typed: &str) -> String {
    let joined = typed
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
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

/// How many ticks (the app samples about once a second) Auto's messages are at least apart
/// while the agent does no work after them. Once they've all passed in vain, Auto stands
/// down: the agent has finished and left tasks open, or fails for a reason that muxel
/// doesn't know.
pub const WAITS: [u32; 4] = [5, 30, 120, 600];

/// How long a limit or a lost connection is waited out, from the first message that met it.
/// Both pass by themselves, and a message that meets them costs nothing.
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

/// Ticks that a still screen with a person's text in the prompt is waited on before
/// they're told. Somebody who stops in the middle of a sentence isn't.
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
    /// Idle or finished a turn — the state a nudge acts on.
    Paused,
    /// Paused, with text in the prompt that a person hasn't sent. A nudge would send
    /// it, so it waits until the text is gone.
    Drafted,
    /// Its prompt isn't there, so it may be asking something, and the pane's status doesn't
    /// say so. As untouchable as [`Self::Blocked`], but nobody else tells the user.
    Asking,
}

/// What an agent did after Auto's last message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turn {
    /// It used a tool. That's work if the screen has changed, too.
    Worked,
    /// It answered, and that was all.
    Idle,
    /// It has reached a limit or has no connection, so it can't go on for now.
    Held,
    /// muxel can't tell. That it recognised no work never means that there was none, so
    /// any change on the screen counts as work.
    Unknown,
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
    /// It would type now, and has waited for a while on a person's text in the prompt.
    /// Still on. The app tells the user, once for each wait.
    Waiting,
    /// It has waited for a while on an agent that may be asking something, which the pane's
    /// status doesn't show. Still on. The app tells the user, once for each question.
    Asking,
    /// Auto-continue disarmed itself: message after message brought no work. The app
    /// tells the user and clears the toggle.
    StopStalled,
    /// Auto-continue disarmed itself: the agent says it has finished / has nothing
    /// left it can do. Nudging further just produces another "nothing to do" reply,
    /// so it stops. The app tells the user and clears the toggle.
    StopDone,
}

/// How Auto waits on [`PaneActivity::Asking`].
#[derive(Clone, Debug, Default)]
struct Asked {
    ticks: u32,
    /// The question on the screen. Empty if it has no numbered choices, as there's no telling
    /// one from the next then.
    question: String,
    /// Whether the user knows that it waits ([`AutoAction::Asking`]).
    told: bool,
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
    /// The last message, and when it was typed.
    message: Option<(String, DateTime<Utc>)>,
    /// The settled screen that the app was asked about ([`AutoAction::Look`]).
    looking: Option<u64>,
    /// What it found there, and at which tick after the message.
    seen: Option<(u64, u32, Turn)>,
    /// Whether the agent can't go on for now ([`Turn::Held`]).
    held: bool,
    /// Whether the user knows that the messages come further apart.
    told_slowing: bool,
    /// Whether the user knows that it waits for the text in the prompt.
    told_waiting: bool,
    /// The wait for an answer, while the agent may be asking something.
    asked: Asked,
    /// For how many ticks the agent has been working.
    working: u32,
    /// Whether the agent's prompt has been there (see [`Self::note_prompt`]).
    seen_prompt: bool,
    /// How many keys had gone into the pane last tick (see [`Self::note_keys`]).
    keys: u64,
    /// The screen on which the agent turned out to have ended (see [`Self::no_agent`]).
    ended_screen: Option<u64>,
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

    /// Say how many keys have gone into the pane so far, before each [`Self::step`]. A
    /// new one starts the stillness over, as a repaint does: what it did may not be on
    /// the screen yet. It's no progress of the agent's.
    pub fn note_keys(&mut self, keys: u64) {
        if self.keys != keys {
            self.keys = keys;
            self.last_screen = None;
        }
    }

    /// Say whether the agent draws its prompt, as far as muxel can read it. Once it has, a
    /// question must have taken its place when it's gone, whatever that looks like.
    pub fn note_prompt(&mut self, drawn: bool) {
        if drawn {
            self.seen_prompt = true;
            self.asked = Asked::default();
        }
    }

    /// Whether the agent has drawn its prompt before.
    pub fn seen_prompt(&self) -> bool {
        self.seen_prompt
    }

    /// Say that the last [`Self::step`] found no agent to act on: it has ended, and the shell
    /// that it was started from would get the message. That was no nudge, and nothing more
    /// comes until the screen changes. Stays on for the next agent there.
    pub fn no_agent(&mut self) {
        let screen = self.last_screen;
        self.rebaseline();
        self.ended_screen = screen;
    }

    /// Note what the app types for [`AutoAction::Continue`], and when.
    pub fn note_message(&mut self, message: &str, at: DateTime<Utc>) {
        self.message = Some((message.to_owned(), at));
    }

    /// The last message that was typed, and when.
    pub fn last_message(&self) -> Option<(String, DateTime<Utc>)> {
        self.message.clone()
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
        let held = turn == Turn::Held;
        if self.held && !held {
            // The limit is over. The messages that met it say nothing about the agent.
            self.sent = 1;
            self.since_first = self.since_last;
        }
        self.held = held;
    }

    /// The agent has worked, so the messages come as quickly as at first.
    fn start_over(&mut self) {
        self.sent = 0;
        self.held = false;
        self.told_slowing = false;
    }

    /// Decide what to do with the pane this tick, given what it's doing and the
    /// text on its screen. Advances the internal state (stillness, waits).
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
        if self.sent > 0 {
            self.since_last = self.since_last.saturating_add(1);
            self.since_first = self.since_first.saturating_add(1);
        }

        if activity != PaneActivity::Drafted {
            self.told_waiting = false;
        }
        self.working = match activity {
            PaneActivity::Working => self.working.saturating_add(1),
            _ => 0,
        };
        // A key that only goes to the next choice reads as work for a moment.
        let moment = (1..=STABLE_TICKS_REQUIRED).contains(&self.working);
        if activity != PaneActivity::Asking && !moment {
            self.asked = Asked::default();
        }

        // Track screen stillness every tick, whatever the status.
        let digest = screen_digest(screen);
        if self.last_screen == Some(digest) {
            self.stable_ticks = self.stable_ticks.saturating_add(1);
        } else {
            self.stable_ticks = 0;
            self.last_screen = Some(digest);
        }

        if activity == PaneActivity::Asking {
            if self.ended_screen == Some(digest) {
                return AutoAction::None;
            }
            let question = pending_question(screen)
                .filter(|question| !question.options.is_empty())
                .map_or_else(String::new, |question| question.text);
            if self.asked.question != question {
                self.asked.question = question;
                if self.asked.told {
                    self.asked.ticks = 0;
                }
            }
            self.asked.ticks = self.asked.ticks.saturating_add(1);
            // The last message is over, whatever became of it. A limit may still be there. But
            // the prompt can also be gone for a moment without any question.
            if self.asked.ticks >= STABLE_TICKS_REQUIRED {
                self.sent = 0;
                self.told_slowing = false;
            }
            // Something else can move on the screen all the while, such as a clock.
            if self.asked.ticks != WAITING_TICKS {
                return AutoAction::None;
            }
            self.asked.told = true;
            return AutoAction::Asking;
        }

        // Act only on a pane that is both reported paused (not Working, and never a
        // Blocked permission prompt) AND has stopped repainting — a working agent
        // fails the stillness test even if its status was misclassified.
        let paused = matches!(activity, PaneActivity::Paused | PaneActivity::Drafted);
        if !paused || self.stable_ticks < STABLE_TICKS_REQUIRED {
            return AutoAction::None;
        }
        if self.ended_screen == Some(digest) {
            return AutoAction::None;
        }
        // Nothing is typed over a draft, so it's no nudge and no stall either. And the
        // screen doesn't tell that the agent has finished: the draft is on it as well.
        if activity == PaneActivity::Drafted {
            let waited = self.stable_ticks >= WAITING_TICKS && should_continue(screen);
            if self.told_waiting || !waited {
                return AutoAction::None;
            }
            self.told_waiting = true;
            return AutoAction::Waiting;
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
        if self.sent == 0 {
            self.since_first = 0;
        }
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
        // An agent can use the same tool each time and get nowhere.
        let changed = self.last_nudge_screen != Some(digest);
        if changed && matches!(turn, Turn::Worked | Turn::Unknown) {
            self.start_over();
            return None;
        }
        // It's getting nowhere. Stand down and let the user look.
        let over = if self.held {
            self.since_first >= HELD_TICKS
        } else {
            self.sent as usize > WAITS.len() && self.since_last >= WAITS[1]
        };
        if over {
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
/// (or the end of it). `None` if the file has no trace of that message or of an answer:
/// it's an old conversation, or so much has come since that the message is further up.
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
            Some("user") if !found => {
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
                        Some("tool_use" | "server_tool_use") => return Some(Turn::Worked),
                        Some("text") => {
                            let held = flag("isApiErrorMessage")
                                && block["text"].as_str().is_some_and(says_held);
                            turn = Some(if held { Turn::Held } else { Turn::Idle });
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
    if crate::readaloud::last_words(screen).is_some_and(|words| says_held(&words)) {
        Turn::Held
    } else {
        Turn::Unknown
    }
}

/// Whether a line on `screen` says that a limit has been reached or that Claude has no
/// connection. Without an input box beside it, there can be a choice about it, such as to
/// buy more, which Auto must never answer.
pub fn limit_on_screen(screen: &str) -> bool {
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
        AUTO_CONTINUE_MESSAGE, AutoAction, AutoContinue, HELD_TICKS, PaneActivity, Turn, WAITS,
        auto_continue_message, has_own_auto_continue_message, has_pending_tasks,
        is_checkpoint_pause, limit_on_screen, looks_finished, pane_auto_continue_message,
        turn_in_claude_transcript, turn_on_screen,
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
        for _ in 0..2 * (super::STABLE_TICKS_REQUIRED + 1) {
            match a.step(PaneActivity::Paused, screen) {
                AutoAction::None => {}
                AutoAction::Look(screen) => a.judge(screen, Turn::Unknown),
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
    fn a_shell_whose_agent_has_ended_is_left_alone_until_the_screen_changes() {
        let mut a = AutoContinue::default();
        a.enable();
        let shell = format!("{MID_PLAN}$ ");
        assert_eq!(nudge_after_settling(&mut a, &shell), AutoAction::Continue);
        a.no_agent();
        for _ in 0..super::WAITING_TICKS {
            assert_eq!(a.step(PaneActivity::Paused, &shell), AutoAction::None);
        }
        // The next agent there.
        assert_eq!(
            nudge_after_settling(&mut a, PROGRESSED),
            AutoAction::Continue
        );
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
        for topic in topics.iter().cycle().take(20) {
            // Same pending todos (MID_PLAN), different message body each round.
            let screen = format!("{MID_PLAN}\nRoadmap: want me to take on {topic} next?");
            assert_eq!(nudge_after_settling(&mut a, &screen), AutoAction::Continue);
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
        // Settle and fire once, leaving it waiting with a remembered fingerprint.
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

    /// Run Auto for `ticks` beside an agent that answers every message at once and then
    /// did `turn`, given the tick. Work changes its screen. The ticks of the messages, of
    /// the notice that they come further apart, and of the end.
    fn run(
        a: &mut AutoContinue,
        ticks: u32,
        turn: impl Fn(u32) -> Turn,
    ) -> (Vec<u32>, Vec<u32>, Option<u32>) {
        let (mut sent, mut told) = (Vec::new(), Vec::new());
        let mut other = false;
        for tick in 0..ticks {
            let screen = if other { PROGRESSED } else { MID_PLAN };
            match a.step(PaneActivity::Paused, screen) {
                AutoAction::None => {}
                AutoAction::Continue => {
                    sent.push(tick);
                    other ^= turn(tick) == Turn::Worked;
                }
                AutoAction::Look(screen) => a.judge(screen, turn(tick)),
                AutoAction::Slowing => told.push(tick),
                AutoAction::StopStalled => return (sent, told, Some(tick)),
                action => panic!("{action:?}"),
            }
        }
        (sent, told, None)
    }

    #[test]
    fn messages_that_bring_no_work_come_further_apart_and_end() {
        // It answers without using a tool, or hangs on the same screen.
        for turn in [Turn::Idle, Turn::Unknown] {
            let mut a = AutoContinue::default();
            a.enable();
            let (sent, told, end) = run(&mut a, 2000, |_| turn);
            let apart: Vec<u32> = sent.windows(2).map(|pair| pair[1] - pair[0]).collect();
            assert_eq!(apart.len(), WAITS.len(), "{turn:?}: {sent:?}");
            for (apart, wait) in apart.iter().zip(WAITS) {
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
        let turn = |tick: u32| match working.iter().any(|hour| hour.contains(&tick)) {
            true => Turn::Worked,
            false => Turn::Held,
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
        let day = 42 * HOUR + HELD_TICKS;
        assert!((day - 60..day + HOUR).contains(&end), "{end}");
    }

    #[test]
    fn an_agent_that_has_finished_when_the_limit_resets_gets_all_its_messages() {
        let mut a = AutoContinue::default();
        a.enable();
        let (sent, _, end) = run(&mut a, 20_000, |tick| match tick < 10_000 {
            true => Turn::Held,
            false => Turn::Idle,
        });
        let after = sent.iter().filter(|&&tick| tick >= 10_000).count();
        assert!(after >= WAITS.len(), "{sent:?}");
        assert!(end.is_some());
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

    const LIMIT: &str = "You've hit your weekly limit · resets Dec 30, 1pm (America/Phoenix)";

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
                vec![message.clone(), tool.clone(), result, said(2, "Done.")],
                Some(Turn::Worked),
            ),
            (
                "only an answer",
                vec![message.clone(), said(1, "Nothing to add.")],
                Some(Turn::Idle),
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
                Some(Turn::Idle),
            ),
            (
                "an answer that quotes a limit",
                vec![message.clone(), said(1, LIMIT)],
                Some(Turn::Idle),
            ),
            (
                "a tool from before the message, or of a subagent",
                vec![tool.clone(), message.clone(), subagent, said(2, "Waiting.")],
                Some(Turn::Idle),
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
                Some(Turn::Worked),
            ),
        ] {
            assert_eq!(turn(&entries), expected, "{what}");
        }
        // Torn at the start, as the end of a longer file is.
        let torn = format!("ontent\":1}}\n{message}\n{tool}");
        assert_eq!(
            turn_in_claude_transcript(&torn, "continue", at(0)),
            Some(Turn::Worked)
        );
        let command = "<command-message>next</command-message>\n<command-name>/next</command-name>";
        let command = format!("{}\n{tool}", entry("user", 0, json!(command)));
        assert_eq!(
            turn_in_claude_transcript(&command, "/next phase", at(0)),
            Some(Turn::Worked)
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
                claude("\n● You've hit your weekly\n  limit · resets 1pm"),
                Turn::Held,
            ),
            (codex.to_string(), Turn::Held),
            (claude("\n● Phase 2 is next."), Turn::Unknown),
            // It says so itself, or the log that it reads does.
            (
                claude(&format!("\n● The log says:\n  {LIMIT}")),
                Turn::Unknown,
            ),
            (
                claude(&format!(
                    "\n● Bash(tail log)\n  ⎿  {LIMIT}\n\n● That was it."
                )),
                Turn::Unknown,
            ),
            // Before the message, or in advance.
            (
                format!("❯ fix it\n\n● {LIMIT}\n\n❯ continue\n\n● On it.\n\n{rule}\n❯\n{rule}\n"),
                Turn::Unknown,
            ),
            (
                claude("\n● You've used 89% of your weekly limit"),
                Turn::Unknown,
            ),
        ];
        for (screen, turn) in screens {
            assert_eq!(turn_on_screen(&screen), turn, "{screen}");
            assert!(turn != Turn::Held || limit_on_screen(&screen), "{screen}");
        }
    }

    #[test]
    fn a_draft_holds_the_nudge_and_is_told_once() {
        let waited = |a: &mut AutoContinue, screen: &dyn Fn(u32) -> String| {
            let mut told = Vec::new();
            for tick in 0..5 * super::WAITING_TICKS {
                match a.step(PaneActivity::Drafted, &screen(tick)) {
                    AutoAction::None => {}
                    AutoAction::Waiting => told.push(tick),
                    other => panic!("{other:?} over a draft"),
                }
            }
            // The next one is a wait of its own.
            a.step(PaneActivity::Working, MID_PLAN);
            told
        };
        let mut a = AutoContinue::default();
        a.enable();
        assert_eq!(nudge_after_settling(&mut a, MID_PLAN), AutoAction::Continue);
        // Once for each wait, and the waits are no stall.
        for _ in 0..2 * WAITS.len() {
            let screen = |_: u32| format!("{MID_PLAN}\n> half a prompt");
            assert_eq!(waited(&mut a, &screen), [super::WAITING_TICKS]);
        }
        // Sent or deleted, it goes on.
        assert_eq!(nudge_after_settling(&mut a, MID_PLAN), AutoAction::Continue);
        // What the draft says isn't the agent's word that it has finished.
        let finished = |_: u32| format!("{MID_PLAN}\n> there's no work left in phase 1");
        assert_eq!(waited(&mut a, &finished), [super::WAITING_TICKS]);
        // Somebody who's still writing isn't told, nor is a finished plan.
        let writing = |tick: u32| format!("{MID_PLAN}\n> {}", "x".repeat(tick as usize / 30));
        assert!(waited(&mut a, &writing).is_empty());
        assert!(waited(&mut a, &|_: u32| ALL_DONE.to_string()).is_empty());
        assert!(a.enabled);
    }

    /// An agent that gets nowhere is still left alone in the end.
    #[test]
    fn a_moment_without_the_prompt_is_no_question() {
        let mut a = AutoContinue::default();
        a.enable();
        let stopped = (0..3600).any(|_| match a.step(PaneActivity::Paused, MID_PLAN) {
            AutoAction::Continue => {
                a.step(PaneActivity::Asking, MID_PLAN);
                false
            }
            AutoAction::Look(screen) => {
                a.judge(screen, Turn::Idle);
                false
            }
            action => action == AutoAction::StopStalled,
        });
        assert!(stopped);
    }

    #[test]
    fn a_question_holds_the_nudge_and_is_told_once() {
        let card = |question: &str, chosen: usize| {
            let row = |n: usize| format!("{} {n}. Way {n}\n", if n == chosen { "❯" } else { " " });
            let rows: String = (1..=3).map(row).collect();
            format!("{MID_PLAN}\n────────\n{question}\n\n{rows}\n Esc to cancel\n")
        };
        let mut a = AutoContinue::default();
        a.enable();
        // The agent has got nowhere, so the next message is minutes away.
        for _ in 0..200 {
            if let AutoAction::Look(screen) = a.step(PaneActivity::Paused, MID_PLAN) {
                a.judge(screen, Turn::Idle);
            }
        }
        let trust = |chosen: &str| {
            let rows = "  No, exit\n  Yes, I trust it\n";
            rows.replace(&format!("  {chosen}"), &format!("❯ {chosen}"))
        };
        // The cursor goes from choice to choice, which can read as work, and there are
        // other questions. The last one comes twice.
        let screens = [
            card("Which way?", 1),
            card("Which way?", 2),
            card("And then?", 1),
            trust("No"),
            trust("Yes"),
            trust("Yes"),
        ];
        let mut told = Vec::new();
        for (at, screen) in screens.iter().enumerate() {
            a.note_prompt(at + 1 == screens.len());
            a.step(PaneActivity::Working, "");
            for tick in 0..3 * super::WAITING_TICKS {
                let clock = ["noon", "midnight"][tick as usize % 2];
                match a.step(PaneActivity::Asking, &format!("{screen}\n{clock}")) {
                    AutoAction::None => {}
                    AutoAction::Asking => told.push((at, tick)),
                    other => panic!("{other:?} over a question"),
                }
            }
        }
        assert_eq!(told, [0, 2, 3, 5].map(|at| (at, super::WAITING_TICKS - 1)));
        // Answered, it starts from the beginning, also on the same screen as before.
        assert_eq!(nudge_after_settling(&mut a, MID_PLAN), AutoAction::Continue);
    }

    #[test]
    fn a_key_starts_the_stillness_over_and_is_no_progress() {
        let mut a = AutoContinue::default();
        a.enable();
        for keys in 1..20 {
            a.note_keys(keys);
            assert_eq!(a.step(PaneActivity::Paused, MID_PLAN), AutoAction::None);
        }
        assert_eq!(nudge_after_settling(&mut a, MID_PLAN), AutoAction::Continue);
        // Its own message and Enter are keys, too. That it's getting nowhere is still noticed.
        let mut keys = 100;
        for _ in 0..1000 {
            a.note_keys(keys);
            match a.step(PaneActivity::Paused, MID_PLAN) {
                AutoAction::Continue => keys += 2,
                AutoAction::Look(screen) => a.judge(screen, Turn::Unknown),
                _ => {}
            }
        }
        assert!(!a.enabled);
        assert_eq!(keys, 100 + 2 * WAITS.len() as u64);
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
}
