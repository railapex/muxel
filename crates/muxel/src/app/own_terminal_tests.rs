//! A program that runs without tmux goes on when its pane is closed on another computer.

use super::{MuxelApp, remote_editor_tests::with_app, unsaved_editor_tests::Shared};
use gpui::{AppContext as _, Entity, TestAppContext, WindowHandle};
use muxel_core::{Instance, SplitDirection, split};
use muxel_terminal::{CommandSpec, TerminalLaunch, TerminalSession, TerminalView, TmuxInputRoute};
use std::sync::Arc;
use std::time::Instant;
use uuid::Uuid;

/// A program that waits for input.
fn waits() -> CommandSpec {
    if cfg!(windows) {
        let args = ["/d", "/q", "/c", "more"].map(String::from);
        CommandSpec::program("cmd.exe", args.to_vec())
    } else {
        CommandSpec::program("cat", Vec::new())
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
        let own = Running::start(&shared, waits(), cx, window);
        let route = TmuxInputRoute::new("fixture", true, |_, _| panic!("nothing is typed"));
        let in_tmux = Running::start(&shared, waits().with_tmux_input(route), cx, window);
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
    });
}

/// **Reconnect** takes a layout that has changed as a whole, with the panes nobody closed.
#[test]
fn a_program_goes_on_when_its_project_connects_again() {
    with_app(|cx, window| {
        let shared = Shared::open(cx, window);
        let closed_there = Running::start(&shared, waits(), cx, window);
        let open_there = Running::start(&shared, waits(), cx, window);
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

/// There's nothing to lose at an empty prompt.
#[cfg(windows)]
#[test]
fn a_shell_closes_with_its_pane_at_an_empty_prompt_only() {
    use muxel_core::recoverable_close::CloseEvidence;
    use std::time::Duration;

    with_app(|cx, window| {
        let shared = Shared::open(cx, window);
        let powershell = || {
            let system = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap());
            let program = system.join("System32/WindowsPowerShell/v1.0/powershell.exe");
            let args = ["-NoLogo", "-NoProfile"].map(String::from);
            let mut spec = CommandSpec::program(program.to_string_lossy(), args.to_vec());
            // It keeps its history in there.
            let data = muxel_store::data_dir().unwrap();
            spec.env
                .push(("APPDATA".into(), data.to_string_lossy().into_owned()));
            spec
        };
        let idle = Running::start(&shared, powershell(), cx, window);
        let typed = Running::start(&shared, powershell(), cx, window);
        let wait = |cx: &mut TestAppContext, shell: &Running, empty: bool| {
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                let evidence = window
                    .read_with(cx, |app, cx| app.close_facts(shell.pane, cx).evidence)
                    .unwrap();
                if (evidence == CloseEvidence::ShellPrompt) == empty {
                    return;
                }
                assert!(Instant::now() < deadline, "{evidence:?}");
                // The reader is a real thread, and what it read is taken in by gpui's clock.
                cx.executor().advance_clock(Duration::from_millis(300));
                cx.run_until_parked();
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        wait(cx, &idle, true);
        wait(cx, &typed, true);
        typed.session.try_write_input(b"half a comm").unwrap();
        wait(cx, &typed, false);

        let first = window.read_with(cx, |app, _| shared.layout(app)).unwrap();
        shared.save_elsewhere(first, &[idle.pane, typed.pane], 2);
        shared.look(cx, window);
        window
            .read_with(cx, |app, _| {
                assert!(!idle.goes_on(app, &shared));
                assert!(typed.goes_on(app, &shared));
            })
            .unwrap();
    });
}
