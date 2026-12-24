//! When ssh can't start for a pane on a host, the pane shows why, and no shell
//! opens on this computer instead.

use super::remote_reconnect_tests::with_app;
use super::{MuxelApp, program_on_path, unix_now};
use crate::integrations::NO_SSHPASS_ON_WINDOWS;
use gpui::Task;
use muxel_core::{AgentPreset, Instance, Loop, PaneNode, Project, RemoteHost, RemoteRef, SshAuth};
use uuid::Uuid;

/// A project on a host with a saved password. Its ssh needs `sshpass`, which
/// Windows doesn't have, so no pane of it can start.
fn project_on_a_host(app: &mut MuxelApp, use_tmux: bool) -> Uuid {
    assert!(!program_on_path("sshpass"), "this computer has sshpass");
    app._loop_timer = Task::ready(());
    app._status_timer = Task::ready(());
    app.remote_branch_poll_inflight = true;
    app.notifications_enabled = false;
    let mut host = RemoteHost::new("fixture", "unused.invalid");
    host.auth = SshAuth::Password;
    host.default_use_tmux = use_tmux;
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

fn shell_pane(app: &mut MuxelApp, pid: Uuid) -> Uuid {
    let instance = Instance::shell(pid);
    let iid = instance.id;
    app.workspace.add_instance(instance);
    app.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(iid));
    iid
}

#[test]
fn a_host_pane_whose_ssh_cant_start_opens_no_shell_here() {
    with_app(|cx, window, _| {
        window
            .update(cx, |app, window, cx| {
                let pid = project_on_a_host(app, false);
                let iid = shell_pane(app, pid);
                app.spawn_terminal(iid, window, cx);
                assert!(
                    !app.terminals.contains_key(&iid),
                    "a shell on this computer opened in the host's pane"
                );
                let error = &app.failed_launches[&iid];
                assert_eq!(error, NO_SSHPASS_ON_WINDOWS);
            })
            .unwrap();
    });
}

/// Without tmux on the host the launch fails at once. With it, the look for the
/// pane's session fails first, on a worker.
#[test]
fn a_loop_that_cant_start_on_its_host_opens_one_pane() {
    for use_tmux in [false, true] {
        with_app(|cx, window, probes| {
            let (pid, idx) = window
                .update(cx, |app, window, cx| {
                    let pid = project_on_a_host(app, use_tmux);
                    let agent = AgentPreset {
                        name: "Agent".into(),
                        program: Some("agent".into()),
                        ..AgentPreset::shell()
                    };
                    let mut lp = Loop::new("Nightly", pid);
                    lp.preset_id = Some(agent.id);
                    app.presets.push(agent);
                    app.loops.push(lp);
                    let idx = app.loops.len() - 1;
                    app.fire_loop(idx, unix_now(), window, cx);
                    (pid, idx)
                })
                .unwrap();
            cx.run_until_parked();
            let panes = |app: &MuxelApp| {
                let panes = app.workspace.instances.iter();
                panes.filter(|pane| pane.project_id == pid).count()
            };
            if use_tmux {
                assert_eq!(probes.count(), 1);
                probes.fail(0, "the host can't be reached");
                cx.run_until_parked();
            }
            window
                .update(cx, |app, window, cx| {
                    assert_eq!(app.failed_launches.len(), 1);
                    let saved = app.current_workspace.unwrap();
                    let saved = muxel_store::workspace_doc_path(saved).unwrap();
                    let saved = muxel_store::load_workspace_from(&saved).unwrap();
                    let unsent = saved.instances.iter().filter(|pane| pane.auto_submit);
                    let mut feed = app.notifications.iter();
                    let started = feed.any(|event| event.title.contains("started"));
                    // With tmux the look for the session is still on when the loop
                    // fires, so the feed can't know better.
                    assert_eq!(
                        (unsent.count(), started),
                        (0, use_tmux),
                        "prompts sent when the workspace is opened again, and whether \
                         the feed says it started (tmux on the host: {use_tmux})"
                    );
                    app.loops[idx].last_run = Some(1);
                    app.tick_loops(window, cx);
                    assert_eq!(
                        panes(app),
                        1,
                        "the next fire opened another pane (tmux on the host: {use_tmux})"
                    );
                    app.run_loop_now(idx, window, cx);
                    assert_eq!(
                        panes(app),
                        2,
                        "a person couldn't run the loop again (tmux on the host: {use_tmux})"
                    );
                })
                .unwrap();
        });
    }
}
