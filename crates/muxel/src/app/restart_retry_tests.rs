//! Restart in a pane that isn't connected to its session yet only launches it. It
//! ends no session: an agent in there may be at work.

use super::remote_reconnect_tests::with_app;
use super::{MuxelApp, claude_test_home};
use gpui::{AppContext as _, Task, TestAppContext, WindowHandle};
use muxel_core::tmux::{SessionTarget, Socket};
use muxel_core::{AgentPreset, Instance, PaneNode, Project, RemoteHost, RemoteRef};
use muxel_terminal::{CommandSpec, TerminalLaunch, TerminalView, TmuxInputRoute};
use std::cell::RefCell;
use std::time::{Duration, Instant};
use uuid::Uuid;

const SESSION: &str = "work";

thread_local! {
    static ENDED: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
}

/// Whether a test watches the sessions Restart ends. Then no command runs, and
/// `session` counts as ended.
pub(super) fn ends_session(session: &SessionTarget) -> bool {
    ENDED.with_borrow_mut(|ended| {
        let Some(ended) = ended else {
            return false;
        };
        ended.push(session.name.clone());
        true
    })
}

/// The sessions Restart has ended while this lives.
struct Ended;

impl Ended {
    fn watch() -> Self {
        ENDED.set(Some(Vec::new()));
        Self
    }

    fn names(&self) -> Vec<String> {
        ENDED.with_borrow(|ended| ended.clone().unwrap())
    }
}

impl Drop for Ended {
    fn drop(&mut self) {
        ENDED.set(None);
    }
}

/// `instance` alone in `project`, with the tmux session it runs in.
fn add_pane(app: &mut MuxelApp, project: Project, instance: Instance, socket: Socket) -> Uuid {
    app._loop_timer = Task::ready(());
    app._status_timer = Task::ready(());
    app.remote_branch_poll_inflight = true;
    app.notifications_enabled = false;
    let pid = app.workspace.add_project(project);
    let iid = instance.id;
    app.workspace.add_instance(Instance {
        project_id: pid,
        use_tmux: true,
        tmux_session: Some(SESSION.into()),
        tmux_socket: Some(socket),
        ..instance
    });
    app.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(iid));
    app.workspace.active_project = Some(pid);
    app.current_workspace = Some(Uuid::new_v4());
    iid
}

/// A pane on a host, in a session of the host's own tmux server, as an imported
/// one is. Each launch asks the host for that session first.
fn pane_on_a_host(app: &mut MuxelApp) -> Uuid {
    let host = RemoteHost::new("fixture", "unused.invalid");
    let mut project = Project::new("On a host", "/srv/app");
    project.remote = Some(RemoteRef {
        host_id: host.id,
        remote_root: "/srv/app".into(),
    });
    app.remotes.push(host);
    let instance = Instance::shell(project.id);
    add_pane(app, project, instance, Socket::Default)
}

fn failed(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, iid: Uuid) -> bool {
    window
        .read_with(cx, |app, _| app.failed_launches.contains_key(&iid))
        .unwrap()
}

fn restart(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, iid: Uuid) {
    window
        .update(cx, |app, window, cx| app.restart_agent(iid, window, cx))
        .unwrap();
    cx.run_until_parked();
}

/// A slow host makes people press Restart again while it launches.
#[test]
fn restart_after_a_failed_launch_on_a_host_leaves_the_session_running() {
    with_app(|cx, window, probes| {
        let ended = Ended::watch();
        let iid = window
            .update(cx, |app, window, cx| {
                let iid = pane_on_a_host(app);
                app.spawn_terminal(iid, window, cx);
                iid
            })
            .unwrap();
        cx.run_until_parked();
        probes.fail(0, "the host didn't answer");
        cx.run_until_parked();
        assert!(failed(cx, window, iid));
        for press in ["first", "second"] {
            restart(cx, window, iid);
            assert!(
                ended.names().is_empty(),
                "the {press} Restart ended a session whose agent may still be at work"
            );
            assert_eq!(probes.count(), 2, "launches after the {press} Restart");
        }
    });
}

/// When a host can't be reached, its project shows that, and its panes have no
/// error of their own.
#[test]
fn restart_after_a_project_couldnt_connect_leaves_the_session_running() {
    with_app(|cx, window, probes| {
        let ended = Ended::watch();
        let (pid, iid) = window
            .update(cx, |app, _, _| {
                let iid = pane_on_a_host(app);
                let pid = app.workspace.active_project.unwrap();
                let error = "the host can't be reached".to_string();
                app.remote_connect_failed.insert(pid, error);
                // Another project opens the host's connection. This one waits for
                // that, so no ssh runs.
                let (host, other) = (app.remotes[0].id, Uuid::new_v4());
                app.host_connects.begin(host, other, true, Instant::now());
                (pid, iid)
            })
            .unwrap();
        for press in ["first", "second"] {
            restart(cx, window, iid);
            assert!(
                ended.names().is_empty(),
                "the {press} Restart ended a session whose agent may still be at work"
            );
            window
                .read_with(cx, |app, _| {
                    assert!(app.remote_connecting.contains(&pid), "it doesn't connect");
                    assert!(app.remote_connect_failed.is_empty());
                })
                .unwrap();
        }
        assert_eq!(probes.count(), 0, "the pane didn't wait for its project");
    });
}

/// The ssh client is there long before it's through to the session.
#[test]
fn restart_before_the_client_has_drawn_leaves_the_session_running() {
    with_app(|cx, window, probes| {
        let ended = Ended::watch();
        let iid = window
            .update(cx, |app, window, cx| {
                let iid = pane_on_a_host(app);
                let route = TmuxInputRoute::new(SESSION, false, |_, _| {
                    Err(std::io::ErrorKind::Unsupported.into())
                });
                let silent = ["/d", "/q", "/c", "more"].map(String::from).to_vec();
                let client = CommandSpec::program("cmd.exe", silent).with_tmux_input(route);
                let client = TerminalLaunch::spawn(client, (80, 24)).unwrap();
                let view = cx.new(|cx| TerminalView::new(client, iid, Instant::now(), window, cx));
                app.terminals.insert(iid, view);
                app.terminal_launches.insert(iid, (Instant::now(), false));
                assert!(app.terminal_is_loading(iid, cx));
                iid
            })
            .unwrap();
        restart(cx, window, iid);
        assert!(
            ended.names().is_empty(),
            "Restart ended a session whose agent may still be at work"
        );
        assert_eq!(probes.count(), 1, "Restart didn't launch the pane again");
    });
}

/// Claude's launch can fail on this computer as well, before it attaches.
#[test]
fn restart_after_a_conversation_couldnt_be_saved_leaves_the_session_running() {
    with_app(|cx, window, _| {
        let ended = Ended::watch();
        let home = muxel_store::data_dir().unwrap().join("home");
        std::fs::create_dir_all(home.join(".claude/projects")).unwrap();
        let _home = claude_test_home(Some(home));
        let iid = window
            .update(cx, |app, window, cx| {
                let root = muxel_store::data_dir().unwrap().join("project");
                std::fs::create_dir_all(&root).unwrap();
                let project = Project::new("Local", root);
                let preset = AgentPreset::claude();
                let instance = Instance::from_preset(project.id, &preset);
                app.presets.push(preset);
                let iid = add_pane(app, project, instance, Socket::Private);
                // Nothing can be saved over a folder.
                let saved = muxel_store::workspace_doc_path(app.current_workspace.unwrap());
                std::fs::create_dir_all(saved.unwrap()).unwrap();
                app.spawn_terminal(iid, window, cx);
                iid
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        while !failed(cx, window, iid) {
            assert!(Instant::now() < deadline, "the launch didn't fail");
            cx.executor().advance_clock(Duration::from_millis(250));
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(20));
        }
        restart(cx, window, iid);
        assert!(
            ended.names().is_empty(),
            "Restart ended a session whose agent may still be at work"
        );
    });
}

/// It may have failed before the session ended, which is what was asked for.
/// Once that is done, a launch that fails is like any other.
#[test]
fn restart_after_a_failed_restart_ends_the_session_once() {
    with_app(|cx, window, probes| {
        let ended = Ended::watch();
        let iid = window
            .update(cx, |app, _, _| {
                let iid = pane_on_a_host(app);
                app.fail_restart(iid, "Couldn't restart", "the host didn't answer");
                iid
            })
            .unwrap();
        restart(cx, window, iid);
        assert_eq!(
            ended.names(),
            [SESSION],
            "Restart didn't finish the restart"
        );
        probes.fail(0, "the host didn't answer");
        cx.run_until_parked();
        assert!(failed(cx, window, iid));
        restart(cx, window, iid);
        assert_eq!(ended.names(), [SESSION], "Restart ended a new session");
        assert_eq!(probes.count(), 2, "Restart didn't launch the pane again");
    });
}
