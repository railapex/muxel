//! Auto beside a question that's for a person to answer. The agent's screen is drawn into
//! the pane as Claude and Codex draw it; the program there only keeps it open.
use super::control_api::SUBMIT_DELAY_MS;
use super::default_markers;
use super::diff_refresh_tests::{Main, with_app};
use crate::test_support::{short_temp_path, show_output};
use gpui::{AppContext as _, Entity, TestAppContext};
use muxel_core::autopilot::{STABLE_TICKS_REQUIRED, WAITING_TICKS};
use muxel_terminal::{AgentStatus, CommandSpec, TerminalLaunch, TerminalSession, TerminalView};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Claude's own question. Its label has the box of a task that's left.
const QUESTION: &[&str] = &[
    "❯ Ask me which one comes first.",
    "────────────────────────────────────────",
    " ☐ Order",
    "",
    "Which one comes first?",
    "",
    "❯ 1. Alpha",
    "     Do Alpha.",
    "  2. Beta",
    "     Do Beta.",
    "  3. Type something.",
    "────────────────────────────────────────",
    "  4. Chat about this",
    "",
    "Enter to select · ↑/↓ to navigate · Esc to cancel",
];

/// It asks for permission, and what it said before is still on the screen.
const PERMISSION: &[&str] = &[
    "● Phase 1 is done. Want me to continue?",
    "",
    "❯ yes",
    "",
    "● Write(note.txt)",
    "",
    "────────────────────────────────────────",
    " Create file",
    " note.txt",
    "╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌",
    "  1 hi",
    "╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌",
    " Do you want to create note.txt?",
    " ❯ 1. Yes",
    "   2. Yes, and switch to accept edits",
    "   3. No",
    "",
    " Esc to cancel · Tab to amend",
];

/// Codex asks about its folder, in a pane that's too short for the answers.
const TRUST: &[&str] = &[
    "  Folder access",
    "  D:/demo",
    "",
    "  Trust this folder? Codex can read, edit, and run files here, subject to",
    "  your permission settings.",
];

/// Claude's plan, which offers no Esc.
const PLAN: &[&str] = &[
    "  ☐ Phase 2",
    "",
    "────────────────────────────────────────",
    " Ready to code?",
    "",
    " Here is Claude's plan:",
    " ╭────────────────────────────────╮",
    " │ 1. Fix the parser's error path │",
    " ╰────────────────────────────────╯",
    "",
    " Claude has written up a plan and is ready to execute. Would you like to",
    " proceed?",
    "",
    " ❯ 1. Yes, and auto-accept edits",
    "   2. Yes, and manually approve edits",
    "   3. No, keep planning",
];

/// The same, with the cursor on the second choice.
const PLAN_SECOND: &[&str] = &[
    "  ☐ Phase 2",
    "",
    "────────────────────────────────────────",
    " Claude has written up a plan and is ready to execute. Would you like to",
    " proceed?",
    "",
    "   1. Yes, and auto-accept edits",
    " ❯ 2. Yes, and manually approve edits",
    "   3. No, keep planning",
];

/// A permission question in a pane with 30 columns.
const NARROW: &[&str] = &[
    "  ☐ Phase 2",
    "",
    "──────────────────────────────",
    " Create file",
    " settings_view.rs",
    "╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌",
    "  1 //! The settings page.",
    "╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌",
    " Do you want to create",
    " settings_view.rs?",
    " ❯ 1. Yes",
    "   2. Yes, and switch to",
    "      accept edits",
    "      (auto-approve file edits",
    "      and common file commands)",
    "      for this session",
    "      (shift+tab)",
    "   3. No",
    "",
    " Esc to cancel · Tab to amend",
];

/// Codex's question while a person writes notes on it. That's a prompt like its own, and a
/// status line of tmux's below can look like the one that muxel knows its own by.
const NOTES: &[&str] = &[
    "  ☐ Phase 2",
    "",
    "  Question 1/1 (1 unanswered)",
    "  Which one?",
    "",
    "  › 1. Alpha  Do Alpha.",
    "    2. Beta   Do Beta.",
    "",
    "  › \x1b[2mAdd notes\x1b[22m",
    "",
    "  tab or esc to clear notes | enter to submit answer",
    " demo-1 · agents",
];

/// A question that muxel doesn't know.
const UNKNOWN: &[&str] = &[
    "  ☐ Phase 2",
    "",
    "────────────────────────────────────────",
    " Which branch is it?",
    "",
    " ❯ main",
    "   A new one",
];

/// Claude's empty prompt, with a task that's left.
const PROMPT: &[&str] = &[
    "● Phase 1 is done.",
    "",
    "  ☐ Phase 2",
    "",
    "────────────────────────────────────────",
    "❯ \x1b[2mTry \"fix lint errors\"\x1b[22m",
    "────────────────────────────────────────",
];

/// Codex's empty prompt, with a task that's left.
const CODEX_PROMPT: &[&str] = &[
    "• Phase 1 is done.",
    "",
    "  ☐ Phase 2",
    "",
    "› \x1b[2mAsk Codex to do anything\x1b[22m",
    "",
    "  gpt-5.4 high · demo",
];

struct Pane {
    id: Uuid,
    view: Entity<TerminalView>,
    session: Arc<TerminalSession>,
    dir: PathBuf,
}

impl Pane {
    /// Open a pane that muxel started `agent` in, or only a shell. Its program writes
    /// something once there's a file `late`.
    fn open(cx: &mut TestAppContext, main: &Main, agent: Option<&str>) -> Self {
        #[cfg(windows)]
        let (program, flags, line, script) = (
            "cmd.exe",
            "/D /Q /C",
            r"echo ready& cmd /D /Q /C .\wait.cmd",
            (
                "wait.cmd",
                "@echo off\r\n:wait\r\nif not exist late (ping -n 2 127.0.0.1 >nul & goto wait)\r\n\
                 echo Do you want it?\r\necho.>shown\r\nping -n 600 127.0.0.1 >nul\r\n",
            ),
        );
        #[cfg(unix)]
        let (program, flags, line, script) = (
            "/bin/sh",
            "-c",
            "stty -echo; echo ready; sh ./wait; :",
            (
                "wait",
                "while [ ! -e late ]; do sleep 0.2; done; echo 'Do you want it?'; : >shown; sleep 600",
            ),
        );
        let dir = short_temp_path();
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join(script.0), script.1).unwrap();
        let args = flags.split(' ').chain([line]).map(String::from).collect();
        let (working, blocked) = default_markers(agent.or(Some(program)));
        let spec = CommandSpec::program(program, args)
            .with_cwd(dir.to_string_lossy())
            .with_status_program(agent.map(String::from))
            .with_markers(working, blocked);
        let id = Uuid::new_v4();
        let view = main.update(cx, |app, window, cx| {
            let launch = TerminalLaunch::spawn(spec, (80, 24)).unwrap();
            let view = cx.new(|cx| TerminalView::new(launch, id, Instant::now(), window, cx));
            app.terminals.insert(id, view.clone());
            view
        });
        let session = view.read_with(cx, |view, _| view.session().clone());
        let pane = Self {
            id,
            view,
            session,
            dir,
        };
        pane.until(cx, "it never started", |view| {
            view.visible_text().contains("ready")
        });
        pane
    }

    fn until(&self, cx: &mut TestAppContext, what: &str, done: impl Fn(&TerminalView) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !self.view.read_with(cx, |view, _| done(view)) {
            let screen = self.view.read_with(cx, |view, _| view.visible_text());
            assert!(Instant::now() < deadline, "{what}: {screen}");
            cx.executor().advance_clock(Duration::from_secs(1));
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Draw `rows`, and let the agent be still. Only a prompt has the cursor, before its dim
    /// suggestion.
    fn draw(&self, cx: &mut TestAppContext, rows: &[&str]) {
        let drawn: String = rows.iter().map(|row| format!("{row}\x1b[K\r\n")).collect();
        let mut cursor = String::from("\x1b[?25l");
        for (row, text) in rows.iter().enumerate() {
            if let Some((marker, _)) = text.split_once("\x1b[2m") {
                cursor = format!("\x1b[?25h\x1b[{};{}H", row + 1, marker.chars().count() + 1);
            }
        }
        self.session
            .process_probe_output(format!("\x1b[?2004h\x1b[H{drawn}\x1b[J{cursor}").as_bytes());
        // The status follows.
        self.session.clear_bell();
        cx.run_until_parked();
        self.until(cx, "it never came to rest", |view| {
            view.status() != AgentStatus::Working
        });
        // The screen isn't read for it again within 50 ms.
        std::thread::sleep(Duration::from_millis(60));
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
    }

    fn switch_auto_on(&self, cx: &mut TestAppContext, main: &Main) {
        main.update(cx, |app, _, cx| app.toggle_auto_continue(self.id, cx));
    }

    /// Give Auto `ticks` seconds, or until it types. Whether it did.
    fn types(&self, cx: &mut TestAppContext, main: &Main, ticks: u32) -> bool {
        let before = self.session.typed().0;
        for _ in 0..ticks {
            show_output(cx, &self.session);
            main.update(cx, |app, _, cx| app.tick_auto_continue(cx));
            cx.run_until_parked();
            if self.session.typed().0 != before {
                return true;
            }
        }
        false
    }

    /// Whether Enter followed the message.
    fn enters(&self, cx: &mut TestAppContext) -> bool {
        let before = self.session.typed().0;
        cx.executor()
            .advance_clock(Duration::from_millis(SUBMIT_DELAY_MS));
        show_output(cx, &self.session);
        self.session.typed().0 != before
    }

    /// Give Auto three minutes at a question. What it did wrong, if it has to tell the
    /// person `told` times.
    fn leaves_it(&self, cx: &mut TestAppContext, main: &Main, told: usize) -> Option<String> {
        if self.types(cx, main, 3 * WAITING_TICKS) {
            let entered = self.enters(cx);
            return Some(format!("typed, Enter: {entered}"));
        }
        let times = main.update(cx, |app, _, _| {
            let titles = app.notifications.iter().map(|n| &n.title);
            let waiting = "Auto-continue is waiting for ";
            titles.filter(|title| title.starts_with(waiting)).count()
        });
        (times != told).then(|| format!("told {times} times"))
    }
}

fn with_pane(agent: Option<&str>, run: impl FnOnce(&mut TestAppContext, &Main, &Pane)) {
    with_app(|cx, main, _| {
        let pane = Pane::open(cx, main, agent);
        run(cx, main, &pane);
        main.update(cx, |app, _, _| app.auto.clear());
        pane.session.kill();
        pane.until(cx, "it didn't end", TerminalView::exited);
        let _ = std::fs::remove_dir_all(&pane.dir);
    });
}

/// Enter takes the first choice, and that's for a person to say, whoever started the agent and
/// whenever Auto is switched on. It tells them of it where the pane's status doesn't.
#[test]
fn auto_leaves_an_agents_questions_to_the_person() {
    let mut wrong = Vec::new();
    for (what, card, agent, told) in [
        ("question", QUESTION, "claude", 0),
        ("permission", PERMISSION, "claude", 0),
        ("permission in a narrow pane", NARROW, "claude", 0),
        ("a plan", PLAN, "claude", 0),
        ("a plan, on the second choice", PLAN_SECOND, "claude", 1),
        ("folder trust", TRUST, "codex", 0),
        ("notes on a question", NOTES, "codex", 1),
    ] {
        for (by, agent, told) in [("muxel", Some(agent), told), ("a shell", None, 1)] {
            with_pane(agent, |cx, main, pane| {
                pane.draw(cx, card);
                pane.switch_auto_on(cx, main);
                let did = pane.leaves_it(cx, main, told);
                wrong.extend(did.map(|did| format!("{what}, started by {by}: {did}")));
            });
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// muxel can't know every question. But it takes the place of the agent's prompt.
#[test]
fn auto_types_only_while_the_prompt_is_there() {
    for agent in [Some("claude"), None] {
        with_pane(agent, |cx, main, pane| {
            pane.draw(cx, PROMPT);
            pane.switch_auto_on(cx, main);
            assert!(!pane.types(cx, main, 1), "it was too quick");
            pane.draw(cx, UNKNOWN);
            assert_eq!(pane.leaves_it(cx, main, 1), None, "{agent:?}");
            pane.draw(cx, PROMPT);
            assert!(pane.types(cx, main, 2 * STABLE_TICKS_REQUIRED), "{agent:?}");
        });
    }
}

/// The question comes up between the message and its Enter. Once it's answered, Auto starts
/// from the beginning.
#[test]
fn auto_withholds_enter_from_a_question_that_comes_up() {
    with_pane(None, |cx, main, pane| {
        pane.draw(cx, PROMPT);
        pane.switch_auto_on(cx, main);
        assert!(pane.types(cx, main, 2 * STABLE_TICKS_REQUIRED), "too late");
        // As `draw` does, without the time that it takes.
        let card = PERMISSION.join("\x1b[K\r\n");
        let card = format!("\x1b[?25l\x1b[H{card}\x1b[J");
        pane.session.process_probe_output(card.as_bytes());
        assert!(!pane.enters(cx), "it pressed Enter on the question");
        assert!(!pane.types(cx, main, WAITING_TICKS), "it answered");
        // One key can be the answer, and the prompt comes back as it was.
        pane.session.write_input(b"3");
        pane.draw(cx, PROMPT);
        assert!(pane.types(cx, main, 2 * STABLE_TICKS_REQUIRED), "too late");
        assert!(pane.enters(cx), "it never pressed Enter");
    });
}

/// Claude hides its cursor for as long as it draws, and then there's no prompt to be seen. If
/// that lasts, it can be a question that muxel doesn't know.
#[test]
fn auto_presses_enter_if_the_prompt_is_gone_for_a_moment_only() {
    for (gone_ms, sends) in [(100, true), (600, false)] {
        with_pane(Some("claude"), |cx, main, pane| {
            let pass = |cx: &mut TestAppContext, ms: u64| {
                for _ in 0..ms / 25 {
                    cx.executor().advance_clock(Duration::from_millis(25));
                    cx.run_until_parked();
                }
            };
            pane.draw(cx, PROMPT);
            pane.switch_auto_on(cx, main);
            assert!(pane.types(cx, main, 2 * STABLE_TICKS_REQUIRED), "too late");
            let typed = pane.session.typed().0;
            pane.session.process_probe_output(b"\x1b[?25l");
            assert!(!pane.enters(cx), "it pressed Enter without a prompt");
            pass(cx, gone_ms);
            assert_eq!(pane.session.typed().0, typed, "no prompt yet");
            pane.session.process_probe_output(b"\x1b[?25h");
            pass(cx, 100);
            let sent = pane.session.typed().0 != typed;
            assert_eq!(sent, sends, "the prompt was gone for {gone_ms} ms");
        });
    }
}

/// A pane without the focus shows its output up to 250 ms late.
#[test]
fn auto_withholds_enter_from_output_that_the_pane_does_not_show_yet() {
    with_pane(Some("claude"), |cx, main, pane| {
        pane.draw(cx, PROMPT);
        pane.switch_auto_on(cx, main);
        assert!(pane.types(cx, main, 2 * STABLE_TICKS_REQUIRED), "too late");
        let typed = pane.session.typed().0;
        cx.executor()
            .advance_clock(Duration::from_millis(SUBMIT_DELAY_MS - 100));
        cx.run_until_parked();
        std::fs::write(pane.dir.join("late"), "").unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        while !pane.dir.join("shown").exists() {
            assert!(Instant::now() < deadline, "the program wrote nothing");
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(200));
        assert!(pane.session.output_unparsed(), "the pane shows it already");
        assert!(
            !pane.enters(cx),
            "it pressed Enter before the question showed"
        );
        let screen = pane.view.read_with(cx, |view, _| view.visible_text());
        assert!(screen.contains("Do you want it?"), "{screen}");
        assert_eq!(pane.session.typed().0, typed);
    });
}

/// The menu of commands comes up below the message, in place of what muxel knows Codex's
/// prompt by.
#[test]
fn auto_sends_a_command_from_under_its_menu() {
    with_pane(Some("codex"), |cx, main, pane| {
        main.update(cx, |app, _, _| {
            app.settings.auto_continue_message = "/compact".into()
        });
        pane.draw(cx, CODEX_PROMPT);
        pane.switch_auto_on(cx, main);
        assert!(pane.types(cx, main, 2 * STABLE_TICKS_REQUIRED), "too late");
        let menu = "\x1b[5;3H/compact\x1b[J\r\n\r\n  /compact  summarize the chat\x1b[5;11H";
        pane.session.process_probe_output(menu.as_bytes());
        assert!(pane.enters(cx), "it never pressed Enter");
    });
}
