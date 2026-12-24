use super::{MuxelApp, TerminalSpawnMeta, launch_token_current};
use crate::theme;
use gpui::{App, Focusable, TestAppContext, WindowHandle};
use muxel_core::tmux::SessionTarget;
use muxel_core::{Instance, PaneNode, Project, RemoteHost, RemoteOs, RemoteRef, add_tab};
use muxel_terminal::{CommandSpec, TerminalLaunch, TerminalSession, TmuxInputRoute};
use std::cell::RefCell;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

type Reply = anyhow::Result<SessionTarget>;
type Pending = Arc<Mutex<Vec<Option<async_channel::Sender<Reply>>>>>;

thread_local! {
    static PROBES: RefCell<Option<Pending>> = const { RefCell::new(None) };
}

/// Replace only remote I/O. Dispatch, ticks, ownership and result landing still
/// run through the app's production continuation. Every probe stays pending
/// until the test releases its reply; no real SSH process can start.
pub(super) fn next_owner_probe() -> Option<async_channel::Receiver<Reply>> {
    PROBES.with_borrow(|slot| {
        let probes = slot.as_ref()?;
        let (send, receive) = async_channel::bounded(1);
        probes.lock().unwrap().push(Some(send));
        Some(receive)
    })
}

struct Probes(Pending);

impl Probes {
    fn install() -> Self {
        let pending = Arc::new(Mutex::new(Vec::new()));
        PROBES.with_borrow_mut(|slot| {
            assert!(slot.replace(pending.clone()).is_none());
        });
        Self(pending)
    }

    fn count(&self) -> usize {
        self.0.lock().unwrap().len()
    }

    fn fail(&self, index: usize, message: &str) {
        self.0.lock().unwrap()[index]
            .take()
            .unwrap()
            .try_send(Err(anyhow::anyhow!(message.to_string())))
            .expect("probe still awaits its reply");
    }
}

impl Drop for Probes {
    fn drop(&mut self) {
        PROBES.with_borrow_mut(|slot| *slot = None);
    }
}

fn with_app(run: impl FnOnce(&mut TestAppContext, WindowHandle<MuxelApp>, &Probes)) {
    let root = std::env::temp_dir().join(format!("muxel-remote-reconnect-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let _storage = muxel_store::test_support::set_root(root.clone());
    let probes = Probes::install();
    let mut cx = TestAppContext::single();
    cx.skip_drawing();
    cx.update(|cx| {
        gpui_component::init(cx);
        theme::register_bundled_themes(cx);
        cx.set_global(theme::UiScale(1.0));
        cx.set_global(theme::UiFontSize(14.0));
        theme::apply_initial_theme("", cx);
    });
    let window = cx.add_window(MuxelApp::new);
    let app = window.entity(&cx).unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run(&mut cx, window, &probes)
    }));
    app.update(&mut cx, |app, cx| {
        for (_, session) in app.live_sessions(cx) {
            session.kill();
        }
    });
    drop(app);
    drop(cx);
    drop(probes);
    let _ = std::fs::remove_dir_all(&root);
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

fn exited_remote_pane(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) -> Uuid {
    let pane = exited_pane(cx, window, 37);
    window
        .update(cx, |app, window, cx| {
            app.reconnecting.insert(pane, 64);
            app.spawn_terminal(pane, window, cx);
        })
        .unwrap();
    cx.run_until_parked();
    pane
}

/// A pane kept in tmux on a host, whose client has just ended with `code`.
fn exited_pane(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, code: u8) -> Uuid {
    ended(cx, window, code, true)
}

/// A pane without tmux on this machine, whose program has just ended with `code`.
fn exited_local_pane(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, code: u8) -> Uuid {
    let pane = ended(cx, window, code, false);
    local(cx, window, pane);
    pane
}

fn ended(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, code: u8, in_tmux: bool) -> Uuid {
    let pane = window
        .update(cx, |app, window, cx| {
            // Keep unrelated branch polling from launching SSH Git queries
            // while these ticks exercise the controlled owner-probe replies.
            app.remote_branch_poll_inflight = true;
            let root = muxel_store::data_dir().unwrap().join("project");
            std::fs::create_dir_all(&root).unwrap();
            let pid = app.workspace.add_project(Project::new("reconnect", root));
            let instance = Instance::shell(pid);
            let iid = instance.id;
            app.workspace.add_instance(instance);
            app.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(iid));
            app.workspace.active_project = Some(pid);
            app.current_workspace = Some(Uuid::new_v4());
            app.main_window = Some(window.window_handle());
            app.use_tmux = false;
            app.use_worktree = false;
            let (meta, _, size) = app
                .prepare_terminal_spawn(iid, window, cx)
                .unwrap()
                .ready_parts()
                .expect("non-Claude fixture must prepare synchronously");
            let args = vec!["/d".into(), "/c".into(), format!("exit {code}")];
            let mut command = CommandSpec::program("cmd.exe", args);
            if in_tmux {
                command = command.with_tmux_input(TmuxInputRoute::new("fixture", false, |_, _| {
                    Err(std::io::ErrorKind::Unsupported.into())
                }));
            }
            let launch = TerminalLaunch::spawn_for_instance(command, size, iid).unwrap();
            app.finish_terminal_spawn(meta, Ok(launch), window, cx);
            iid
        })
        .unwrap();
    wait_until(cx, window, "the owned fixture to exit", |app, cx| {
        app.terminals[&pane].read(cx).exited()
    });
    window
        .update(cx, |app, _, _| {
            let host = RemoteHost::new("fixture", "unused.invalid");
            let instance = app.workspace.instance_mut(pane).unwrap();
            instance.use_tmux = true;
            instance.tmux_session = Some("pending-owner".into());
            instance.tmux_socket = None;
            let pid = instance.project_id;
            app.workspace.project_mut(pid).unwrap().remote = Some(RemoteRef {
                host_id: host.id,
                remote_root: "/fixture".into(),
            });
            app.remotes.push(host);
            app.terminal_launches
                .insert(pane, (Instant::now() - Duration::from_secs(120), false));
        })
        .unwrap();
    pane
}

fn wait_until(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    what: &str,
    done: impl Fn(&MuxelApp, &App) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        // Output coalescing may be waiting on GPUI's virtual paint timer even
        // though the real child has already exited.
        cx.executor().advance_clock(Duration::from_millis(10));
        cx.run_until_parked();
        if window.read_with(cx, |app, cx| done(app, cx)).unwrap() {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn remote_reconnect_owner_probe_slower_than_tick_keeps_its_launch_token() {
    with_app(|cx, window, probes| {
        let iid = exited_remote_pane(cx, window);
        assert_eq!(probes.count(), 1);
        let token = window
            .read_with(cx, |app, _| app.terminal_launching[&iid].token)
            .unwrap();
        window
            .update(cx, |app, _, _| {
                // Releasing admission for other restored panes at 20s must not
                // revoke this probe's ownership of its own recovery.
                app.terminal_launching.get_mut(&iid).unwrap().since =
                    Instant::now() - Duration::from_secs(25);
            })
            .unwrap();
        for _ in 0..3 {
            window
                .update(cx, |app, window, cx| app.tick(window, cx))
                .unwrap();
            cx.run_until_parked();
            assert_eq!(
                probes.count(),
                1,
                "a tick must not dispatch another owner probe"
            );
            window
                .read_with(cx, |app, _| {
                    assert!(launch_token_current(&app.terminal_launching, iid, token));
                    assert_eq!(app.reconnecting[&iid], 64);
                })
                .unwrap();
        }
        probes.fail(0, "slow owner probe landed");
        cx.run_until_parked();
        window
            .read_with(cx, |app, _| {
                assert!(app.failed_launches[&iid].contains("slow owner probe landed"));
                assert!(!app.terminal_launching.contains_key(&iid));
            })
            .unwrap();
    });
}

#[test]
fn remote_reconnect_hung_owner_probe_eventually_yields_to_a_new_launch() {
    with_app(|cx, window, probes| {
        let iid = exited_remote_pane(cx, window);
        let old = window
            .update(cx, |app, window, cx| {
                let launch = app.terminal_launching.get_mut(&iid).unwrap();
                launch.since = Instant::now() - Duration::from_secs(65);
                let token = launch.token;
                app.tick(window, cx);
                token
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(
            probes.count(),
            2,
            "a hung probe must not hold recovery forever"
        );
        window
            .read_with(cx, |app, _| {
                assert!(!launch_token_current(&app.terminal_launching, iid, old));
            })
            .unwrap();
        probes.fail(0, "stale owner reply");
        cx.run_until_parked();
        window
            .read_with(cx, |app, _| {
                assert!(!app.failed_launches.contains_key(&iid))
            })
            .unwrap();
        probes.fail(1, "replacement owner reply landed");
        cx.run_until_parked();
        window
            .read_with(cx, |app, _| {
                assert!(app.failed_launches[&iid].contains("replacement owner reply landed"));
            })
            .unwrap();
    });
}

fn tick(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) {
    window
        .update(cx, |app, window, cx| app.tick(window, cx))
        .unwrap();
    cx.run_until_parked();
}

fn pop_out(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, iid: Uuid) {
    window
        .update(cx, |app, window, cx| app.pop_out_instance(iid, window, cx))
        .unwrap();
    cx.run_until_parked();
}

/// The launch pane `iid` is waiting for ends with `program`, in the main window
/// as an owner probe's does.
fn land(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    iid: Uuid,
    program: anyhow::Result<&str>,
) {
    window
        .update(cx, |app, window, cx| {
            let meta = TerminalSpawnMeta {
                instance_id: iid,
                token: app.terminal_launching[&iid].token,
                program: "cmd.exe".into(),
                cwd: String::new(),
                was_resume: false,
                task_launch_hash: None,
                started: Instant::now(),
            };
            let result = program.and_then(|program| {
                let args = ["/d", "/q", "/c", program].map(str::to_string).into();
                let command = CommandSpec::program("cmd.exe", args);
                TerminalLaunch::spawn_for_instance(command, (80, 24), iid)
            });
            app.finish_terminal_spawn(meta, result, window, cx);
        })
        .unwrap();
    cx.run_until_parked();
}

/// Pane `iid`'s client has stayed up long enough to count as reconnected.
fn settle(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, iid: Uuid) {
    window
        .update(cx, |app, _, _| {
            let since = Instant::now() - Duration::from_secs(5);
            app.terminal_launches.insert(iid, (since, false));
        })
        .unwrap();
    tick(cx, window);
}

fn session(app: &MuxelApp, iid: Uuid, cx: &App) -> Arc<TerminalSession> {
    let view = app.terminal_view(iid).unwrap().read(cx);
    view.session().clone()
}

/// How many entries of the feed say `text`.
fn told(app: &MuxelApp, text: &str) -> usize {
    let feed = app.notifications.iter();
    feed.filter(|entry| entry.title.contains(text)).count()
}

/// Runs its program here, so there is no connection to lose.
fn local(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, iid: Uuid) {
    window
        .update(cx, |app, _, _| {
            let instance = app.workspace.instance_mut(iid).unwrap();
            instance.use_tmux = false;
            instance.tmux_session = None;
            let pid = instance.project_id;
            app.workspace.project_mut(pid).unwrap().remote = None;
        })
        .unwrap();
}

#[test]
fn a_program_that_ends_is_dealt_with_in_whichever_window_its_pane_is() {
    for popped_out in [false, true] {
        // Its connection dropped.
        with_app(|cx, window, probes| {
            let iid = exited_pane(cx, window, 37);
            window
                .update(cx, |app, _, cx| app.toggle_auto_continue(iid, cx))
                .unwrap();
            if popped_out {
                pop_out(cx, window, iid);
            }
            tick(cx, window);
            assert_eq!(probes.count(), 1, "popped out: {popped_out}");
            window
                .update(cx, |app, _, _| {
                    assert!(app.reconnecting.contains_key(&iid));
                    assert_eq!(told(app, "reconnecting 1 pane"), 1);
                    assert!(app.auto_continue_on(iid));
                    // After a reboot the host asks the shared layout whether to
                    // start the pane again, and that lists only docked ones.
                    let (command, _) = app.command_for(iid, None).unwrap();
                    let asks = |arg: &String| arg.contains("/.muxel/workspace.json");
                    assert_eq!(command.args.iter().any(asks), !popped_out);
                })
                .unwrap();
        });
        // It crashed.
        with_app(|cx, window, _| {
            let iid = exited_local_pane(cx, window, 37);
            if popped_out {
                pop_out(cx, window, iid);
            }
            tick(cx, window);
            tick(cx, window);
            window
                .read_with(cx, |app, _| {
                    let crashes = told(app, "process exited unexpectedly");
                    assert_eq!(crashes, 1, "popped out: {popped_out}");
                    assert!(app.terminal_view(iid).is_some());
                })
                .unwrap();
        });
        // It was done.
        with_app(|cx, window, _| {
            let iid = exited_local_pane(cx, window, 0);
            if popped_out {
                pop_out(cx, window, iid);
            }
            window
                .update(cx, |app, _, _| app.settings.close_on_exit = true)
                .unwrap();
            tick(cx, window);
            window
                .read_with(cx, |app, _| {
                    let gone = app.workspace.instance(iid).is_none();
                    assert!(gone, "popped out: {popped_out}");
                })
                .unwrap();
            assert_eq!(cx.windows().len(), 1);
        });
    }
    // Somebody detached tmux's client, which ends with 0 too. Closing the pane
    // would end the session.
    with_app(|cx, window, _| {
        let iid = exited_pane(cx, window, 0);
        pop_out(cx, window, iid);
        window
            .update(cx, |app, _, _| app.settings.close_on_exit = true)
            .unwrap();
        tick(cx, window);
        window
            .read_with(cx, |app, _| assert!(app.popouts.contains_key(&iid)))
            .unwrap();
        assert_eq!(cx.windows().len(), 2);
    });
}

/// A project's restore lists its panes first and starts them later.
#[test]
fn a_restore_leaves_a_pane_alone_that_was_popped_out_meanwhile() {
    with_app(|cx, window, _| {
        let running = exited_pane(cx, window, 37);
        tick(cx, window);
        land(cx, window, running, Ok("more"));
        settle(cx, window, running);
        local(cx, window, running);
        let (last, before) = window
            .update(cx, |app, _, cx| {
                let pid = app.workspace.instance(running).unwrap().project_id;
                let mut last = Instance::shell(pid);
                last.program = Some("cmd.exe".into());
                last.args = ["/d", "/q", "/c", "more"].map(str::to_string).into();
                let iid = last.id;
                app.workspace.add_instance(last);
                let layout = &mut app.workspace.project_mut(pid).unwrap().layout;
                assert!(add_tab(layout, running, iid));
                app.spawn_project_terminals_deferred(pid, cx);
                (iid, session(app, running, cx))
            })
            .unwrap();
        pop_out(cx, window, running);
        wait_until(
            cx,
            window,
            "the restore to reach the last pane",
            |app, _| app.terminals.contains_key(&last),
        );
        window
            .read_with(cx, |app, cx| {
                assert!(!app.terminal_launching.contains_key(&running));
                assert!(Arc::ptr_eq(&before, &session(app, running, cx)));
                assert!(!app.terminal_view(running).unwrap().read(cx).exited());
            })
            .unwrap();
    });
}

/// A launch can take longer than a tick, which then still sees the old program.
#[test]
fn a_crash_after_a_slow_launch_is_reported() {
    with_app(|cx, window, _| {
        let iid = exited_pane(cx, window, 37);
        tick(cx, window);
        tick(cx, window);
        local(cx, window, iid);
        land(cx, window, iid, Ok("exit 5"));
        wait_until(cx, window, "the new program to exit", |app, cx| {
            app.terminals[&iid].read(cx).exit_code() == Some(5)
        });
        window
            .update(cx, |app, _, _| app.reconnecting.clear())
            .unwrap();
        tick(cx, window);
        window
            .read_with(cx, |app, _| {
                assert_eq!(told(app, "process exited unexpectedly"), 1);
            })
            .unwrap();
    });
}

#[test]
fn a_pane_popped_out_while_reconnecting_comes_back_in_its_window() {
    with_app(|cx, window, probes| {
        let [iid, other] = [0; 2].map(|_| exited_pane(cx, window, 37));
        window
            .update(cx, |app, _, _| {
                let host = app.remotes[0].id;
                let pid = app.workspace.instance(other).unwrap().project_id;
                let remote = &mut app.workspace.project_mut(pid).unwrap().remote;
                remote.as_mut().unwrap().host_id = host;
            })
            .unwrap();
        tick(cx, window);
        assert_eq!(probes.count(), 2);
        pop_out(cx, window, iid);
        land(cx, window, other, Ok("more"));
        settle(cx, window, other);
        window
            .read_with(cx, |app, _| {
                assert_eq!(told(app, "1 of 2 panes back"), 1);
                assert_eq!(told(app, "reconnected"), 0);
            })
            .unwrap();

        land(cx, window, iid, Ok("more"));
        window
            .update(cx, |app, window, cx| {
                assert!(!app.terminals.contains_key(&iid), "not docked beside it");
                let live = session(app, iid, cx);
                assert!(!app.terminal_view(iid).unwrap().read(cx).exited());
                assert!(!app.ensure_instance_running(iid, window, cx));
                assert!(Arc::ptr_eq(&live, &session(app, iid, cx)));
                // A host without tmux has no window to resize, so this stops
                // short of asking it.
                app.remotes[0].os = RemoteOs::Windows;
                live.write_user_input(b" ");
            })
            .unwrap();
        wait_until(cx, window, "the first output", |app, cx| {
            session(app, iid, cx).has_output()
        });
        settle(cx, window, iid);
        window
            .read_with(cx, |app, _| {
                assert_eq!(told(app, "reconnected"), 1);
                assert!(app.size_claimed.contains(&iid));
            })
            .unwrap();
    });
}

#[test]
fn a_pane_docked_while_reconnecting_comes_back_docked() {
    with_app(|cx, window, probes| {
        let iid = exited_pane(cx, window, 37);
        pop_out(cx, window, iid);
        tick(cx, window);
        assert_eq!(probes.count(), 1);
        window
            .update(cx, |app, _, cx| app.redock_for_restart(iid, cx))
            .unwrap();
        cx.run_until_parked();
        land(cx, window, iid, Ok("more"));
        window
            .read_with(cx, |app, cx| {
                assert!(app.popouts.is_empty());
                assert!(!app.terminals[&iid].read(cx).exited());
            })
            .unwrap();
    });
}

#[test]
fn a_pane_that_comes_back_has_the_keyboard_only_if_it_had_it() {
    for had_it in [true, false] {
        with_app(|cx, window, _| {
            let iid = exited_pane(cx, window, 37);
            pop_out(cx, window, iid);
            let own = window
                .read_with(cx, |app, _| app.popouts[&iid].window)
                .unwrap();
            if !had_it {
                own.update(cx, |_, window, _| window.blur()).unwrap();
            }
            tick(cx, window);
            land(cx, window, iid, Ok("more"));
            let keyboard = window
                .read_with(cx, |app, cx| {
                    app.terminal_view(iid).unwrap().read(cx).focus_handle(cx)
                })
                .unwrap();
            let has_it = own
                .update(cx, |_, window, _| keyboard.is_focused(window))
                .unwrap();
            assert_eq!(has_it, had_it);
        });
    }
}

#[test]
fn a_popped_out_pane_that_cannot_start_docks_with_its_error() {
    with_app(|cx, window, probes| {
        let iid = exited_pane(cx, window, 37);
        pop_out(cx, window, iid);
        tick(cx, window);
        land(cx, window, iid, Err(anyhow::anyhow!("no terminal left")));
        assert_eq!(cx.windows().len(), 1);
        tick(cx, window);
        assert_eq!(probes.count(), 1, "it waits for Restart");
        window
            .read_with(cx, |app, _| {
                assert_eq!(app.failed_launches[&iid], "no terminal left");
                let pid = app.workspace.instance(iid).unwrap().project_id;
                let layout = &app.workspace.project(pid).unwrap().layout;
                assert!(layout.as_ref().unwrap().find_path(iid).is_some());
            })
            .unwrap();
    });
}
