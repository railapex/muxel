use super::{
    ClaudeBackgroundLaunch, LoopLaunch, LoopRun, MuxelApp, NotifKind, SessionLeft,
    TerminalSpawnMeta, launch_token_current,
};
use crate::theme;
use gpui::{Context, TestAppContext, Window, WindowHandle};
use muxel_core::control::AgentState;
use muxel_core::ssh::PANE_NO_TMUX_EXIT;
use muxel_core::tmux::SessionTarget;
use muxel_core::{
    AgentPreset, Instance, PaneNode, PostRunAction, Project, RemoteHost, RemoteRef, SshAuth,
};
use muxel_terminal::{CommandSpec, TerminalLaunch, TerminalView, TmuxInputRoute};
use std::cell::{Cell, RefCell};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

type Reply = anyhow::Result<SessionTarget>;
type Pending = Arc<Mutex<Vec<Option<async_channel::Sender<Reply>>>>>;
type StillRuns = anyhow::Result<bool>;

thread_local! {
    static PROBES: RefCell<Option<Pending>> = const { RefCell::new(None) };
    static ASKED: RefCell<Vec<async_channel::Sender<StillRuns>>> =
        const { RefCell::new(Vec::new()) };
    static TMUX_CLIENTS: Cell<bool> = const { Cell::new(false) };
    static CLIENT: Cell<Option<Client>> = const { Cell::new(None) };
    static PROGRAM_ON_PATH: Cell<Option<bool>> = const { Cell::new(None) };
}

pub(super) fn program_on_path_override() -> Option<bool> {
    PROGRAM_ON_PATH.get()
}

#[derive(Clone, Copy)]
enum Client {
    Missing,
    Working,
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

/// The same for the question whether a session still runs without its client.
pub(super) fn next_session_probe() -> Option<async_channel::Receiver<StillRuns>> {
    PROBES.with_borrow(Option::is_some).then(|| {
        let (send, receive) = async_channel::bounded(1);
        ASKED.with_borrow_mut(|asked| asked.push(send));
        receive
    })
}

/// While it lives, what the app starts counts as a tmux client. No tmux runs.
pub(super) struct TmuxClients(());

impl TmuxClients {
    pub(super) fn install() -> Self {
        TMUX_CLIENTS.set(true);
        Self(())
    }
}

impl Drop for TmuxClients {
    fn drop(&mut self) {
        TMUX_CLIENTS.set(false);
    }
}

/// What the app starts with `spec`.
pub(super) fn launched(mut spec: CommandSpec) -> CommandSpec {
    if let Some(client) = CLIENT.get() {
        assert!(matches!(spec.program.as_str(), "sshpass" | "ssh"));
        spec.program = match client {
            // A file cannot also be the directory holding this executable.
            Client::Missing => std::env::current_exe()
                .unwrap()
                .join("sshpass.exe")
                .display()
                .to_string(),
            Client::Working => "cmd.exe".into(),
        };
        spec.args = ["/d", "/k"].map(String::from).to_vec();
        if spec.tmux_input.is_some() {
            return tmux_client(spec);
        }
    }
    if TMUX_CLIENTS.get() {
        tmux_client(spec)
    } else {
        spec
    }
}

fn tmux_client(spec: CommandSpec) -> CommandSpec {
    spec.with_tmux_input(TmuxInputRoute::new("fixture", false, |_, _| {
        Err(std::io::ErrorKind::Unsupported.into())
    }))
}

pub(super) struct Probes(Pending);

impl Probes {
    pub(super) fn install() -> Self {
        let pending = Arc::new(Mutex::new(Vec::new()));
        PROBES.with_borrow_mut(|slot| {
            assert!(slot.replace(pending.clone()).is_none());
        });
        Self(pending)
    }

    pub(super) fn count(&self) -> usize {
        self.0.lock().unwrap().len()
    }

    pub(super) fn fail(&self, index: usize, message: &str) {
        self.0.lock().unwrap()[index]
            .take()
            .unwrap()
            .try_send(Err(anyhow::anyhow!(message.to_string())))
            .expect("probe still awaits its reply");
    }
}

impl Drop for Probes {
    fn drop(&mut self) {
        CLIENT.set(None);
        PROGRAM_ON_PATH.set(None);
        PROBES.with_borrow_mut(|slot| *slot = None);
        ASKED.with_borrow_mut(Vec::clear);
    }
}

pub(super) fn with_app(run: impl FnOnce(&mut TestAppContext, WindowHandle<MuxelApp>, &Probes)) {
    with_app_drawing(false, run);
}

fn with_app_drawing(
    draw: bool,
    run: impl FnOnce(&mut TestAppContext, WindowHandle<MuxelApp>, &Probes),
) {
    let root = std::env::temp_dir().join(format!("muxel-remote-reconnect-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let _storage = muxel_store::test_support::set_root(root.clone());
    let probes = Probes::install();
    let mut cx = TestAppContext::single();
    if !draw {
        cx.skip_drawing();
    }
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

/// Give `pane` a program on this machine that ends with `code`, and wait for that. With
/// `in_tmux` it counts as a tmux client.
pub(super) fn run_to_its_end(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    pane: Uuid,
    code: i32,
    in_tmux: bool,
) {
    let command = format!("/c exit {code}");
    run_until(cx, window, pane, &command, in_tmux, TerminalView::exited);
}

/// Run `cmd.exe` with `args` in `pane` until it is `there`.
pub(super) fn run_until(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    pane: Uuid,
    args: &str,
    in_tmux: bool,
    there: fn(&TerminalView) -> bool,
) {
    window
        .update(cx, |app, window, cx| {
            let (meta, _, size) = app
                .prepare_terminal_spawn(pane, window, cx)
                .unwrap()
                .ready_parts()
                .expect("non-Claude fixture must prepare synchronously");
            let args = format!("/d {args}");
            let args = args.split(' ').map(String::from).collect();
            let mut command = CommandSpec::program("cmd.exe", args);
            if in_tmux {
                command = tmux_client(command);
            }
            let launch = TerminalLaunch::spawn_for_instance(command, size, pane).unwrap();
            app.finish_terminal_spawn(meta, Ok(launch), window, cx);
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        // Output coalescing may be waiting on GPUI's virtual paint timer even
        // though the real child has already exited.
        cx.executor().advance_clock(Duration::from_millis(10));
        cx.run_until_parked();
        let done = window
            .read_with(cx, |app, cx| there(app.terminals[&pane].read(cx)))
            .unwrap();
        if done {
            break;
        }
        assert!(Instant::now() < deadline, "owned fixture did not get there");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn exited_remote_pane(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) -> Uuid {
    let pane = remote_pane_ended_with(cx, window, 37, true);
    window
        .update(cx, |app, window, cx| app.spawn_terminal(pane, window, cx))
        .unwrap();
    cx.run_until_parked();
    pane
}

/// A pane with a tmux session on record on a host, whose connection has been tried again
/// and again. Its last launch ended with `code`.
fn remote_pane_ended_with(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    code: i32,
    in_tmux: bool,
) -> Uuid {
    let pane = window
        .update(cx, |app, window, _| {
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
            iid
        })
        .unwrap();
    run_to_its_end(cx, window, pane, code, in_tmux);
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
            app.reconnecting.insert(pane, 64);
        })
        .unwrap();
    pane
}

#[test]
fn a_pane_on_a_host_without_tmux_waits_for_a_restart() {
    with_app(|cx, window, probes| {
        let iid = remote_pane_ended_with(cx, window, PANE_NO_TMUX_EXIT, true);
        window
            .update(cx, |app, window, cx| {
                // Somebody can have detached it before.
                app.attaching.insert(iid);
                app.tick(window, cx);
                assert!(app.failed_launches[&iid].contains("no tmux on fixture"));
                assert!(!app.terminals.contains_key(&iid), "it takes what is typed");
                assert!(!app.reconnecting.contains_key(&iid));
                // The pane had a wish of its own, too, and a session on record.
                app.remotes.last_mut().unwrap().default_use_tmux = false;
                let host = app.remote_host_for_instance(iid).unwrap();
                let instance = app.workspace.instance(iid).unwrap();
                assert!(
                    !app.starts_in_tmux(instance, &host),
                    "the switch does nothing"
                );
                assert!(!app.may_be_detached(iid, cx), "Restart attaches again");
                assert_eq!(instance.tmux_session, None);
                app.tick(window, cx);
                assert!(
                    !app.terminal_launching.contains_key(&iid),
                    "it's tried again"
                );
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(probes.count(), 0);
    });
}

/// muxel takes a conversation for started once ssh runs.
#[test]
fn a_conversation_that_never_started_isnt_resumed() {
    with_app(|cx, window, _| {
        let iid = remote_pane_ended_with(cx, window, PANE_NO_TMUX_EXIT, true);
        let mut started_after = |started: bool| {
            window
                .update(cx, |app, _, _| {
                    let preset = AgentPreset::claude();
                    let instance = app.workspace.instance_mut(iid).unwrap();
                    *instance = Instance {
                        id: iid,
                        session_started: started,
                        tmux_session: Some("fixture".into()),
                        tmux_socket: Some(crate::integrations::profile_tmux_socket()),
                        ..Instance::from_preset(instance.project_id, &preset)
                    };
                    app.presets.push(preset);
                    app.terminals.remove(&iid);
                    app.failed_launches.remove(&iid);
                })
                .unwrap();
            run_to_its_end(cx, window, iid, PANE_NO_TMUX_EXIT, true);
            window
                .update(cx, |app, window, cx| {
                    assert!(app.workspace.instance(iid).unwrap().session_started);
                    app.tick(window, cx);
                    assert!(app.failed_launches.contains_key(&iid));
                    app.workspace.instance(iid).unwrap().session_started
                })
                .unwrap()
        };
        assert!(
            !started_after(false),
            "Restart resumes one that isn't there"
        );
        assert!(started_after(true), "Restart starts over");
    });
}

/// An older layout can name a session for a pane that runs without tmux.
#[test]
fn a_session_on_record_doesnt_make_a_program_a_tmux_client() {
    with_app(|cx, window, _| {
        let iid = remote_pane_ended_with(cx, window, 37, false);
        window
            .update(cx, |app, window, cx| {
                // Nothing starts there before somebody has entered it.
                app.remotes.last_mut().unwrap().auth = SshAuth::Password;
                app.reconnecting.clear();
                app.tick(window, cx);
                assert!(!app.reconnecting.contains_key(&iid), "it's tried again");
                assert!(app.terminals[&iid].read(cx).exited());
            })
            .unwrap();
    });
}

/// A pane in tmux on a host with a loop's run, whose client ended with 0. A tick asks the
/// session's owner, who says whether it still `runs`.
fn asked_after_a_clean_end(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    runs: StillRuns,
    post_run: PostRunAction,
) -> Uuid {
    let iid = remote_pane_ended_with(cx, window, 0, true);
    window
        .update(cx, |app, _, cx| {
            let launch = LoopLaunch::Installed(app.terminals[&iid].read(cx).session().id);
            let run = LoopRun::new(Uuid::new_v4(), launch, post_run);
            app.track_loop_run(iid, run, cx);
        })
        .unwrap();
    ask_after(cx, window, iid, runs);
    iid
}

fn ask_after(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, iid: Uuid, runs: StillRuns) {
    window
        .update(cx, |app, window, cx| {
            app.settings.close_on_exit = true;
            app.tick(window, cx);
            let open = app.workspace.instance(iid).is_some();
            assert!(open, "it closed without asking");
        })
        .unwrap();
    answer(cx, runs);
}

/// Say whether the one session that was asked about still `runs`.
pub(super) fn answer(cx: &mut TestAppContext, runs: StillRuns) {
    cx.run_until_parked();
    let asked = ASKED.with_borrow_mut(std::mem::take);
    assert_eq!(asked.len(), 1, "how often the session's owner was asked");
    asked[0].try_send(runs).unwrap();
    cx.run_until_parked();
}

/// tmux's client ends with 0 when its program does, and also when somebody detaches it to
/// leave the program running.
#[test]
fn a_detached_pane_stays_open() {
    for runs in [Ok(true), Err(anyhow::anyhow!("no answer"))] {
        with_app(|cx, window, _| {
            let iid = asked_after_a_clean_end(cx, window, runs, PostRunAction::Leave);
            window
                .update(cx, |app, window, cx| {
                    app.process_running_loops(cx);
                    assert!(app.running_loops.contains_key(&iid), "a second one starts");
                    app.tick(window, cx);
                    let pane = app.workspace.instance(iid);
                    let pane = pane.expect("closing the pane ends the session");
                    let state = app.control_state(pane, cx);
                    assert_eq!(state, Some(AgentState::Exited), "ctl waits for it");
                })
                .unwrap();
            assert!(ASKED.with_borrow(Vec::is_empty), "it's asked every second");
        });
    }
}

/// A session of that name is somebody else's by then, as when another machine has just
/// restarted the pane.
#[test]
fn a_pane_that_closes_by_itself_ends_no_session() {
    for in_tmux in [true, false] {
        with_app(|cx, window, _| {
            let iid = if in_tmux {
                asked_after_a_clean_end(cx, window, Ok(false), PostRunAction::Leave)
            } else {
                remote_pane_ended_with(cx, window, 0, false)
            };
            window
                .update(cx, |app, window, cx| {
                    app.settings.close_on_exit = true;
                    app.tick(window, cx);
                    assert!(app.workspace.instance(iid).is_none(), "it stays open");
                    // What a close asks the host to end, now or when it connects.
                    let pid = app.workspace.active_project.unwrap();
                    assert!(app.closed_sessions_of(pid).is_empty());
                })
                .unwrap();
        });
    }
}

/// The new client got through, and then the agent ended. A loop needn't wait for it either.
#[test]
fn a_pane_whose_session_ended_isnt_reconnecting() {
    for post_run in [PostRunAction::Leave, PostRunAction::Exit] {
        with_app(|cx, window, _| {
            let iid = asked_after_a_clean_end(cx, window, Ok(false), post_run);
            window
                .read_with(cx, |app, cx| {
                    assert!(!app.reconnecting.contains_key(&iid));
                    assert!(!app.may_be_detached(iid, cx));
                    assert!(!app.running_loops.contains_key(&iid), "{post_run:?}");
                })
                .unwrap();
        });
    }
}

/// `/background` ends Claude with 0, as quitting it does, but the conversation goes on, and
/// the pane is how to get back to it.
#[test]
fn a_pane_whose_claude_moved_its_conversation_to_the_background_stays_open() {
    let hour = Duration::from_secs(3600);
    for (moved_before, opens, stays) in [
        (Some(Duration::ZERO), true, true),
        // Claude doesn't list the new one any more, and it never had a message.
        (Some(Duration::ZERO), false, false),
        // Somebody went back to it here, and quit.
        (Some(hour), true, false),
        (None, true, false),
    ] {
        with_app(|cx, window, _| {
            let data = muxel_store::data_dir().unwrap();
            let home = data.join("home");
            let _home = super::claude_test_home(Some(home.clone()));
            let iid = remote_pane_ended_with(cx, window, 0, false);
            let [old, next] = [(); 2].map(|_| Uuid::new_v4().to_string());
            let transcript = |id: &str, lines: &[serde_json::Value]| {
                let path = muxel_core::claude_session_path(&home, &data.join("project"), id);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                let lines: String = lines.iter().map(|line| format!("{line}\n")).collect();
                std::fs::write(path, lines).unwrap();
            };
            let message = serde_json::json!({"type": "user", "sessionId": old});
            let line = moved_before.map(|before| {
                let at =
                    chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now() - before);
                serde_json::json!({"type": "continued-in", "timestamp": at.to_rfc3339(),
                    "sessionId": old, "continuedInSessionId": next})
            });
            transcript(
                &old,
                &[Some(message), line]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>(),
            );
            transcript(
                &next,
                &[serde_json::json!({"type": "ai-title", "sessionId": next})],
            );
            let job = home.join(".claude/jobs").join(&next[..8]);
            std::fs::create_dir_all(&job).unwrap();
            if opens {
                let state = serde_json::json!({"sessionId": next}).to_string();
                std::fs::write(job.join("state.json"), state).unwrap();
            }
            window
                .update(cx, |app, window, cx| {
                    app.settings.close_on_exit = true;
                    app.reconnecting.clear();
                    let instance = app.workspace.instance_mut(iid).unwrap();
                    instance.program = Some("claude".into());
                    instance.session_id = Some(old.clone());
                    instance.use_tmux = false;
                    instance.tmux_session = None;
                    let pid = instance.project_id;
                    app.workspace.project_mut(pid).unwrap().remote = None;
                    app.tick(window, cx);
                    assert!(app.workspace.instance(iid).is_some(), "before it was read");
                })
                .unwrap();
            cx.run_until_parked();
            window
                .update(cx, |app, window, cx| {
                    app.tick(window, cx);
                    let open = app.workspace.instance(iid).is_some();
                    assert_eq!(open, stays, "moved {moved_before:?} ago, opens: {opens}");
                })
                .unwrap();
        });
    }
}

/// Claude couldn't open a conversation that it has in a background session, and the pane
/// has to say so. In tmux the client ends with 0 then, as when somebody quits Claude. Only
/// the early end tells them apart, however late the session's owner answers.
#[test]
fn a_pane_whose_background_conversation_didnt_open_stays() {
    for (in_tmux, code, seconds, stays) in [
        (false, 1, 60, true),
        (false, 0, 60, false),
        (true, 0, 0, true),
        (true, 0, 60, false),
    ] {
        with_app(|cx, window, _| {
            let iid = remote_pane_ended_with(cx, window, code, in_tmux);
            let started = |app: &mut MuxelApp, seconds| {
                let at = Instant::now() - Duration::from_secs(seconds);
                app.terminal_launches.insert(iid, (at, true));
            };
            window
                .update(cx, |app, _, _| {
                    started(app, seconds);
                    let launch = ClaudeBackgroundLaunch::after(None);
                    app.claude_background.insert(iid, launch);
                })
                .unwrap();
            if in_tmux {
                ask_after(cx, window, iid, Ok(false));
            }
            window
                .update(cx, |app, window, cx| {
                    app.settings.close_on_exit = true;
                    started(app, 60);
                    app.tick(window, cx);
                    let case = format!("tmux {in_tmux}, code {code}, after {seconds} s");
                    let open = app.workspace.instance(iid).is_some();
                    assert_eq!(open, stays, "whether it stays: {case}");
                    let launch = app.claude_background.get(&iid);
                    let advice = launch.and_then(|launch| launch.advice());
                    assert_eq!(advice.is_some(), stays, "whether it says why: {case}");
                })
                .unwrap();
        });
    }
}

/// ssh ends with 255 when it can't connect, or loses the connection.
#[test]
fn a_conversation_outlives_a_connection_that_fails_right_after_the_start() {
    for (code, kept) in [(255, true), (1, false)] {
        with_app(|cx, window, _| {
            let iid = remote_pane_ended_with(cx, window, code, false);
            window
                .update(cx, |app, window, cx| {
                    // Nothing starts there before somebody has entered it.
                    app.remotes.last_mut().unwrap().auth = SshAuth::Password;
                    app.reconnecting.clear();
                    let instance = app.workspace.instance_mut(iid).unwrap();
                    instance.program = Some("grok".into());
                    instance.tmux_session = None;
                    instance.session_id = Some("conversation".into());
                    app.terminal_launches.insert(iid, (Instant::now(), true));
                    app.tick(window, cx);
                    let id = app.workspace.instance(iid).unwrap().session_id.as_deref();
                    assert_eq!(id == Some("conversation"), kept, "exit {code}");
                })
                .unwrap();
        });
    }
}

/// The host's switch can be off by now. A start without tmux would put a second agent
/// beside the one that goes on in the session.
#[test]
fn a_pane_goes_back_to_its_session_with_tmux_turned_off_since() {
    let starts_in_tmux =
        |app: &mut MuxelApp, iid, window: &mut Window, cx: &mut Context<MuxelApp>| {
            app.terminal_launching.clear();
            let launch = app.prepare_terminal_spawn(iid, window, cx).unwrap();
            let (_, command, _) = launch.ready_parts().expect("its owner is on record");
            command.args.last().unwrap().contains("new-session")
        };
    with_app(|cx, window, probes| {
        let iid = remote_pane_ended_with(cx, window, 0, true);
        window
            .update(cx, |app, window, cx| {
                app.reconnecting.clear();
                app.workspace.instance_mut(iid).unwrap().use_tmux = false;
                app.remotes.last_mut().unwrap().default_use_tmux = false;
                let launch = LoopLaunch::Installed(app.terminals[&iid].read(cx).session().id);
                let run = LoopRun::new(Uuid::new_v4(), launch, PostRunAction::Leave);
                app.track_loop_run(iid, run, cx);
                app.restart_agent(iid, window, cx);
                assert!(!app.terminals.contains_key(&iid), "a real ssh started");
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(probes.count(), 1, "nothing attaches");
        window
            .update(cx, |app, window, cx| {
                let instance = app.workspace.instance_mut(iid).unwrap();
                instance.tmux_socket = Some(crate::integrations::profile_tmux_socket());
                assert!(starts_in_tmux(app, iid, window, cx), "after a detach");
                assert_eq!(app.tmux_sessions(cx).len(), 1, "Quit doesn't know it");
                app.attaching.clear();
                assert!(
                    starts_in_tmux(app, iid, window, cx),
                    "a loop's agent may be at it"
                );
                app.running_loops.clear();
                assert!(!starts_in_tmux(app, iid, window, cx), "the switch is off");
                app.reconnecting.insert(iid, 1);
                assert!(
                    starts_in_tmux(app, iid, window, cx),
                    "after a lost connection"
                );
                app.terminal_launching.clear();
            })
            .unwrap();
        let there = TerminalView::has_visible_content;
        run_until(cx, window, iid, "/k echo attached", true, there);
        window
            .update(cx, |app, _, cx| {
                assert_eq!(app.tmux_sessions(cx).len(), 1, "Quit can't end its session");
                app.session_left.insert(iid, SessionLeft::Ended);
                assert!(
                    app.tmux_sessions(cx).is_empty(),
                    "it can be somebody else's"
                );
            })
            .unwrap();
    });
}

/// Restart ends a pane's session before it starts a new one.
#[test]
fn restart_attaches_a_detached_pane_again() {
    with_app(|cx, window, probes| {
        let iid = remote_pane_ended_with(cx, window, 0, true);
        let ends_the_session = |cx: &mut TestAppContext| {
            window
                .update(cx, |app, window, cx| {
                    app.tick(window, cx);
                    app.restart_agent(iid, window, cx);
                    assert!(!app.terminals.contains_key(&iid), "a real ssh started");
                    app.terminal_restarts.contains(iid)
                })
                .unwrap()
        };
        // With the session's owner on record, a launch asks nobody and starts its program.
        let set_owner = |cx: &mut TestAppContext, known: bool| {
            window
                .update(cx, |app, _, _| {
                    app.terminal_launching.clear();
                    let instance = app.workspace.instance_mut(iid).unwrap();
                    instance.tmux_socket = known.then(crate::integrations::profile_tmux_socket);
                })
                .unwrap();
        };
        assert!(!ends_the_session(cx));
        cx.run_until_parked();
        assert_eq!(probes.count(), 1, "nothing attaches");
        probes.fail(0, "no answer");
        cx.run_until_parked();
        assert!(!ends_the_session(cx), "the host didn't answer");
        set_owner(cx, true);
        run_to_its_end(cx, window, iid, 255, true);
        set_owner(cx, false);
        assert!(!ends_the_session(cx), "ssh came up, and then failed");

        // A client that is there, first for a moment and then for a while.
        set_owner(cx, true);
        let there = TerminalView::has_visible_content;
        run_until(cx, window, iid, "/k echo attached", true, there);
        window
            .update(cx, |app, window, cx| {
                for (secs, detached) in [(0, true), (5, false)] {
                    let launch = app.terminal_launches.get_mut(&iid).unwrap();
                    launch.0 = Instant::now() - Duration::from_secs(secs);
                    app.tick(window, cx);
                    assert_eq!(app.may_be_detached(iid, cx), detached, "after {secs} s");
                }
            })
            .unwrap();
    });
}

/// The spoken wake command brings back every pane whose program has ended.
#[test]
fn waking_a_detached_pane_goes_back_to_its_session() {
    with_app(|cx, window, probes| {
        let iid = remote_pane_ended_with(cx, window, 0, true);
        window
            .update(cx, |app, window, cx| {
                app.reconnecting.clear();
                app.workspace.instance_mut(iid).unwrap().use_tmux = false;
                app.remotes.last_mut().unwrap().default_use_tmux = false;
                assert!(app.ensure_instance_running(iid, window, cx));
                assert!(!app.terminals.contains_key(&iid), "a second agent started");
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(probes.count(), 1, "nothing attaches");
    });
}

/// Connecting its project attaches the pane as well.
#[test]
fn a_detached_pane_waits_for_its_project_to_connect() {
    with_app(|cx, window, probes| {
        let iid = remote_pane_ended_with(cx, window, 0, true);
        window
            .update(cx, |app, window, cx| {
                app.remote_connecting
                    .insert(app.workspace.active_project.unwrap());
                app.restart_agent(iid, window, cx);
                assert!(!app.terminals.contains_key(&iid), "the old client stays");
                assert!(app.may_be_detached(iid, cx));
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(probes.count(), 0, "it didn't wait for its project");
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

/// A new pane's agent is new, so its task doesn't hang on an answer from the host.
#[test]
fn a_loop_on_a_host_that_doesnt_answer_gets_its_task() {
    with_app(|cx, window, probes| {
        exited_remote_pane(cx, window); // a project on a host that uses tmux
        let session = window
            .update(cx, |app, window, cx| {
                let pid = app.workspace.active_project.unwrap();
                let mut lp = muxel_core::Loop::new("Nightly", pid);
                lp.prompt = "echo submitted".into();
                let preset = muxel_core::AgentPreset::amp();
                let iid = app.spawn_loop_agent(&lp, &preset, window, cx).unwrap();
                assert_eq!(probes.count(), 2, "it doesn't run in tmux");
                let ticket = &app.terminal_launching[&iid];
                let (token, reason) = (ticket.token, ticket.reason);
                let instance = app.workspace.instance_mut(iid).unwrap();
                instance.tmux_session = Some("fixture".into());
                instance.tmux_socket = Some(crate::integrations::profile_tmux_socket());
                let (meta, mut spec, size) = app
                    .prepare_reserved_terminal_spawn(iid, token, reason, cx)
                    .unwrap()
                    .ready_parts()
                    .expect("Amp's command needs no worker");
                // The same launch, with a program on this machine in ssh's place.
                spec.program = "cmd.exe".into();
                spec.args = ["/d", "/k"].map(String::from).to_vec();
                let no_answer = muxel_terminal::TmuxInputRoute::new("fixture", false, |_, _| {
                    Err(std::io::ErrorKind::Unsupported.into())
                });
                let spec = spec.with_tmux_input(no_answer);
                let launch = TerminalLaunch::spawn_for_instance(spec, size, iid).unwrap();
                app.finish_terminal_spawn(meta, Ok(launch), window, cx);
                app.terminals[&iid].read(cx).session().clone()
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        while !session.has_submitted_turn() {
            assert!(Instant::now() < deadline, "the loop never got its task");
            cx.executor().advance_clock(Duration::from_millis(250));
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
    });
}

const NOON: u64 = 12 * 60 * 60;
const NOON_TOD: u32 = 12 * 60 * 60;

fn host_without_client(app: &mut MuxelApp, tmux: bool) -> Uuid {
    CLIENT.set(Some(Client::Missing));
    app._loop_timer = gpui::Task::ready(());
    app._status_timer = gpui::Task::ready(());
    app.remote_branch_poll_inflight = true;
    app.notifications_enabled = false;
    let mut host = RemoteHost::new("fixture", "unused.invalid");
    host.auth = SshAuth::Password;
    host.default_use_tmux = tmux;
    app.session_passwords.insert(host.id, "fixture".into());
    let mut project = Project::new("On a host", "/srv/app");
    project.remote = Some(RemoteRef {
        host_id: host.id,
        remote_root: "/srv/app".into(),
    });
    app.remotes.push(host);
    let pid = app.workspace.add_project(project);
    app.workspace.active_project = Some(pid);
    app.current_workspace = Some(Uuid::new_v4());
    pid
}

fn start_five_minute_loop(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    tmux: bool,
) -> Uuid {
    let pid = window
        .update(cx, |app, window, cx| {
            let pid = host_without_client(app, tmux);
            let agent = AgentPreset::amp();
            let mut lp = muxel_core::Loop::new("Nightly", pid);
            lp.preset_id = Some(agent.id);
            lp.prompt = "echo submitted".into();
            lp.schedule = muxel_core::LoopSchedule::EveryMinutes { minutes: 5 };
            app.presets.push(agent);
            app.loops.push(lp);
            app.fire_loop(app.loops.len() - 1, NOON, window, cx);
            pid
        })
        .unwrap();
    cx.run_until_parked();
    pid
}

fn host_answers(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    probes: &Probes,
    index: usize,
) {
    let target = SessionTarget::new("fixture", Some(crate::integrations::profile_tmux_socket()));
    probes.0.lock().unwrap()[index]
        .take()
        .unwrap()
        .try_send(Ok(target))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        cx.executor().advance_clock(Duration::from_millis(50));
        cx.run_until_parked();
        let launching = window
            .read_with(cx, |app, _| !app.terminal_launching.is_empty())
            .unwrap();
        if !launching {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "deferred host launch never landed"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[derive(Debug, PartialEq, Eq)]
struct FailedRoadScreen {
    panes: usize,
    layout_leaves: usize,
    terminals: usize,
    failed_launches: usize,
    armed_tasks: usize,
    error_notices: usize,
    started_notices: usize,
    dev_errors: usize,
}

fn capture_screen(app: &MuxelApp, pid: Uuid) -> FailedRoadScreen {
    let panes: Vec<_> = app
        .workspace
        .instances
        .iter()
        .filter(|i| i.project_id == pid)
        .collect();
    let layout_leaves = app
        .workspace
        .project(pid)
        .and_then(|p| p.layout.as_ref())
        .map_or(0, |l| l.collect_instances().len());
    let error_notices = app
        .notifications
        .iter()
        .filter(|n| matches!(n.kind, NotifKind::Error))
        .count();
    let started_notices = app
        .notifications
        .iter()
        .filter(|n| matches!(n.kind, NotifKind::Success))
        .count();
    FailedRoadScreen {
        panes: panes.len(),
        layout_leaves,
        terminals: app.terminals.len(),
        failed_launches: app.failed_launches.len(),
        armed_tasks: panes.iter().filter(|i| i.auto_submit).count(),
        error_notices,
        started_notices,
        dev_errors: app.dev_log.len(),
    }
}

fn tick_at(
    app: &mut MuxelApp,
    now_epoch: u64,
    now_tod: u32,
    window: &mut Window,
    cx: &mut Context<MuxelApp>,
) {
    app.process_running_loops(cx);
    app.tick_loops_at(now_epoch, now_tod, window, cx);
}

fn wait_for_submission_on(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, iid: Uuid) {
    let session = window
        .read_with(cx, |app, cx| {
            app.terminals
                .get(&iid)
                .expect("expected live terminal for pane")
                .read(cx)
                .session()
                .clone()
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while !session.has_submitted_turn() {
        assert!(
            Instant::now() < deadline,
            "the recovered loop never got its task"
        );
        cx.executor().advance_clock(Duration::from_millis(250));
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn wait_for_submission(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) {
    let iid = window
        .read_with(cx, |app, _| {
            assert_eq!(
                app.terminals.len(),
                1,
                "recovered run did not open its terminal"
            );
            *app.terminals.keys().next().unwrap()
        })
        .unwrap();
    wait_for_submission_on(cx, window, iid);
}

fn reload_saved_project(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, pid: Uuid) {
    window
        .update(cx, |app, window, cx| {
            let path = muxel_store::workspace_doc_path(app.current_workspace.unwrap()).unwrap();
            let saved = muxel_store::load_workspace_from(&path).unwrap();
            for view in app.terminals.values() {
                view.read(cx).session().kill();
            }
            app.terminals.clear();
            app.failed_launches.clear();
            app.running_loops.clear();
            app.terminal_launching.clear();
            app.terminal_launches.clear();
            app.workspace = saved;
            app.spawn_project_terminals_now(pid, window, cx);
        })
        .unwrap();
    cx.run_until_parked();
}

#[test]
fn a_missing_ssh_client_never_opens_a_local_shell() {
    with_app_drawing(true, |cx, window, _| {
        let marker = std::env::temp_dir().join(format!("muxel-ssh-guard-{}.txt", Uuid::new_v4()));
        let _ = std::fs::remove_file(&marker);
        let iid = window
            .update(cx, |app, window, cx| {
                app.show_terms = false;
                app.show_workspace_selector = false;
                let pid = host_without_client(app, false);
                let instance = Instance::shell(pid);
                let iid = instance.id;
                app.workspace.add_instance(instance);
                app.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(iid));
                let (spec, _) = app.command_for(iid, None).unwrap();
                assert!(
                    !spec.allow_shell_fallback,
                    "a local shell could be attempted"
                );
                app.spawn_terminal(iid, window, cx);
                app.focus_instance(iid, window, cx);
                window.activate_window();
                iid
            })
            .unwrap();
        cx.run_until_parked();
        cx.simulate_input(
            window.into(),
            &format!("echo ran > \"{}\"", marker.display()),
        );
        cx.simulate_keystrokes(window.into(), "enter");
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(100));
        let ran = marker.exists();
        let _ = std::fs::remove_file(&marker);
        assert!(!ran, "typing reached a local shell");
        window
            .read_with(cx, |app, _| {
                assert!(
                    !app.terminals.contains_key(&iid),
                    "a local shell opened in the host's pane"
                );
                assert!(
                    app.failed_launches.get(&iid).is_some_and(|e| !e.is_empty()),
                    "the pane shows no launch error"
                );
            })
            .unwrap();
    });
}

#[test]
fn a_host_loop_keeps_firing_when_ssh_client_fails_and_runs_when_it_returns() {
    for tmux in [false, true] {
        with_app(|cx, window, probes| {
            let pid = start_five_minute_loop(cx, window, tmux);
            if tmux {
                assert_eq!(probes.count(), 1);
                host_answers(cx, window, probes, 0);
            }
            window
                .update(cx, |app, window, cx| {
                    assert!(app.terminals.is_empty(), "a fallback shell opened");
                    assert_eq!(app.failed_launches.len(), 1);
                    let path =
                        muxel_store::workspace_doc_path(app.current_workspace.unwrap()).unwrap();
                    let saved = muxel_store::load_workspace_from(&path).unwrap();
                    let pane = saved
                        .instances
                        .iter()
                        .find(|i| i.project_id == pid)
                        .unwrap();
                    assert!(
                        !pane.auto_submit,
                        "failed SSH spawn left auto_submit armed for reopen"
                    );
                    assert_eq!(
                        pane.system_prompt.as_deref(),
                        Some("echo submitted"),
                        "failed SSH spawn erased task text"
                    );
                    // 12:01 is not due yet.
                    tick_at(app, NOON + 60, NOON_TOD + 60, window, cx);
                    assert_eq!(
                        app.workspace
                            .instances
                            .iter()
                            .filter(|i| i.project_id == pid)
                            .count(),
                        1
                    );
                    // 12:05 fires again.
                    tick_at(app, NOON + 300, NOON_TOD + 300, window, cx);
                    assert_eq!(
                        app.workspace
                            .instances
                            .iter()
                            .filter(|i| i.project_id == pid)
                            .count(),
                        2,
                        "12:05 fire was skipped (tmux={tmux})"
                    );
                })
                .unwrap();
            if tmux {
                assert_eq!(probes.count(), 2);
                host_answers(cx, window, probes, 1);
            }
            window
                .update(cx, |app, window, cx| {
                    assert!(app.terminals.is_empty());
                    assert_eq!(app.failed_launches.len(), 2);
                    // Client returns before 12:10; the next fire runs on the host.
                    CLIENT.set(Some(Client::Working));
                    tick_at(app, NOON + 600, NOON_TOD + 600, window, cx);
                })
                .unwrap();
            if tmux {
                assert_eq!(probes.count(), 3);
                host_answers(cx, window, probes, 2);
            }
            wait_for_submission(cx, window);
        });
    }
}

#[test]
fn three_failed_ssh_fires_leave_the_same_screen_as_three_failed_lookups() {
    let run_failed_lookup_road = || {
        let mut screen = None;
        with_app(|cx, window, probes| {
            let pid = start_five_minute_loop(cx, window, true);
            for (step, offset) in [(0usize, 0u64), (1, 300), (2, 600)] {
                if step > 0 {
                    window
                        .update(cx, |app, window, cx| {
                            tick_at(app, NOON + offset, NOON_TOD + offset as u32, window, cx);
                        })
                        .unwrap();
                }
                assert_eq!(probes.count(), step + 1);
                probes.fail(step, "the host can't be reached");
                cx.run_until_parked();
            }
            screen = Some(
                window
                    .read_with(cx, |app, _| capture_screen(app, pid))
                    .unwrap(),
            );
            window
                .update(cx, |app, window, cx| {
                    CLIENT.set(Some(Client::Working));
                    tick_at(app, NOON + 900, NOON_TOD + 900, window, cx);
                })
                .unwrap();
            assert_eq!(probes.count(), 4);
            host_answers(cx, window, probes, 3);
            wait_for_submission(cx, window);
        });
        screen.unwrap()
    };

    let lookup_screen = run_failed_lookup_road();
    assert_eq!(
        lookup_screen,
        FailedRoadScreen {
            panes: 3,
            layout_leaves: 3,
            terminals: 0,
            failed_launches: 3,
            armed_tasks: 3,
            error_notices: 3,
            started_notices: 3,
            dev_errors: 3,
        }
    );

    let expected_ssh_screen = FailedRoadScreen {
        armed_tasks: 0,
        ..lookup_screen
    };

    for tmux in [false, true] {
        let mut ssh_screen = None;
        with_app(|cx, window, probes| {
            let pid = start_five_minute_loop(cx, window, tmux);
            for (step, offset) in [(0usize, 0u64), (1, 300), (2, 600)] {
                if step > 0 {
                    window
                        .update(cx, |app, window, cx| {
                            tick_at(app, NOON + offset, NOON_TOD + offset as u32, window, cx);
                        })
                        .unwrap();
                }
                if tmux {
                    assert_eq!(probes.count(), step + 1);
                    host_answers(cx, window, probes, step);
                }
            }
            ssh_screen = Some(
                window
                    .read_with(cx, |app, _| capture_screen(app, pid))
                    .unwrap(),
            );
            window
                .update(cx, |app, window, cx| {
                    CLIENT.set(Some(Client::Working));
                    tick_at(app, NOON + 900, NOON_TOD + 900, window, cx);
                })
                .unwrap();
            if tmux {
                assert_eq!(probes.count(), 4);
                host_answers(cx, window, probes, 3);
            }
            wait_for_submission(cx, window);
        });
        assert_eq!(
            ssh_screen.unwrap(),
            expected_ssh_screen,
            "SSH failure road differed from expected screen (tmux={tmux})"
        );
    }

    // Extend the three-fire non-tmux SSH failure through a real workspace
    // reload once the client is back: with the loop off, none of the three old
    // panes submits; with the loop on, only the next scheduled fire submits.
    for loop_enabled in [false, true] {
        with_app(|cx, window, _| {
            let pid = start_five_minute_loop(cx, window, false);
            for offset in [300u64, 600] {
                window
                    .update(cx, |app, window, cx| {
                        tick_at(app, NOON + offset, NOON_TOD + offset as u32, window, cx);
                    })
                    .unwrap();
            }
            let old_ids: Vec<Uuid> = window
                .update(cx, |app, _, _| {
                    app.loops[0].enabled = loop_enabled;
                    CLIENT.set(Some(Client::Working));
                    app.workspace
                        .instances
                        .iter()
                        .filter(|i| i.project_id == pid)
                        .map(|i| i.id)
                        .collect()
                })
                .unwrap();
            assert_eq!(old_ids.len(), 3);

            reload_saved_project(cx, window, pid);
            // Advance well past the startup pre-type + submit delays so any
            // still-armed restored pane would submit.
            for _ in 0..20 {
                cx.executor().advance_clock(Duration::from_millis(250));
                cx.run_until_parked();
                std::thread::sleep(Duration::from_millis(10));
            }
            window
                .update(cx, |app, window, cx| {
                    assert_eq!(app.terminals.len(), 3);
                    for &iid in &old_ids {
                        assert!(
                            !app.terminals[&iid].read(cx).session().has_submitted_turn(),
                            "reloaded failed pane submitted old task (loop={loop_enabled})"
                        );
                        assert_eq!(
                            app.workspace
                                .instance(iid)
                                .and_then(|i| i.system_prompt.as_deref()),
                            Some("echo submitted")
                        );
                    }
                    tick_at(app, NOON + 900, NOON_TOD + 900, window, cx);
                })
                .unwrap();

            if loop_enabled {
                let fresh_id = window
                    .read_with(cx, |app, _| {
                        let ids: Vec<Uuid> = app
                            .workspace
                            .instances
                            .iter()
                            .filter(|i| i.project_id == pid && !old_ids.contains(&i.id))
                            .map(|i| i.id)
                            .collect();
                        assert_eq!(ids.len(), 1, "expected exactly one 12:15 fire");
                        ids[0]
                    })
                    .unwrap();
                wait_for_submission_on(cx, window, fresh_id);
                window
                    .read_with(cx, |app, cx| {
                        for &iid in &old_ids {
                            assert!(
                                !app.terminals[&iid].read(cx).session().has_submitted_turn(),
                                "old pane submitted while loop ran"
                            );
                        }
                    })
                    .unwrap();
            } else {
                for _ in 0..8 {
                    cx.executor().advance_clock(Duration::from_millis(250));
                    cx.run_until_parked();
                    std::thread::sleep(Duration::from_millis(10));
                }
                window
                    .read_with(cx, |app, cx| {
                        assert_eq!(app.terminals.len(), 3, "disabled loop opened a new pane");
                        for &iid in &old_ids {
                            assert!(
                                !app.terminals[&iid].read(cx).session().has_submitted_turn(),
                                "reloaded failed pane submitted with loop off"
                            );
                        }
                    })
                    .unwrap();
            }
        });
    }
}

#[test]
fn missing_sshpass_error_keeps_original_and_adds_hint() {
    with_app(|cx, window, _| {
        window
            .update(cx, |app, window, cx| {
                let pid = host_without_client(app, false);
                let instance = Instance::shell(pid);
                let iid = instance.id;
                app.workspace.add_instance(instance);
                PROGRAM_ON_PATH.set(Some(false));
                let meta = TerminalSpawnMeta {
                    instance_id: iid,
                    token: 0,
                    program: "sshpass".into(),
                    cwd: String::new(),
                    was_resume: false,
                    task_launch_hash: None,
                    started: Instant::now(),
                };
                app.install_terminal_spawn(
                    meta,
                    Err(anyhow::anyhow!("permission denied")),
                    window,
                    cx,
                );
                let shown = &app.failed_launches[&iid];
                assert!(shown.contains("permission denied"), "{shown}");
                assert!(shown.contains("Password auth needs `sshpass`."), "{shown}");
                let notice = app.notifications.last().expect("error notice");
                assert!(notice.subtitle.contains("permission denied"));
                assert!(notice.subtitle.contains("Password auth needs `sshpass`."));
            })
            .unwrap();
    });
}

#[test]
fn missing_ssh_error_keeps_original_and_adds_hint() {
    with_app(|cx, window, _| {
        window
            .update(cx, |app, window, cx| {
                let pid = host_without_client(app, false);
                let instance = Instance::shell(pid);
                let iid = instance.id;
                app.workspace.add_instance(instance);
                let make_meta = || TerminalSpawnMeta {
                    instance_id: iid,
                    token: 0,
                    program: "ssh".into(),
                    cwd: String::new(),
                    was_resume: false,
                    task_launch_hash: None,
                    started: Instant::now(),
                };
                PROGRAM_ON_PATH.set(Some(false));
                app.install_terminal_spawn(
                    make_meta(),
                    Err(anyhow::anyhow!("permission denied")),
                    window,
                    cx,
                );
                let shown = &app.failed_launches[&iid];
                assert!(shown.contains("permission denied"), "{shown}");
                assert!(
                    shown.contains("Install the OpenSSH client (`ssh`)."),
                    "{shown}"
                );

                // When `ssh` is on PATH, keep only the original error.
                PROGRAM_ON_PATH.set(Some(true));
                app.install_terminal_spawn(
                    make_meta(),
                    Err(anyhow::anyhow!("too many open files")),
                    window,
                    cx,
                );
                assert_eq!(app.failed_launches[&iid], "too many open files");
            })
            .unwrap();
    });
}
