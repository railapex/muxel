use super::restart_completion_tests::wait_look;
use super::{MuxelApp, TerminalSpawnMeta, launch_token_current};
use crate::control::Waited;
use crate::theme;
use gpui::{App, TestAppContext, WindowHandle};
use muxel_core::control::{AgentState, WaitOutcome};
use muxel_core::tmux::SessionTarget;
use muxel_core::{Instance, PaneNode, Project, RemoteHost, RemoteRef};
use muxel_terminal::{CommandSpec, TerminalLaunch};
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
        for view in app.terminals.values() {
            view.read(cx).session().kill();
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
            let command = CommandSpec::program("cmd.exe", args);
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

/// Land the terminal of the try that is under way, `secs` old.
fn land_client(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    iid: Uuid,
    client: &str,
    secs: u64,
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
            let args = ["/d", "/q", "/c", client];
            let command = CommandSpec::program("cmd.exe", args.map(String::from).to_vec())
                .with_markers(vec!["still working".into()], Vec::new());
            let launch = TerminalLaunch::spawn_for_instance(command, (80, 24), iid).unwrap();
            app.finish_terminal_spawn(meta, Ok(launch), window, cx);
            assert_eq!(
                status(app, iid, cx),
                Some(AgentState::Starting),
                "it could drop again at once"
            );
            let at = Instant::now() - Duration::from_secs(secs);
            app.terminal_launches.insert(iid, (at, false));
        })
        .unwrap();
}

fn status(app: &MuxelApp, pane: Uuid, cx: &App) -> Option<AgentState> {
    app.control_info_of(pane, 0, cx).unwrap().status
}

/// What `status` says from the drop until the agent, which never noticed, has
/// finished its turn. Only that ends a wait.
#[test]
fn a_dropped_connection_in_the_middle_of_a_turn_does_not_end_a_wait() {
    with_app(|cx, window, probes| {
        let iid = exited_pane(cx, window, 37);
        let mut waited = Waited::default();
        let mut look = |cx: &mut TestAppContext| {
            window
                .read_with(cx, |app, cx| {
                    let end = wait_look(app, iid, None, &mut waited, cx);
                    (status(app, iid, cx), end)
                })
                .unwrap()
        };
        let tick = |cx: &mut TestAppContext| {
            window
                .update(cx, |app, window, cx| app.tick(window, cx))
                .unwrap();
            cx.run_until_parked();
        };
        let starting = (Some(AgentState::Starting), None);
        assert_eq!(look(cx), starting, "muxel hasn't noticed yet");
        tick(cx);
        assert_eq!(probes.count(), 1, "the pane is reconnecting");
        assert_eq!(look(cx), starting);
        probes.fail(0, "the host is out of reach");
        cx.run_until_parked();
        assert_eq!(look(cx), starting, "muxel tries again");

        // The next try gets through to the agent.
        tick(cx);
        assert_eq!(probes.count(), 2);
        // ssh asks for a key's passphrase, then the agent's screen comes.
        let client = "set /p key=Enter passphrase: & echo still working& more";
        land_client(cx, window, iid, client, 5);
        wait_until(cx, window, "ssh to ask", |app, cx| {
            app.terminals[&iid].read(cx).screen_has("Enter passphrase")
        });
        tick(cx);
        assert_eq!(look(cx), starting, "ssh waits for an answer");
        window
            .read_with(cx, |app, cx| {
                let session = app.terminals[&iid].read(cx).session();
                session.write_input(b"secret\r");
            })
            .unwrap();
        wait_until(cx, window, "tmux to attach", |app, cx| {
            app.terminals[&iid].read(cx).screen_has("still working")
        });
        tick(cx);
        assert_eq!(look(cx), starting, "muxel can't tell that it's tmux");
        window
            .read_with(cx, |app, cx| {
                // Not through the console, which can keep it to itself.
                let session = app.terminals[&iid].read(cx).session();
                session.process_probe_output(b"\x1b[?1h");
            })
            .unwrap();
        tick(cx);
        wait_until(cx, window, "the agent's turn", |app, cx| {
            status(app, iid, cx) == Some(AgentState::Working)
        });
        assert_eq!(look(cx), (Some(AgentState::Working), None));

        window
            .read_with(cx, |app, cx| {
                let session = app.terminals[&iid].read(cx).session();
                session.write_input(&b"\r".repeat(80));
            })
            .unwrap();
        wait_until(cx, window, "the end of the turn", |app, cx| {
            status(app, iid, cx) != Some(AgentState::Working)
        });
        assert_eq!(look(cx).1, Some(WaitOutcome::Finished));
    });
}

/// Windows' own console can keep the modes that tmux sets to itself. The pane
/// would say that it reconnects for as long as its agent lives.
#[test]
fn a_reconnect_whose_modes_never_come_is_done_after_a_minute() {
    with_app(|cx, window, _| {
        let iid = exited_pane(cx, window, 37);
        let tick = |cx: &mut TestAppContext| {
            window
                .update(cx, |app, window, cx| app.tick(window, cx))
                .unwrap();
            cx.run_until_parked();
        };
        tick(cx);
        land_client(cx, window, iid, "echo still working& more", 60);
        wait_until(cx, window, "the agent's screen", |app, cx| {
            app.terminals[&iid].read(cx).screen_has("still working")
        });
        tick(cx);
        wait_until(cx, window, "the agent's turn", |app, cx| {
            status(app, iid, cx) == Some(AgentState::Working)
        });
    });
}

/// The wake command makes the next try come at once. Without the ended terminal
/// a failed one would leave the pane `failed`, and end every wait on it.
#[test]
fn waking_a_pane_that_reconnects_leaves_it_reconnecting() {
    with_app(|cx, window, probes| {
        let iid = exited_pane(cx, window, 37);
        let tick = |cx: &mut TestAppContext| {
            window
                .update(cx, |app, window, cx| app.tick(window, cx))
                .unwrap();
            cx.run_until_parked();
        };
        tick(cx);
        probes.fail(0, "the host is out of reach");
        cx.run_until_parked();
        window
            .update(cx, |app, window, cx| {
                app.terminal_launches.insert(iid, (Instant::now(), false));
                assert!(app.ensure_instance_running(iid, window, cx));
            })
            .unwrap();
        tick(cx);
        assert_eq!(probes.count(), 2, "the wake didn't bring the next try on");
        probes.fail(1, "the host is out of reach");
        cx.run_until_parked();
        let state = window
            .read_with(cx, |app, cx| status(app, iid, cx))
            .unwrap();
        assert_eq!(state, Some(AgentState::Starting));
    });
}

/// muxel opens a pane again only if its connection was lost, so nothing would
/// ever end this `starting`.
#[test]
fn a_clean_exit_right_after_a_reconnect_is_not_starting() {
    with_app(|cx, window, _| {
        let iid = exited_pane(cx, window, 0);
        window
            .update(cx, |app, window, cx| {
                app.settings.close_on_exit = false;
                app.reconnecting.insert(iid, 1);
                app.tick(window, cx);
                assert_eq!(status(app, iid, cx), Some(AgentState::Exited));
            })
            .unwrap();
    });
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
