//! Pure close admission and expiry checks. The app supplies current launch facts.

use crate::control::AgentState;
use crate::{PaneNode, TerminalLaunchReason, remove};
use std::time::Duration;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseEvidence {
    Process,
    Program,
    Hook,
    Title,
    Screen,
    Marker,
    Bell,
    Output,
    Quiet,
    Settling,
    ShellPrompt,
    Background,
    Command,
    Job,
    UnmarkedPrompt,
    UnsentLine,
    UncheckedLine,
    UncheckedChild,
    ProviderError,
}

/// One shell observation and the revision used at close admission and expiry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShellReading {
    pub at_prompt: bool,
    pub busy: bool,
    pub line: PromptLine,
    pub marks: u64,
}

/// What Enter would send. For privacy, the line's text never leaves the grid.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PromptLine {
    Empty,
    Text,
    #[default]
    Unchecked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CloseFacts {
    pub status: AgentState,
    pub evidence: CloseEvidence,
    pub attributable: bool,
    pub awaiting_reply: bool,
    pub another_tmux_client: bool,
    /// The pane runs in a tmux session that closing it would kill, here or on
    /// its host. A dead client or failed launch says nothing about the agent.
    pub session_may_outlive: bool,
    pub launch_id: Option<Uuid>,
    pub binding_rev: u64,
    pub input_rev: u64,
    pub completion_rev: u64,
    /// Shell marks observed at admission. A later prompt, even idle,
    /// must not silently finalize the earlier prompt's close.
    pub shell_marks: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseDecision {
    Immediate,
    Ask,
    Hold { forced: bool },
}

/// [`CloseFacts::session_may_outlive`] for a pane: a local one with a recorded
/// tmux session, or one of a project on a host (`remote_unix`: Some, and
/// whether that host runs tmux). A literal command runs no tmux. These are the
/// panes whose close kills a session, or ledgers one to kill.
pub fn session_may_outlive(
    literal_argv: bool,
    remote_unix: Option<bool>,
    local_tmux: bool,
) -> bool {
    !literal_argv && remote_unix.unwrap_or(local_tmux)
}

fn looks_dead(facts: CloseFacts) -> bool {
    matches!(
        facts.status,
        AgentState::Exited | AgentState::NotRunning | AgentState::Failed
    )
}

/// Whether the pane's process is known to be gone, so its close loses nothing.
/// A tmux pane's exited client may have detached from an agent still running.
pub fn exit_proves_closed(facts: CloseFacts) -> bool {
    facts.status == AgentState::Exited && !facts.session_may_outlive
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseClass {
    Quiet,
    Unknown,
    Asks,
}

/// Why the pane cannot be vouched for as idle. The app supplies the wording.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseReason {
    Starting,
    Working,
    WaitingForAnswer,
    ReplyDue,
    AnotherClient,
    SessionMayOutlive,
    Command,
    Job,
    Background,
    UnmarkedPrompt,
    UnsentLine,
    UncheckedLine,
    UncheckedChild,
    BellOnly,
    OutputOnly,
    ProviderSettling,
    ProviderError,
    UnconfirmedIdle,
}

fn classify_close(facts: CloseFacts) -> (CloseClass, Option<CloseReason>) {
    use CloseClass::{Asks, Quiet, Unknown};
    use CloseReason as Why;
    let asks = |reason| (Asks, Some(reason));
    if looks_dead(facts) {
        return if facts.session_may_outlive {
            asks(Why::SessionMayOutlive)
        } else {
            (Quiet, None)
        };
    }
    if facts.another_tmux_client {
        return asks(Why::AnotherClient);
    }
    if facts.awaiting_reply {
        return asks(Why::ReplyDue);
    }
    match facts.status {
        AgentState::Starting => return asks(Why::Starting),
        AgentState::Blocked if facts.attributable => return asks(Why::WaitingForAnswer),
        AgentState::Blocked => return asks(Why::ProviderSettling),
        AgentState::Working => {
            return asks(match (facts.attributable, facts.evidence) {
                (false, _) => Why::ProviderSettling,
                (_, CloseEvidence::Background) => Why::Background,
                (_, CloseEvidence::Command) => Why::Command,
                (_, CloseEvidence::Job) => Why::Job,
                _ => Why::Working,
            });
        }
        _ => {}
    }
    if !facts.attributable {
        return (Unknown, Some(Why::ProviderSettling));
    }
    let why = match facts.evidence {
        CloseEvidence::Program
        | CloseEvidence::Hook
        | CloseEvidence::Title
        | CloseEvidence::Screen
        | CloseEvidence::ShellPrompt => return (Quiet, None),
        CloseEvidence::Bell => Why::BellOnly,
        CloseEvidence::Marker | CloseEvidence::Output => Why::OutputOnly,
        CloseEvidence::Settling => Why::ProviderSettling,
        CloseEvidence::ProviderError => Why::ProviderError,
        CloseEvidence::UnmarkedPrompt => Why::UnmarkedPrompt,
        CloseEvidence::UnsentLine => Why::UnsentLine,
        CloseEvidence::UncheckedLine => Why::UncheckedLine,
        CloseEvidence::UncheckedChild => Why::UncheckedChild,
        _ => Why::UnconfirmedIdle,
    };
    (Unknown, Some(why))
}

pub fn close_class(facts: CloseFacts) -> CloseClass {
    classify_close(facts).0
}

pub fn close_reason(facts: CloseFacts) -> Option<CloseReason> {
    classify_close(facts).1
}

pub fn decide(facts: CloseFacts, ask_busy: bool) -> CloseDecision {
    if looks_dead(facts) && !facts.session_may_outlive {
        return CloseDecision::Immediate;
    }
    match close_class(facts) {
        CloseClass::Quiet | CloseClass::Unknown => CloseDecision::Hold { forced: false },
        CloseClass::Asks if ask_busy => CloseDecision::Ask,
        CloseClass::Asks => CloseDecision::Hold { forced: true },
    }
}

pub fn may_finalize(before: CloseFacts, now: CloseFacts, forced: bool) -> bool {
    forced || before == now && decide(now, true) == CloseDecision::Hold { forced: false }
}

/// Where a close group is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseStage {
    /// Inside its Undo window.
    CountingDown,
    /// Past its deadline, checking again before it finishes.
    Checking,
    /// The check found new work: Close or Keep is the user's call.
    AwaitingDecision,
    /// Undo is waiting for an interrupted restart to settle.
    Undoing,
}

/// Leaving the workspace (quit, logout, switch) finishes only a running
/// countdown. A group being checked, waiting for Close / Keep, or being
/// restored keeps its panes: nobody decided to close what they now hold.
pub fn departure_finalizes(stage: CloseStage) -> bool {
    stage == CloseStage::CountingDown
}

/// What a held pane's launch was doing when its close began.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeldLaunch {
    /// Nothing in flight: the pane kept the process it had.
    Settled,
    /// A launch or reattach was starting. The hold dropped its result.
    Starting(TerminalLaunchReason),
    /// A restart was queued. Its kill may not have run yet.
    Restart,
}

pub fn held_launch(restart_pending: bool, launching: Option<TerminalLaunchReason>) -> HeldLaunch {
    match (restart_pending, launching) {
        (true, _) => HeldLaunch::Restart,
        (false, Some(reason)) => HeldLaunch::Starting(reason),
        (false, None) => HeldLaunch::Settled,
    }
}

/// The held pane's terminal when Undo runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeldView {
    Running,
    /// Exited, or a launch that failed: the pane shows that as before.
    Ended,
    Missing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UndoLaunch {
    /// Bring the pane back as it is.
    Resume,
    /// Run the pane's ordinary launch again. A tmux pane reattaches to its
    /// session; nothing is killed first.
    Launch(TerminalLaunchReason),
    /// Run the restart the hold interrupted, which replaces the session.
    Restart,
}

/// Only a restart the user asked for may replace a session on Undo. A launch
/// or reattach the hold cut short runs again, and never over a live terminal.
pub fn undo_launch(held: HeldLaunch, view: HeldView) -> UndoLaunch {
    match (held, view) {
        (HeldLaunch::Restart, _) => UndoLaunch::Restart,
        (_, HeldView::Running) => UndoLaunch::Resume,
        (HeldLaunch::Starting(reason), _) => UndoLaunch::Launch(reason),
        (HeldLaunch::Settled, HeldView::Missing) => {
            UndoLaunch::Launch(TerminalLaunchReason::Recovery)
        }
        (HeldLaunch::Settled, HeldView::Ended) => UndoLaunch::Resume,
    }
}

/// After a peer layout was adopted over the durable layout (`layout`, with the
/// held panes in it): take the held panes it still lists out again, keeping it
/// as their place to come back to. Returns the held panes it no longer lists.
/// The peer closed those, so the adoption already dropped them here.
pub fn rehide_held(layout: &mut Option<PaneNode>, held: &[Uuid]) -> Vec<Uuid> {
    let listed = layout
        .as_ref()
        .map(PaneNode::collect_instances)
        .unwrap_or_default();
    let mut gone = Vec::new();
    for &iid in held {
        if listed.contains(&iid) {
            remove(layout, iid);
        } else {
            gone.push(iid);
        }
    }
    gone
}

/// Reads of one project's shared layout file, numbered as they begin. A read
/// is applied once this machine has compared it with its own layout, adopting
/// a peer's newer edit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LayoutReads {
    started: u64,
    applied: u64,
}

impl LayoutReads {
    /// Number a read as it begins.
    pub fn begin(&mut self) -> u64 {
        self.started += 1;
        self.started
    }

    /// Read `ticket`'s result has been applied.
    pub fn applied(&mut self, ticket: u64) {
        self.applied = self.applied.max(ticket);
    }

    /// The reads begun so far. Only a later one can show what peers wrote
    /// after this moment.
    pub fn mark(&self) -> u64 {
        self.started
    }
}

/// How long a close past its deadline waits for reads of the shared layout
/// before the user decides: several polls, each of which may be slow over SSH.
pub const LAYOUT_READ_WAIT: Duration = Duration::from_secs(30);

/// A layout-shared project that a close past its deadline touches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LayoutWait {
    /// Its [`LayoutReads::mark`] when the deadline was first seen passed.
    pub mark: u64,
    pub reads: LayoutReads,
    /// A read of it can begin: it is connected and its layout has a place.
    pub readable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExpiredCloseSync {
    /// Every shared layout has been read since the deadline.
    Finish,
    /// A read is still to come.
    Wait,
    /// One can't be read, or its reads didn't land in time: Close or Keep is
    /// the user's call.
    Ask,
}

/// What a close whose countdown ran out does about the shared layouts it
/// touches, `waited` after the deadline was first seen passed. A machine that
/// slept through the countdown wakes with peers' edits unread, and the final
/// close is stamped with the wall clock: finished first, it would outrank and
/// overwrite them. So it waits for a read begun after the deadline, but not
/// for one that can't begin or never lands.
pub fn expired_close_sync(
    projects: impl IntoIterator<Item = LayoutWait>,
    waited: Duration,
) -> ExpiredCloseSync {
    let mut unread = false;
    for project in projects {
        if project.reads.applied > project.mark {
            continue;
        }
        if !project.readable {
            return ExpiredCloseSync::Ask;
        }
        unread = true;
    }
    if !unread {
        ExpiredCloseSync::Finish
    } else if waited >= LAYOUT_READ_WAIT {
        ExpiredCloseSync::Ask
    } else {
        ExpiredCloseSync::Wait
    }
}

#[cfg(test)]
mod recoverable_close_policy_tests {
    use super::{
        CloseDecision, CloseEvidence, CloseFacts, CloseStage, ExpiredCloseSync, HeldLaunch,
        HeldView, LAYOUT_READ_WAIT, LayoutReads, LayoutWait, UndoLaunch, decide,
        departure_finalizes, exit_proves_closed, expired_close_sync, held_launch, may_finalize,
        rehide_held, session_may_outlive, undo_launch,
    };
    use crate::control::AgentState;
    use crate::{PaneNode, SplitDirection, TerminalLaunchReason, split};
    use std::time::Duration;
    use uuid::Uuid;

    fn quiet() -> CloseFacts {
        CloseFacts {
            status: AgentState::Idle,
            evidence: CloseEvidence::Title,
            attributable: true,
            awaiting_reply: false,
            another_tmux_client: false,
            session_may_outlive: false,
            launch_id: Some(Uuid::new_v4()),
            binding_rev: 3,
            input_rev: 7,
            completion_rev: 2,
            shell_marks: 0,
        }
    }

    #[test]
    fn unknown_close_holds_without_forcing_and_rechecks_at_expiry() {
        for facts in [
            CloseFacts {
                evidence: CloseEvidence::Quiet,
                ..quiet()
            },
            CloseFacts {
                evidence: CloseEvidence::Bell,
                ..quiet()
            },
            CloseFacts {
                evidence: CloseEvidence::Output,
                ..quiet()
            },
            CloseFacts {
                evidence: CloseEvidence::Settling,
                attributable: false,
                ..quiet()
            },
        ] {
            for ask_busy in [true, false] {
                assert_eq!(
                    decide(facts, ask_busy),
                    CloseDecision::Hold { forced: false }
                );
            }
            assert!(may_finalize(facts, facts, false));
            assert!(!may_finalize(
                facts,
                CloseFacts {
                    input_rev: 8,
                    ..facts
                },
                false
            ));
        }
        for status in [
            AgentState::Working,
            AgentState::Blocked,
            AgentState::Starting,
        ] {
            assert_eq!(
                decide(CloseFacts { status, ..quiet() }, true),
                CloseDecision::Ask
            );
        }
    }

    #[test]
    fn shell_work_requires_a_checked_empty_prompt_for_idle_only() {
        use super::{CloseClass, CloseReason, PromptLine, ShellReading, close_class, close_reason};
        use crate::pane_work::{PaneFacts, ShellFacts, close_reading};

        let at_prompt = ShellReading {
            at_prompt: true,
            busy: false,
            line: PromptLine::Empty,
            marks: 4,
        };
        let marked = ShellFacts {
            reading: at_prompt,
            command_started: false,
            child: Some(false),
            prompt_by_foreground: false,
        };
        let unmarked = ShellFacts {
            reading: ShellReading {
                at_prompt: false,
                ..at_prompt
            },
            ..marked
        };
        for (shell, class, reason) in [
            (marked, CloseClass::Quiet, None),
            (
                ShellFacts {
                    prompt_by_foreground: true,
                    ..unmarked
                },
                CloseClass::Quiet,
                None,
            ),
            (
                unmarked,
                CloseClass::Unknown,
                Some(CloseReason::UnmarkedPrompt),
            ),
            (
                ShellFacts {
                    child: None,
                    ..marked
                },
                CloseClass::Unknown,
                Some(CloseReason::UncheckedChild),
            ),
            (
                ShellFacts {
                    reading: ShellReading {
                        line: PromptLine::Text,
                        ..at_prompt
                    },
                    ..marked
                },
                CloseClass::Unknown,
                Some(CloseReason::UnsentLine),
            ),
            (
                ShellFacts {
                    reading: ShellReading {
                        line: PromptLine::Unchecked,
                        ..at_prompt
                    },
                    ..marked
                },
                CloseClass::Unknown,
                Some(CloseReason::UncheckedLine),
            ),
            (
                ShellFacts {
                    command_started: true,
                    ..unmarked
                },
                CloseClass::Asks,
                Some(CloseReason::Command),
            ),
            (
                ShellFacts {
                    child: Some(true),
                    ..marked
                },
                CloseClass::Asks,
                Some(CloseReason::Command),
            ),
            (
                ShellFacts {
                    reading: ShellReading {
                        busy: true,
                        ..at_prompt
                    },
                    ..marked
                },
                CloseClass::Asks,
                Some(CloseReason::Background),
            ),
        ] {
            let (status, evidence, attributable) = close_reading(&PaneFacts::Shell(shell));
            let facts = CloseFacts {
                status,
                evidence,
                attributable,
                ..quiet()
            };
            assert_eq!(close_class(facts), class);
            assert_eq!(close_reason(facts), reason);
            let decision = if class == CloseClass::Asks {
                CloseDecision::Ask
            } else {
                CloseDecision::Hold { forced: false }
            };
            assert_eq!(decide(facts, true), decision);
        }
    }

    #[test]
    fn a_provider_switch_keeps_visible_work_distinct_from_uncertain_idle() {
        use super::{CloseClass, CloseReason, close_class, close_reason};
        use crate::AgentActivityState;
        use crate::pane_work::{PaneFacts, Report, close_reading};
        let settling = Report {
            level: AgentActivityState::Idle,
            source: CloseEvidence::Hook,
            attributable: false,
            background: false,
            booting: false,
            restoring: false,
        };
        for (report, class, reason) in [
            (settling, CloseClass::Unknown, CloseReason::ProviderSettling),
            (
                Report {
                    level: AgentActivityState::Working,
                    ..settling
                },
                CloseClass::Asks,
                CloseReason::ProviderSettling,
            ),
            (
                Report {
                    level: AgentActivityState::Blocked,
                    ..settling
                },
                CloseClass::Asks,
                CloseReason::ProviderSettling,
            ),
            (
                Report {
                    source: CloseEvidence::Bell,
                    attributable: true,
                    level: AgentActivityState::Done,
                    ..settling
                },
                CloseClass::Unknown,
                CloseReason::BellOnly,
            ),
            (
                Report {
                    attributable: true,
                    level: AgentActivityState::Working,
                    booting: true,
                    ..settling
                },
                CloseClass::Unknown,
                CloseReason::UnconfirmedIdle,
            ),
            (
                Report {
                    attributable: true,
                    level: AgentActivityState::Working,
                    restoring: true,
                    ..settling
                },
                CloseClass::Unknown,
                CloseReason::UnconfirmedIdle,
            ),
            (
                Report {
                    attributable: true,
                    level: AgentActivityState::Working,
                    source: CloseEvidence::Marker,
                    ..settling
                },
                CloseClass::Asks,
                CloseReason::Working,
            ),
            (
                Report {
                    attributable: true,
                    background: true,
                    ..settling
                },
                CloseClass::Asks,
                CloseReason::Background,
            ),
        ] {
            let (status, evidence, attributable) = close_reading(&PaneFacts::Agent(report));
            let facts = CloseFacts {
                status,
                evidence,
                attributable,
                ..quiet()
            };
            assert_eq!(close_class(facts), class);
            assert_eq!(close_reason(facts), Some(reason));
        }
    }

    #[test]
    fn idle_agent_close_uses_rechecked_countdown() {
        for evidence in [
            CloseEvidence::Title,
            CloseEvidence::Screen,
            CloseEvidence::Hook,
            CloseEvidence::Program,
        ] {
            for status in [AgentState::Idle, AgentState::Done] {
                let facts = CloseFacts {
                    status,
                    evidence,
                    ..quiet()
                };
                assert_eq!(decide(facts, true), CloseDecision::Hold { forced: false });
                assert!(may_finalize(facts, facts, false));
            }
        }
    }

    #[test]
    fn working_agent_close_asks_and_confirm_counts_down_without_recheck() {
        let facts = CloseFacts {
            status: AgentState::Working,
            ..quiet()
        };
        assert_eq!(decide(facts, true), CloseDecision::Ask);
        assert!(may_finalize(facts, facts, true));
    }

    #[test]
    fn busy_close_with_setting_off_counts_down_without_asking() {
        assert_eq!(
            decide(
                CloseFacts {
                    status: AgentState::Working,
                    ..quiet()
                },
                false
            ),
            CloseDecision::Hold { forced: true }
        );
        assert_eq!(
            decide(quiet(), false),
            CloseDecision::Hold { forced: false }
        );
    }

    #[test]
    fn expiry_rechecks_and_turns_started_work_into_a_decision() {
        let before = quiet();
        for now in [
            CloseFacts {
                status: AgentState::Working,
                ..before
            },
            CloseFacts {
                status: AgentState::Done,
                ..before
            },
            CloseFacts {
                binding_rev: 4,
                ..before
            },
            CloseFacts {
                input_rev: 8,
                ..before
            },
            CloseFacts {
                completion_rev: 3,
                ..before
            },
            CloseFacts {
                shell_marks: 2,
                ..before
            },
            CloseFacts {
                launch_id: Some(Uuid::new_v4()),
                ..before
            },
            CloseFacts {
                attributable: false,
                ..before
            },
            CloseFacts {
                awaiting_reply: true,
                ..before
            },
            CloseFacts {
                another_tmux_client: true,
                ..before
            },
        ] {
            assert!(!may_finalize(before, now, false), "{now:?}");
        }
    }

    #[test]
    fn forced_close_skips_expiry_recheck() {
        assert!(may_finalize(
            quiet(),
            CloseFacts {
                status: AgentState::Working,
                attributable: false,
                ..quiet()
            },
            true
        ));
    }

    #[test]
    fn pending_turn_or_second_tmux_client_never_proves_quiet() {
        for facts in [
            CloseFacts {
                awaiting_reply: true,
                ..quiet()
            },
            CloseFacts {
                another_tmux_client: true,
                ..quiet()
            },
        ] {
            assert_eq!(decide(facts, true), CloseDecision::Ask);
        }
    }

    #[test]
    fn shell_requires_current_prompt_evidence_and_exit_is_immediate() {
        assert_eq!(
            decide(
                CloseFacts {
                    evidence: CloseEvidence::ShellPrompt,
                    ..quiet()
                },
                true
            ),
            CloseDecision::Hold { forced: false }
        );
        assert_eq!(
            decide(
                CloseFacts {
                    status: AgentState::Exited,
                    evidence: CloseEvidence::Process,
                    ..quiet()
                },
                true
            ),
            CloseDecision::Immediate
        );
    }

    #[test]
    fn undo_restarts_only_a_queued_restart() {
        let reason = TerminalLaunchReason::Recovery;
        assert_eq!(held_launch(true, Some(reason)), HeldLaunch::Restart);
        assert_eq!(
            held_launch(false, Some(reason)),
            HeldLaunch::Starting(reason)
        );
        assert_eq!(held_launch(false, None), HeldLaunch::Settled);
        for view in [HeldView::Running, HeldView::Ended, HeldView::Missing] {
            assert_eq!(undo_launch(HeldLaunch::Restart, view), UndoLaunch::Restart);
        }
        // A reconnect in flight over the old, exited client, and a restore that
        // had no terminal yet: both attach again, never restart.
        for reason in [
            TerminalLaunchReason::Recovery,
            TerminalLaunchReason::Restore,
            TerminalLaunchReason::NewPane,
        ] {
            for view in [HeldView::Ended, HeldView::Missing] {
                assert_eq!(
                    undo_launch(HeldLaunch::Starting(reason), view),
                    UndoLaunch::Launch(reason)
                );
            }
            assert_eq!(
                undo_launch(HeldLaunch::Starting(reason), HeldView::Running),
                UndoLaunch::Resume,
                "a live terminal is never replaced"
            );
        }
        assert_eq!(
            undo_launch(HeldLaunch::Settled, HeldView::Running),
            UndoLaunch::Resume
        );
        assert_eq!(
            undo_launch(HeldLaunch::Settled, HeldView::Ended),
            UndoLaunch::Resume
        );
        assert_eq!(
            undo_launch(HeldLaunch::Settled, HeldView::Missing),
            UndoLaunch::Launch(TerminalLaunchReason::Recovery)
        );
    }

    #[test]
    fn only_panes_whose_close_kills_a_tmux_session_may_outlive_it() {
        // Local: only with a recorded session.
        assert!(session_may_outlive(false, None, true));
        assert!(!session_may_outlive(false, None, false));
        // Remote: a Unix host always runs the pane in tmux; Windows never.
        assert!(session_may_outlive(false, Some(true), false));
        assert!(!session_may_outlive(false, Some(false), true));
        // A literal command runs no tmux, wherever it is.
        for remote_unix in [None, Some(true), Some(false)] {
            assert!(!session_may_outlive(true, remote_unix, true));
        }
    }

    #[test]
    fn tmux_pane_that_only_looks_dead_asks_and_keeps_its_undo() {
        // A pane that never connected, a restart whose kill failed, and a
        // detached client all leave the session, and maybe the agent, running.
        for status in [
            AgentState::NotRunning,
            AgentState::Failed,
            AgentState::Exited,
        ] {
            let tmux = CloseFacts {
                status,
                evidence: CloseEvidence::Process,
                session_may_outlive: true,
                ..quiet()
            };
            assert_eq!(decide(tmux, true), CloseDecision::Ask, "{status:?}");
            assert_eq!(
                decide(tmux, false),
                CloseDecision::Hold { forced: true },
                "{status:?}"
            );
            assert!(!exit_proves_closed(tmux), "{status:?}");
            let direct = CloseFacts {
                session_may_outlive: false,
                ..tmux
            };
            assert_eq!(decide(direct, true), CloseDecision::Immediate, "{status:?}");
            assert_eq!(exit_proves_closed(direct), status == AgentState::Exited);
        }
    }

    #[test]
    fn tmux_client_exiting_during_a_quiet_countdown_needs_a_decision() {
        let before = CloseFacts {
            session_may_outlive: true,
            ..quiet()
        };
        assert_eq!(decide(before, true), CloseDecision::Hold { forced: false });
        let now = CloseFacts {
            status: AgentState::Exited,
            evidence: CloseEvidence::Process,
            ..before
        };
        assert!(!exit_proves_closed(now));
        assert!(!may_finalize(before, now, false));
        // Without a session behind it, the exit itself finishes the close.
        let direct = CloseFacts {
            session_may_outlive: false,
            ..now
        };
        assert!(exit_proves_closed(direct));
    }

    #[test]
    fn adopted_layout_keeps_held_panes_hidden_at_their_new_place() {
        let id = Uuid::from_u128;
        // A peer moved pane 2 and split 3 off it while 2 was held here.
        let mut adopted = Some(PaneNode::leaf(id(1)));
        split(&mut adopted, id(1), SplitDirection::Vertical, id(2));
        split(&mut adopted, id(2), SplitDirection::Horizontal, id(3));
        let durable = adopted.clone();
        let gone = rehide_held(&mut adopted, &[id(2), id(4)]);
        // Pane 4 is no longer listed: the peer closed it.
        assert_eq!(gone, vec![id(4)]);
        let shown = adopted.as_ref().unwrap().collect_instances();
        assert_eq!(shown, vec![id(1), id(3)]);
        assert!(durable.unwrap().find_path(id(2)).is_some());
    }

    #[test]
    fn leaving_finishes_only_running_countdowns() {
        assert!(departure_finalizes(CloseStage::CountingDown));
        for stage in [
            CloseStage::Checking,
            CloseStage::AwaitingDecision,
            CloseStage::Undoing,
        ] {
            assert!(!departure_finalizes(stage), "{stage:?}");
        }
    }

    #[test]
    fn an_expired_close_waits_for_a_layout_read_begun_after_its_deadline() {
        let soon = Duration::from_secs(1);
        let shared = |mark, reads| LayoutWait {
            mark,
            reads,
            readable: true,
        };
        let mut reads = LayoutReads::default();
        // A read in flight across the sleep began before the deadline.
        let before = reads.begin();
        let mark = reads.mark();
        reads.applied(before);
        assert_eq!(
            expired_close_sync([shared(mark, reads)], soon),
            ExpiredCloseSync::Wait
        );
        // A read the push dropped, or that failed, was never applied.
        let dropped = reads.begin();
        assert_eq!(
            expired_close_sync([shared(mark, reads)], soon),
            ExpiredCloseSync::Wait
        );
        let fresh = reads.begin();
        reads.applied(fresh);
        assert_eq!(
            expired_close_sync([shared(mark, reads)], soon),
            ExpiredCloseSync::Finish
        );
        // An older read landing late doesn't undo it.
        reads.applied(dropped);
        assert_eq!(
            expired_close_sync([shared(mark, reads)], soon),
            ExpiredCloseSync::Finish
        );
        // Every shared project the close touches must have been read.
        let other = LayoutReads::default();
        assert_eq!(
            expired_close_sync([shared(mark, reads), shared(other.mark(), other)], soon),
            ExpiredCloseSync::Wait
        );
        // A close touching no shared layout finishes at its deadline.
        assert_eq!(expired_close_sync([], soon), ExpiredCloseSync::Finish);
    }

    #[test]
    fn an_expired_close_asks_when_its_shared_layout_cant_be_read() {
        let unread = LayoutReads::default();
        let waiting = LayoutWait {
            mark: unread.mark(),
            reads: unread,
            readable: true,
        };
        // Offline, reconnecting, or with nowhere to read: ask at once.
        let offline = LayoutWait {
            readable: false,
            ..waiting
        };
        assert_eq!(
            expired_close_sync([offline], Duration::ZERO),
            ExpiredCloseSync::Ask
        );
        assert_eq!(
            expired_close_sync([waiting, offline], Duration::ZERO),
            ExpiredCloseSync::Ask
        );
        // Reads that don't land (no file, failing SSH) get a bounded wait.
        assert_eq!(
            expired_close_sync([waiting], LAYOUT_READ_WAIT - Duration::from_secs(1)),
            ExpiredCloseSync::Wait
        );
        assert_eq!(
            expired_close_sync([waiting], LAYOUT_READ_WAIT),
            ExpiredCloseSync::Ask
        );
        // A project read since the deadline needs nothing more, even if it
        // has since gone offline.
        let mut reads = LayoutReads::default();
        let mark = reads.mark();
        let read = reads.begin();
        reads.applied(read);
        let read_then_offline = LayoutWait {
            mark,
            reads,
            readable: false,
        };
        assert_eq!(
            expired_close_sync([read_then_offline], LAYOUT_READ_WAIT),
            ExpiredCloseSync::Finish
        );
    }
}
