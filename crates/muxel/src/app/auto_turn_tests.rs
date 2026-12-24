//! Auto beside an agent that can't go on, or that does nothing with the messages. The agent
//! is drawn into the pane as Claude draws itself; the program there only keeps it open.
use super::claude_test_home;
use super::control_api::SUBMIT_DELAY_MS;
use super::diff_refresh_tests::{Fixture, Main, with_app};
use crate::test_support::{short_temp_path, show_output};
use gpui::{AppContext as _, Entity, TestAppContext};
use muxel_core::{AgentPreset, Instance};
use muxel_terminal::{CommandSpec, TerminalLaunch, TerminalSession, TerminalView};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

const LIMIT: &str = "You've hit your session limit · resets 1pm (America/Phoenix)";
/// An empty prompt, as Claude draws it.
const SUGGESTION: &str = "❯ \x1b[2mTry \"fix lint errors\"\x1b[22m";
const HOUR: usize = 60 * 60;

struct Pane {
    id: Uuid,
    view: Entity<TerminalView>,
    session: Arc<TerminalSession>,
    /// What stands above the input box.
    said: Vec<String>,
    /// Claude's own file of the conversation.
    file: PathBuf,
}

impl Pane {
    /// Open the pane with a task that's left, and switch Auto on. Claude's home is `home`.
    fn open(cx: &mut TestAppContext, main: &Main, fx: &Fixture, home: &std::path::Path) -> Self {
        #[cfg(windows)]
        let (program, flags, line) = (
            "cmd.exe",
            "/D /Q /C",
            "echo ready& ping -n 600 127.0.0.1 >nul",
        );
        #[cfg(unix)]
        let (program, flags, line) = ("/bin/sh", "-c", "stty -echo; echo ready; sleep 600; :");
        let args = flags.split(' ').chain([line]).map(String::from).collect();
        let spec = CommandSpec::program(program, args).with_status_program(Some("claude".into()));
        let conversation = Uuid::new_v4().to_string();
        let file = home
            .join(".claude/projects/demo")
            .join(format!("{conversation}.jsonl"));
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let mut instance = Instance::from_preset(fx.pid, &AgentPreset::claude());
        instance.session_id = Some(conversation);
        instance.session_path = Some(file.clone());
        let id = instance.id;
        let view = main.update(cx, |app, window, cx| {
            app.workspace.add_instance(instance);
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
            said: vec!["❯ go".into(), String::new(), "● Phase 1 is done.".into()],
            file,
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        while !pane.screen(cx).contains("ready") {
            assert!(Instant::now() < deadline, "{}", pane.screen(cx));
            cx.executor().advance_clock(Duration::from_secs(1));
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(20));
        }
        pane.draw_box(cx);
        main.update(cx, |app, _, cx| app.toggle_auto_continue(id, cx));
        pane
    }

    fn screen(&self, cx: &TestAppContext) -> String {
        self.view.read_with(cx, |view, _| view.visible_text())
    }

    /// Draw what has been said and `below` it. The cursor goes to the last row but one.
    fn draw(&self, cx: &mut TestAppContext, below: &[&str]) {
        let rows: Vec<&str> = self
            .said
            .iter()
            .map(String::as_str)
            .chain(["", "  ☐ Phase 2", ""])
            .chain(below.iter().copied())
            .collect();
        let rows = &rows[rows.len().saturating_sub(23)..];
        let drawn: String = rows.iter().map(|row| format!("{row}\x1b[K\r\n")).collect();
        let cursor = rows.len() - 1;
        self.session.process_probe_output(
            format!(
                "\x1b]7501;state=idle\x07\x1b[?2004h\x1b[?25h\x1b[H{drawn}\x1b[J\x1b[{cursor};3H"
            )
            .as_bytes(),
        );
        // The report of being idle reaches the view with it.
        self.session.clear_bell();
        cx.run_until_parked();
    }

    fn draw_box(&self, cx: &mut TestAppContext) {
        let rule = "─".repeat(40);
        self.draw(cx, &[&rule, SUGGESTION, &rule]);
    }

    /// A choice below the box, which has no cursor any more.
    fn draw_choice(&self, cx: &mut TestAppContext) {
        let rule = "─".repeat(40);
        let rows = [
            &rule,
            SUGGESTION,
            &rule,
            "What do you want to do?",
            "❯ Wait for the reset",
            "  Buy more",
        ];
        self.draw(cx, &rows);
    }

    /// The agent says `words` to Auto's message.
    fn answer(&mut self, cx: &mut TestAppContext, words: &str) {
        let answer = ["", "❯ continue", "", &format!("● {words}")].map(String::from);
        self.said.extend(answer);
        self.draw_box(cx);
    }

    /// Note Auto's message and `did` in Claude's file, `minutes` ago.
    fn note(&self, minutes: i64, did: &Value) {
        use std::io::Write as _;
        let at = (chrono::Utc::now() - chrono::Duration::minutes(minutes)).to_rfc3339();
        let entry = |kind: &str, content: &Value| json!({ "type": kind, "timestamp": at, "message": { "content": content } });
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.file)
            .unwrap();
        writeln!(file, "{}", entry("user", &json!("continue"))).unwrap();
        writeln!(file, "{}", entry("assistant", did)).unwrap();
    }

    /// Give Auto `ticks` seconds, or until it types. Whether it did.
    fn types(&self, cx: &mut TestAppContext, main: &Main, ticks: usize) -> bool {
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

    /// Give Auto `ticks` seconds beside an agent that does `answer` with each message,
    /// given its number. How many it got.
    fn run(
        &mut self,
        cx: &mut TestAppContext,
        main: &Main,
        ticks: usize,
        answer: impl Fn(&mut Self, &mut TestAppContext, usize),
    ) -> usize {
        let mut sent = 0;
        for _ in 0..ticks {
            if self.types(cx, main, 1) {
                assert!(self.enters(cx), "Enter was withheld");
                sent += 1;
                answer(self, cx, sent);
            }
        }
        sent
    }

    fn is_on(&self, cx: &mut TestAppContext, main: &Main) -> bool {
        main.update(cx, |app, _, _| app.auto_continue_on(self.id))
    }

    /// How often the feed said something that starts with `title`.
    fn told(cx: &mut TestAppContext, main: &Main, title: &str) -> usize {
        main.update(cx, |app, _, _| {
            let titles = app.notifications.iter().map(|n| &n.title);
            titles.filter(|told| told.starts_with(title)).count()
        })
    }
}

fn with_claude(run: impl Fn(&mut TestAppContext, &Main, &dyn Fn(&mut TestAppContext) -> Pane)) {
    let home = short_temp_path();
    std::fs::create_dir(&home).unwrap();
    let _home = claude_test_home(Some(home.clone()));
    with_app(|cx, main, fx| run(cx, main, &|cx| Pane::open(cx, main, fx, &home)));
    std::fs::remove_dir_all(&home).unwrap();
}

/// A limit passes by itself. The plan goes on after it only if Auto is still on.
#[test]
fn auto_waits_out_a_limit() {
    with_claude(|cx, main, open| {
        let mut pane = open(cx);
        let sent = pane.run(cx, main, HOUR, |pane, cx, _| pane.answer(cx, LIMIT));
        assert!(pane.is_on(cx, main), "off after {sent} messages");
        assert!((7..=12).contains(&sent), "{sent}");
        let slowing = "Auto-continue is slowing down for ";
        assert_eq!(Pane::told(cx, main, slowing), 1);
    });
}

/// Claude can ask there what to do, such as to buy more. That's for a person to say.
#[test]
fn auto_never_answers_a_choice_at_a_limit() {
    with_claude(|cx, main, open| {
        let mut pane = open(cx);
        // A person's own message met the limit.
        pane.said.push(format!("  ⎿  {LIMIT}"));
        pane.draw_choice(cx);
        assert!(!pane.types(cx, main, 60), "it answered the choice first");
        pane.draw_box(cx);
        let sent = pane.run(cx, main, 60, |pane, cx, _| pane.answer(cx, LIMIT));
        assert!(sent > 1, "{sent}");
        pane.draw_choice(cx);
        assert!(!pane.types(cx, main, HOUR), "it typed into the choice");
        // It comes up right after the message, before Enter.
        pane.draw_box(cx);
        assert!(pane.types(cx, main, HOUR), "it never went on");
        pane.draw_choice(cx);
        assert!(!pane.enters(cx), "it pressed Enter on the choice");
        assert!(pane.is_on(cx, main));
    });
}

/// What was typed stays in the prompt, for the person to send or to delete.
#[test]
fn auto_withholds_enter_once_it_is_switched_off() {
    for (what, switches) in [("off", 1), ("off and on", 2)] {
        with_claude(|cx, main, open| {
            let pane = open(cx);
            assert!(pane.types(cx, main, 60), "it never typed");
            for _ in 0..switches {
                main.update(cx, |app, _, cx| app.toggle_auto_continue(pane.id, cx));
            }
            assert!(!pane.enters(cx), "it was switched {what}");
        });
    }
}

/// Claude's file says whether it did anything, which new words on the screen don't. But
/// only the conversation that got Auto's message does, and a tool that changes nothing is
/// no work either.
#[test]
fn claudes_file_says_whether_it_worked() {
    let tool = json!([{ "type": "tool_use", "name": "Read", "input": {} }]);
    let words = json!([{ "type": "text", "text": "Phase 2 is next." }]);
    // A person's /clear, for one, leaves the pane with the file of an old conversation.
    let old = 60;
    for (what, did, minutes, same_words, goes_on) in [
        ("it works", &tool, 0, false, true),
        ("it uses a tool and says the same", &tool, 0, true, false),
        ("it only talks", &words, 0, false, false),
        ("it's an old file", &words, old, false, true),
    ] {
        with_claude(|cx, main, open| {
            let mut pane = open(cx);
            let sent = pane.run(cx, main, 900, |pane, cx, sent| {
                pane.note(minutes, did);
                let words = ["Phase 2 is next.", "On to phase 2.", "Now phase 2."];
                pane.answer(cx, words[if same_words { 0 } else { sent % 3 }]);
            });
            assert_eq!(pane.is_on(cx, main), goes_on, "{what}: {sent}");
            assert_eq!(sent > 20, goes_on, "{what}: {sent}");
            let stopped = Pane::told(cx, main, "Auto-continue stopped for ");
            assert_eq!(stopped, usize::from(!goes_on), "{what}");
        });
    }
}
