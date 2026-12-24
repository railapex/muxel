//! Auto in a pane whose shell started the agent, with real shells. The message is a command
//! that makes a folder, so the disk tells when a shell ran it.
use super::control_api::SUBMIT_DELAY_MS;
use super::diff_refresh_tests::{Main, with_app};
use crate::test_support::short_temp_path;
use gpui::{AppContext as _, Entity, TestAppContext};
use muxel_core::autopilot::{STABLE_TICKS_REQUIRED, WAITING_TICKS};
use muxel_terminal::{
    AgentStatus, CommandSpec, ShellCloseCheck, TerminalLaunch, TerminalSession, TerminalView,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

const MESSAGE: &str = "mkdir typed-by-auto";

/// The first line that the stand-in for an agent shows.
const STAND_IN: &str = "This is the stand-in";

/// The stand-in for an agent. It clears the screen, or takes the other one, and shows a
/// task that's left. Then it takes one line and ends, or it ends once told to. It's always
/// started by its path, so that no program on the machine takes its place.
#[cfg(windows)]
const AGENT: (&str, &str) = (
    "auto-stand-in.cmd",
    "@echo off\r
if \"%1\"==\"other\" echo \x1b[?1049h\r
echo \x1b[2J\x1b[HThis is the stand-in\r
echo 3 pending, 1 completed\r
if \"%1\"==\"told\" goto told\r
set /p line=\r
echo %line%>>got.txt\r
if \"%1\"==\"other\" echo \x1b[?1049l\r
exit /b\r
:told\r
if exist end exit /b\r
ping -n 2 127.0.0.1 >nul\r
goto told\r
",
);
#[cfg(unix)]
const AGENT: (&str, &str) = (
    "auto-stand-in",
    "[ \"$1\" = other ] && printf '\\033[?1049h'
printf '\\033[2J\\033[HThis is the stand-in\\n3 pending, 1 completed\\n'
if [ \"$1\" = told ]; then
    while [ ! -e end ]; do sleep 0.1; done
    exit
fi
read -r line
echo \"$line\" >>got.txt
[ \"$1\" = other ] && printf '\\033[?1049l'
exit 0
",
);

struct Shell {
    program: String,
    args: &'static [&'static str],
    /// Whether muxel puts its own marks around the prompt.
    marked: bool,
    /// The line that starts the agent there.
    agent: &'static str,
}

#[cfg(windows)]
fn powershell() -> Shell {
    Shell {
        program: "powershell.exe".into(),
        args: &["-NoProfile"],
        marked: true,
        agent: r"cmd /d /q /c .\auto-stand-in.cmd",
    }
}

#[cfg(windows)]
fn cmd() -> Shell {
    Shell {
        program: "cmd.exe".into(),
        args: &["/D"],
        marked: false,
        agent: r"cmd /d /q /c .\auto-stand-in.cmd",
    }
}

#[cfg(unix)]
fn bash() -> Shell {
    Shell {
        program: "/bin/bash".into(),
        args: &["--noprofile", "--norc", "-i"],
        marked: false,
        agent: "sh ./auto-stand-in",
    }
}

struct Pane {
    id: Uuid,
    dir: PathBuf,
    view: Entity<TerminalView>,
    session: Arc<TerminalSession>,
}

impl Pane {
    fn open(cx: &mut TestAppContext, main: &Main, shell: &Shell) -> Self {
        let dir = short_temp_path();
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join(AGENT.0), AGENT.1).unwrap();
        // As npm installs an agent for Git Bash.
        #[cfg(windows)]
        std::fs::write(
            dir.join("auto-stand-in"),
            "exec cmd //d //q //c '.\\auto-stand-in.cmd' \"$@\"\n",
        )
        .unwrap();
        let args = shell.args.iter().map(|arg| arg.to_string()).collect();
        let spec = CommandSpec::program(&shell.program, args).with_cwd(dir.to_string_lossy());
        let id = Uuid::new_v4();
        let view = main.update(cx, |app, window, cx| {
            app.settings.auto_continue_message = MESSAGE.into();
            let launch = TerminalLaunch::spawn(spec, (160, 24)).unwrap();
            let view = cx.new(|cx| TerminalView::new(launch, id, Instant::now(), window, cx));
            app.terminals.insert(id, view.clone());
            view
        });
        let session = view.read_with(cx, |view, _| view.session().clone());
        Self {
            id,
            dir,
            view,
            session,
        }
    }

    /// Enter `line` as a person does. Sent as plain input, it would count as unsent text.
    fn enter(&self, line: &str) {
        let line = format!("{line}\r");
        self.session.try_submit_input(line.as_bytes()).unwrap();
    }

    fn switch_auto(&self, cx: &mut TestAppContext, main: &Main) {
        main.update(cx, |app, _, cx| app.toggle_auto_continue(self.id, cx));
    }

    /// How many lines the agents have got, all of them Auto's message.
    fn got(&self) -> usize {
        let got = std::fs::read_to_string(self.dir.join("got.txt")).unwrap_or_default();
        assert!(got.lines().all(|line| line.trim() == MESSAGE), "{got}");
        got.lines().count()
    }

    fn shell_ran_it(&self) -> bool {
        self.dir.join("typed-by-auto").exists()
    }

    /// Let Auto and the pane go on until `done`.
    fn until(
        &self,
        cx: &mut TestAppContext,
        main: &Main,
        what: &str,
        mut done: impl FnMut(&TerminalView) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !self.view.read_with(cx, |view, _| done(view)) {
            let (status, screen) = self
                .view
                .read_with(cx, |view, _| (view.status(), view.visible_text()));
            assert!(Instant::now() < deadline, "{what}, {status:?}: {screen}");
            main.update(cx, |app, _, cx| app.tick_auto_continue(cx));
            cx.executor()
                .advance_clock(Duration::from_millis(SUBMIT_DELAY_MS));
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Give Auto `ticks` ticks on a screen that rests and still shows the task.
    fn rest(&self, cx: &mut TestAppContext, main: &Main, ticks: u32) {
        let (mut screen, mut still) = (String::new(), 0);
        self.until(cx, main, "the pane never came to rest", |view| {
            let now = view.visible_text();
            let same = view.status() == AgentStatus::Idle && now == screen;
            still = if same { still + 1 } else { 0 };
            screen = now;
            still > ticks || self.shell_ran_it()
        });
        assert!(!self.shell_ran_it(), "the shell ran it: {screen}");
        assert!(screen.contains("3 pending"), "{screen}");
    }

    /// Wait for the prompt, after `line` if there's one.
    #[cfg(unix)]
    fn prompts(&self, cx: &mut TestAppContext, main: &Main, line: &str) {
        self.until(cx, main, "the shell shows no prompt", |view| {
            let screen = view.visible_text();
            screen.contains(line) && screen.trim().ends_with(['>', '$', '#'])
        });
    }

    /// Start an agent at the prompt. Fails at once when anything but the stand-in comes up,
    /// so that the test never goes on beside another program.
    fn start(&self, cx: &mut TestAppContext, main: &Main, line: &str) {
        let mut before = String::new();
        self.until(cx, main, "the shell shows no prompt", |view| {
            before = view.visible_text().trim().to_owned();
            before.ends_with(['>', '$', '#'])
        });
        self.enter(line);
        self.until(cx, main, "the agent didn't start", |view| {
            let screen = view.visible_text();
            let now = screen.trim();
            let typed = now.strip_prefix(&before);
            let typing = typed.is_some_and(|typed| line.starts_with(typed.trim()));
            let agent = !typing && now.starts_with(STAND_IN);
            let known = typing || agent || STAND_IN.starts_with(now);
            assert!(known, "that wasn't the stand-in: {screen}");
            agent
        });
    }

    fn agent_gets_it(&self, cx: &mut TestAppContext, main: &Main, times: usize) {
        self.until(cx, main, "Auto didn't type to the agent", |_| {
            self.got() == times
        });
    }

    fn close(self, cx: &mut TestAppContext, main: &Main) {
        main.update(cx, |app, _, _| app.auto.clear());
        self.session.kill();
        self.until(cx, main, "the shell didn't end", TerminalView::exited);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn auto_waits_at_the_prompt_for_the_next_agent(shell: Shell) {
    with_app(|cx, main, _| {
        let pane = Pane::open(cx, main, &shell);
        pane.start(cx, main, shell.agent);
        pane.switch_auto(cx, main);
        pane.agent_gets_it(cx, main, 1);
        let facts = pane
            .session
            .shell_close_facts(&ShellCloseCheck::default(), false);
        assert_eq!(facts.reading.prompt_expected, shell.marked);
        // It has ended, and what it left on the screen still shows a task.
        pane.rest(cx, main, 4 * STABLE_TICKS_REQUIRED);
        // Text there is a command, and nothing that Auto waits for.
        pane.session.write_input(b"x");
        pane.rest(cx, main, WAITING_TICKS + STABLE_TICKS_REQUIRED);
        main.update(cx, |app, _, _| {
            let told: Vec<_> = app.notifications.iter().map(|n| &n.title).collect();
            assert!(told.is_empty(), "{told:?}");
        });
        pane.session.write_input(b"\x7f");
        let next = format!("{} other", shell.agent);
        pane.start(cx, main, &next);
        pane.agent_gets_it(cx, main, 2);
        // Only the other screen brings that line back.
        pane.until(cx, main, "it never took the other screen", |view| {
            view.visible_text().contains(&next)
        });
        pane.close(cx, main);
    });
}

/// The agent ends between Auto's text and its Enter.
fn auto_withholds_enter_from_the_shell(shell: Shell) {
    with_app(|cx, main, _| {
        let pane = Pane::open(cx, main, &shell);
        pane.start(cx, main, &format!("{} told", shell.agent));
        pane.rest(cx, main, 1);
        let before = pane.session.typed().0;
        pane.switch_auto(cx, main);
        main.update(cx, |app, _, cx| {
            for _ in 0..=STABLE_TICKS_REQUIRED {
                app.tick_auto_continue(cx);
            }
        });
        assert_eq!(pane.session.typed(), (before + 1, true));
        std::fs::write(pane.dir.join("end"), "").unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let shell = pane
                .session
                .shell_close_facts(&ShellCloseCheck::default(), false);
            let unmarked = !shell.reading.prompt_expected && shell.child == Some(false);
            if shell.reading.at_prompt || unmarked {
                break;
            }
            assert!(Instant::now() < deadline, "the agent didn't end");
            std::thread::sleep(Duration::from_millis(20));
        }
        cx.executor()
            .advance_clock(Duration::from_millis(SUBMIT_DELAY_MS));
        cx.run_until_parked();
        assert_eq!(pane.session.typed(), (before + 1, true));
        pane.close(cx, main);
    });
}

#[cfg(windows)]
#[test]
fn auto_waits_at_the_prompt_of_powershell() {
    auto_waits_at_the_prompt_for_the_next_agent(powershell());
}

#[cfg(windows)]
#[test]
fn auto_waits_at_the_prompt_of_cmd() {
    auto_waits_at_the_prompt_for_the_next_agent(cmd());
}

#[cfg(unix)]
#[test]
fn auto_waits_at_the_prompt_of_bash() {
    auto_waits_at_the_prompt_for_the_next_agent(bash());
}

/// A dev server, for one, can run on there behind the prompt.
#[cfg(unix)]
#[test]
fn auto_waits_at_the_prompt_of_bash_beside_a_job() {
    with_app(|cx, main, _| {
        let shell = bash();
        let pane = Pane::open(cx, main, &shell);
        pane.prompts(cx, main, "");
        // Without the number that bash gives it.
        let job = "{ sleep 600 & } 2>/dev/null";
        pane.enter(job);
        pane.prompts(cx, main, job);
        pane.start(cx, main, shell.agent);
        pane.switch_auto(cx, main);
        pane.agent_gets_it(cx, main, 1);
        pane.rest(cx, main, 4 * STABLE_TICKS_REQUIRED);
        pane.close(cx, main);
    });
}

#[cfg(windows)]
#[test]
fn auto_withholds_enter_from_powershell() {
    auto_withholds_enter_from_the_shell(powershell());
}

#[cfg(windows)]
#[test]
fn auto_withholds_enter_from_cmd() {
    auto_withholds_enter_from_the_shell(cmd());
}

#[cfg(unix)]
#[test]
fn auto_withholds_enter_from_bash() {
    auto_withholds_enter_from_the_shell(bash());
}

/// The script's own process has gone by the time the agent runs, so Git Bash seems to have
/// started nothing.
#[cfg(windows)]
#[test]
fn auto_types_to_an_agent_that_a_script_started_in_git_bash() {
    let Some(program) = muxel_core::resolved_git_bash_program() else {
        eprintln!("Git Bash isn't installed; skipped");
        return;
    };
    let shell = Shell {
        program: program.to_string_lossy().into_owned(),
        args: &["--noprofile", "--norc", "-i"],
        marked: false,
        agent: "sh ./auto-stand-in",
    };
    with_app(|cx, main, _| {
        let pane = Pane::open(cx, main, &shell);
        pane.start(cx, main, shell.agent);
        pane.switch_auto(cx, main);
        pane.agent_gets_it(cx, main, 1);
        pane.close(cx, main);
    });
}
