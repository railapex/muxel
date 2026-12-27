//! A program that runs without tmux goes on when its pane is closed on another computer.

use super::{MuxelApp, remote_editor_tests::with_app, unsaved_editor_tests::Shared};
use gpui::{App, AppContext as _, Entity, TestAppContext, WindowHandle};
use muxel_core::recoverable_close::{CloseClass, close_class};
use muxel_core::tmux::Socket;
use muxel_core::{Instance, SplitDirection, split};
use muxel_terminal::{CommandSpec, TerminalLaunch, TerminalSession, TerminalView, TmuxInputRoute};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// A program that waits for input, and works out each sum it gets.
fn sums() -> CommandSpec {
    if cfg!(windows) {
        let folder = muxel_store::data_dir().unwrap();
        let folder = folder.to_string_lossy();
        // cmd doesn't take the longer form of a path.
        let folder = folder.strip_prefix(r"\\?\").unwrap_or(&folder);
        let script = Path::new(folder).join("sums.cmd");
        let next = ":next\r\nset /p \"sum=\" || exit /b\r\nset /a sum=%sum%\r\n";
        let lines = format!("@echo off\r\n{next}echo it's %sum%\r\ngoto next\r\n");
        std::fs::write(&script, lines).unwrap();
        let script = script.to_string_lossy().into_owned();
        CommandSpec::program("cmd.exe", vec!["/d".into(), "/c".into(), script])
    } else {
        // Not `$((sum))`: dash takes only a number from a name there, and it's `sh` on Ubuntu.
        let lines = "while read -r sum; do echo \"it's $(($sum))\"; done";
        CommandSpec::program("sh", vec!["-c".into(), lines.into()])
    }
}

/// A pane with a running program, which ends with the test.
struct Running {
    pane: Uuid,
    view: Entity<TerminalView>,
    session: Arc<TerminalSession>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.session.kill();
    }
}

impl Running {
    /// Run `spec` in a new pane of the project, on both computers.
    fn start(
        shared: &Shared,
        spec: CommandSpec,
        cx: &mut TestAppContext,
        window: WindowHandle<MuxelApp>,
    ) -> Self {
        window
            .update(cx, |app, window, cx| {
                // No test here may ask a real tmux.
                app.tmux_available = false;
                let mut instance = Instance::shell(shared.pid);
                instance.program = Some(spec.program.clone());
                instance.args = spec.args.clone();
                // A command given to `muxel ctl new` as it is never runs in tmux.
                instance.literal_argv = spec.tmux_input.is_none();
                instance.tmux_session = spec.tmux_input.is_some().then(|| "fixture".into());
                let pane = instance.id;
                app.workspace.add_instance(instance);
                let layout = &mut app.workspace.project_mut(shared.pid).unwrap().layout;
                split(layout, shared.notes, SplitDirection::Horizontal, pane);
                let launch = TerminalLaunch::spawn(spec, (80, 24)).expect("spawn the fixture");
                let view = cx.new(|cx| TerminalView::new(launch, pane, Instant::now(), window, cx));
                app.terminals.insert(pane, view.clone());
                shared.is_there_too(app);
                let session = view.read(cx).session().clone();
                Self {
                    pane,
                    view,
                    session,
                }
            })
            .unwrap()
    }

    /// Whether Close would take it without asking.
    fn is_at_rest(&self, app: &MuxelApp, cx: &App) -> bool {
        close_class(app.close_facts(self.pane, cx)) == CloseClass::Quiet
    }

    /// Wait until `done`.
    #[track_caller]
    fn wait(
        &self,
        cx: &mut TestAppContext,
        window: WindowHandle<MuxelApp>,
        done: impl Fn(&Self, &MuxelApp, &App) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !window.read_with(cx, |app, cx| done(self, app, cx)).unwrap() {
            if Instant::now() > deadline {
                let seen = |app: &MuxelApp, cx: &App| {
                    let draft = app.holds_draft(self.pane, cx);
                    let screen = self.view.read(cx).visible_text();
                    (app.close_facts(self.pane, cx), draft, screen)
                };
                panic!("it never came: {:?}", window.read_with(cx, seen).unwrap());
            }
            // The reader is a real thread, and what it read is taken in by gpui's clock.
            cx.executor().advance_clock(Duration::from_millis(300));
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Type a sum, and wait for what it makes.
    #[track_caller]
    fn answers(&self, cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) {
        self.session.try_write_input(b"20+22\r").unwrap();
        self.wait(cx, window, |this, _, cx| {
            this.view.read(cx).visible_text().contains("it's 42")
        });
    }

    /// Whether it's still the same program in the same pane.
    fn goes_on(&self, app: &MuxelApp, shared: &Shared) -> bool {
        let panes = shared.panes(app).into_iter();
        app.terminals.get(&self.pane) == Some(&self.view)
            && panes.filter(|pane| *pane == self.pane).count() == 1
    }

    /// Whether its pane is in the layout that this computer shares.
    fn is_shared(&self, app: &MuxelApp, shared: &Shared) -> bool {
        let layout = shared.layout(app);
        layout.instances.iter().any(|pane| pane.id == self.pane)
    }
}

/// Closed there or popped out, which looks the same from here, and then docked again.
#[test]
fn a_program_goes_on_when_its_pane_is_closed_on_another_computer() {
    with_app(|cx, window| {
        let shared = Shared::open(cx, window);
        let own = Running::start(&shared, sums(), cx, window);
        let route = TmuxInputRoute::new("fixture", true, |_, _| panic!("nothing is typed"));
        let in_tmux = Running::start(&shared, sums().with_tmux_input(route), cx, window);
        let first = window.read_with(cx, |app, _| shared.layout(app)).unwrap();
        for (revision, closed) in (2..).zip([&[own.pane, in_tmux.pane][..], &[in_tmux.pane]]) {
            shared.save_elsewhere(first.clone(), closed, revision);
            shared.look(cx, window);
            window
                .read_with(cx, |app, _| {
                    assert!(own.goes_on(app, &shared), "{revision}");
                    let there = !closed.contains(&own.pane);
                    assert_eq!(own.is_shared(app, &shared), there, "{revision}");
                    // tmux has this one, so only the view of it goes.
                    assert!(!in_tmux.goes_on(app, &shared), "{revision}");
                    // Nothing is sent back.
                    assert!(!app.remote_push_due.contains_key(&shared.pid), "{revision}");
                    let said = app.notifications.iter();
                    let said = said.filter(|note| note.title == "Terminal kept open");
                    assert_eq!(said.count(), 1, "{revision}");
                })
                .unwrap();
        }
        own.answers(cx, window);
    });
}

/// It's closing on both computers. Nobody is told that it stays, but here it can still be
/// undone.
#[test]
fn undo_brings_back_a_program_that_was_closed_on_both_computers() {
    with_app(|cx, window| {
        let shared = Shared::open(cx, window);
        let own = Running::start(&shared, sums(), cx, window);
        let first = window.read_with(cx, |app, _| shared.layout(app)).unwrap();
        window
            .update(cx, |app, _, cx| {
                app.hold_closes(vec![(own.pane, true)], None, cx).unwrap();
            })
            .unwrap();
        shared.save_elsewhere(first, &[own.pane], 2);
        shared.look(cx, window);
        window
            .update(cx, |app, window, cx| {
                assert!(app.is_closing(own.pane));
                let mut said = app.notifications.iter();
                assert!(!said.any(|note| note.title == "Terminal kept open"));

                let close = app.close_groups.last().expect("it can be undone").id;
                app.undo_close(close, window, cx);
                assert!(own.goes_on(app, &shared));
                assert!(!own.is_shared(app, &shared));
            })
            .unwrap();
        own.answers(cx, window);
    });
}

/// This computer is the host: the other one runs the pane in tmux here, over SSH, and pops it
/// out. It has recorded its session in the layout. After a restart, the pane can be closed
/// before its terminal is there.
#[test]
fn closing_it_here_leaves_the_session_of_the_other_computer_alone() {
    for has_terminal in [true, false] {
        with_app(|cx, window| {
            let shared = Shared::open(cx, window);
            let own = Running::start(&shared, sums(), cx, window);
            let mut theirs = window
                .update(cx, |app, _, _| {
                    app.workspace.instance_mut(own.pane).unwrap().literal_argv = false;
                    shared.is_there_too(app);
                    shared.layout(app)
                })
                .unwrap();
            let mut panes = theirs.instances.iter_mut();
            let pane = panes.find(|pane| pane.id == own.pane).unwrap();
            pane.tmux_session = Some("theirs".into());
            pane.tmux_socket = Some(Socket::Named("no-such-server".into()));
            for (revision, closed) in (2..).zip([&[][..], &[own.pane]]) {
                shared.save_elsewhere(theirs.clone(), closed, revision);
                shared.look(cx, window);
            }
            window
                .update(cx, |app, _, cx| {
                    assert!(own.goes_on(app, &shared));
                    let pane = app.workspace.instance(own.pane).unwrap();
                    assert_eq!(pane.tmux_session.as_deref(), Some("theirs"));
                    if !has_terminal {
                        app.terminals.remove(&own.pane);
                    }
                    app.close_instance_inner(own.pane, "close", cx);
                    assert!(app.workspace.instance(own.pane).is_none());
                    let project = app.workspace.project(shared.pid).unwrap();
                    assert!(project.closed_sessions.is_empty(), "{has_terminal}");
                })
                .unwrap();
        });
    }
}

/// Two shells, one of them used. Over SSH muxel sees no work in either.
#[test]
fn a_shell_closes_with_its_pane_if_nobody_used_it() {
    with_app(|cx, window| {
        let shared = Shared::open(cx, window);
        let unused = Running::start(&shared, sums(), cx, window);
        let used = Running::start(&shared, sums(), cx, window);
        window
            .update(cx, |app, _, _| {
                for shell in [&unused, &used] {
                    let pane = app.workspace.instance_mut(shell.pane).unwrap();
                    (pane.program, pane.literal_argv) = (None, false);
                    pane.args.clear();
                }
                shared.is_there_too(app);
            })
            .unwrap();
        used.answers(cx, window);
        only_used_stays(&shared, &unused, &used, cx, window);
    });
}

/// **Reconnect** takes a layout that has changed as a whole, with the panes nobody closed.
#[test]
fn a_program_goes_on_when_its_project_connects_again() {
    with_app(|cx, window| {
        let shared = Shared::open(cx, window);
        let closed_there = Running::start(&shared, sums(), cx, window);
        let open_there = Running::start(&shared, sums(), cx, window);
        let first = window.read_with(cx, |app, _| shared.layout(app)).unwrap();
        for (revision, closed) in (2..).zip([closed_there.pane, shared.todo]) {
            shared.save_elsewhere(first.clone(), &[closed], revision);
            window
                .update(cx, |app, window, cx| {
                    app.reconnect_project(shared.pid, window, cx)
                })
                .unwrap();
            cx.run_until_parked();
            window
                .read_with(cx, |app, _| {
                    assert!(!shared.panes(app).contains(&shared.todo) || revision == 2);
                    for program in [&closed_there, &open_there] {
                        assert!(program.goes_on(app, &shared), "{revision}");
                        let there = program.pane != closed;
                        assert_eq!(program.is_shared(app, &shared), there, "{revision}");
                    }
                })
                .unwrap();
        }
    });
}

/// Two agents at rest, one of them with something typed.
#[test]
fn an_agent_at_rest_closes_with_its_pane_unless_something_is_typed() {
    with_app(|cx, window| {
        let shared = Shared::open(cx, window);
        let agent = || sums().with_status_program(Some("codex".into()));
        let idle = Running::start(&shared, agent(), cx, window);
        let typed = Running::start(&shared, agent(), cx, window);
        for agent in [&idle, &typed] {
            // What an agent prints when it's done. A console can keep that to itself, so it
            // goes to the parser directly, and the second call wakes the pane to look at it.
            let done = b"\x1b]7501;state=idle\x07";
            agent.session.process_probe_output(done);
            agent.session.clear_bell();
            agent.wait(cx, window, Running::is_at_rest);
        }
        typed.session.try_write_input(b"half a questi").unwrap();
        typed.wait(cx, window, |typed, app, cx| {
            app.holds_draft(typed.pane, cx) && typed.is_at_rest(app, cx)
        });
        only_used_stays(&shared, &idle, &typed, cx, window);
    });
}

/// The same with two shells.
#[cfg(windows)]
#[test]
fn a_shell_at_an_empty_prompt_closes_with_its_pane() {
    with_app(|cx, window| {
        let shared = Shared::open(cx, window);
        let shell = || {
            let system = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap());
            let program = system.join("System32/WindowsPowerShell/v1.0/powershell.exe");
            let args = ["-NoLogo", "-NoProfile"].map(String::from);
            let mut spec = CommandSpec::program(program.to_string_lossy(), args.to_vec());
            // It keeps its history in there.
            let data = muxel_store::data_dir().unwrap();
            let data = data.to_string_lossy().into_owned();
            spec.env.push(("APPDATA".into(), data));
            spec
        };
        let idle = Running::start(&shared, shell(), cx, window);
        let typed = Running::start(&shared, shell(), cx, window);
        for shell in [&idle, &typed] {
            shell.wait(cx, window, Running::is_at_rest);
        }
        typed.session.try_write_input(b"half a comm").unwrap();
        typed.wait(cx, window, |typed, app, cx| !typed.is_at_rest(app, cx));
        only_used_stays(&shared, &idle, &typed, cx, window);
    });
}

/// Both panes are closed on the other computer.
fn only_used_stays(
    shared: &Shared,
    unused: &Running,
    used: &Running,
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
) {
    let first = window.read_with(cx, |app, _| shared.layout(app)).unwrap();
    shared.save_elsewhere(first, &[unused.pane, used.pane], 2);
    shared.look(cx, window);
    window
        .read_with(cx, |app, _| {
            assert!(!unused.goes_on(app, shared));
            assert!(used.goes_on(app, shared));
        })
        .unwrap();
}
