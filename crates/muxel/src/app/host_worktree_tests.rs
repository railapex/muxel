//! A new agent in a project with the worktree toggle on.
use super::diff_refresh_tests::{Fixture, with_app};
use super::{MuxelApp, NotifKind, PlacementMode, WaitingPane};
use crate::test_support::TestRepo;
use gpui::{App, Focusable as _, Window};
use muxel_core::cloud::tasks::{Task, TaskStatus};
use muxel_core::ssh::PANE_WORKTREE_GONE_EXIT;
use muxel_core::worktree::{NewWorktree, NoWorktree};
use muxel_core::{
    AgentPreset, Instance, PaneNode, Project, RemoteHost, RemoteRef, SplitDirection, SshAuth,
};
use std::path::Path;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Put the project on a host where nobody answers: port 1 of this computer. A password
/// takes `sshpass`, so without that program ssh doesn't even start.
fn on_a_host(app: &mut MuxelApp, fx: &Fixture) {
    let mut host = RemoteHost::new("fixture", "127.0.0.1");
    host.port = Some(1);
    host.auth = SshAuth::Password;
    app.session_passwords.insert(host.id, "unused".into());
    app.workspace.project_mut(fx.pid).unwrap().remote = Some(RemoteRef {
        host_id: host.id,
        remote_root: "/srv/fixture".into(),
    });
    app.remotes.push(host);
    app.use_worktree = true;
}

#[test]
fn an_agent_doesnt_start_when_its_host_makes_no_worktree() {
    with_app(|cx, main, fx| {
        main.update(cx, |app, window, cx| {
            on_a_host(app, fx);
            app.add_agent(SplitDirection::Horizontal, window, cx);
        });
        cx.run_until_parked();
        main.update(cx, |app, _, _| {
            assert!(app.workspace.instances.is_empty(), "it started anyway");
            assert!(app.workspace.worktrees.is_empty());
            let said = app.notifications.last().map(|event| event.kind);
            assert_eq!(said, Some(NotifKind::Error));
        });
        let here = fx.a.git(&["branch", "--list", "muxel/*"]);
        assert_eq!(here.trim(), "", "a worktree was made on this computer");
    });
}

/// The toggle promises that an agent stays out of the project's own checkout.
#[test]
fn a_local_agent_doesnt_start_when_git_makes_no_worktree() {
    with_app(|cx, main, fx| {
        let plain = std::env::temp_dir().join(format!("muxel-plain-{}", Uuid::new_v4()));
        std::fs::create_dir(&plain).unwrap();
        let mut start = |root: &Path| {
            main.update(cx, |app, window, cx| {
                app.workspace.project_mut(fx.pid).unwrap().root_path = root.into();
                app.use_worktree = true;
                app.add_agent(SplitDirection::Horizontal, window, cx);
                let said = app.notifications.last().map(|event| event.subtitle.clone());
                (app.workspace.instances.len(), said.unwrap_or_default())
            })
        };
        let (panes, said) = start(TestRepo::init().path());
        assert_eq!(panes, 0, "it started without a commit to branch from");
        assert!(said.contains("Make the first commit"), "{said}");

        // Many keep the toggle on, and a plain folder has nothing to branch.
        assert_eq!(start(&plain).0, 1);

        std::fs::write(plain.join(".git"), "gitdir: /nowhere\n").unwrap();
        let (panes, said) = start(&plain);
        assert_eq!(panes, 1, "it started in a repository that git can't use");
        assert!(said.contains("couldn't be made"), "{said}");
        let _ = std::fs::remove_dir_all(&plain);
    });
}

/// A pane asked for now.
fn waiting(app: &MuxelApp, pid: Uuid, window: &Window, cx: &App) -> WaitingPane {
    WaitingPane {
        pid,
        instance: Instance::from_preset(pid, &AgentPreset::shell()),
        placement: PlacementMode::Split(SplitDirection::Horizontal),
        target: app.active_instance,
        focus: true,
        folder: app.host_folder(pid),
        from: app.active_instance,
        maximized: app.maximized,
        keyboard: window.focused(cx),
    }
}

fn made(name: &str) -> Result<Option<NewWorktree>, NoWorktree> {
    Ok(Some(NewWorktree {
        path: format!("/home/fixture/{name}").into(),
        branch: format!("muxel/{name}"),
        base: Some("main".into()),
    }))
}

#[test]
fn panes_open_in_their_own_worktrees_once_those_are_made() {
    with_app(|cx, main, fx| {
        main.update(cx, |app, window, cx| {
            on_a_host(app, fx);
            let panes = [(); 3].map(|()| waiting(app, fx.pid, window, cx));
            let ids = [0, 1, 2].map(|n| panes[n].instance.id);
            let [first, second, plain] = panes;
            // The host answers in its own order.
            app.open_waiting_pane(second, made("two"), window, cx);
            app.open_waiting_pane(first, made("one"), window, cx);
            app.open_waiting_pane(plain, Ok(None), window, cx);
            let folders = ids.map(|iid| {
                let pane = app.workspace.instance(iid).expect("the pane is open");
                pane.worktree_path.clone()
            });
            let folder = |name: &str| Some(format!("/home/fixture/{name}").into());
            assert_eq!(folders, [folder("one"), folder("two"), None]);
            assert_eq!(app.workspace.worktrees.len(), 2);
            let shown = app.workspace.project(fx.pid).unwrap().instances();
            assert_eq!(shown.len(), 3);
            // The later ones don't take the keyboard from the first to open.
            assert_eq!(app.active_instance, Some(ids[1]));

            let late = waiting(app, fx.pid, window, cx);
            let field = app.broadcast_input.read(cx).focus_handle(cx);
            window.focus(&field, cx);
            app.open_waiting_pane(late, made("three"), window, cx);
            assert_eq!(app.workspace.worktrees.len(), 3);
            assert!(
                field.is_focused(window),
                "it took the keyboard from a field"
            );

            // Behind the pane that fills the window by now, nobody sees what they type.
            let late = waiting(app, fx.pid, window, cx);
            app.maximized = app.active_instance;
            app.open_waiting_pane(late, made("four"), window, cx);
            assert_eq!(app.active_instance, Some(ids[1]));
        });
    });
}

#[test]
fn a_late_pane_leaves_the_keyboard_in_another_project() {
    with_app(|cx, main, fx| {
        main.update(cx, |app, window, cx| {
            on_a_host(app, fx);
            let late = waiting(app, fx.pid, window, cx);
            // Neither project has a pane, so nothing else tells them apart.
            let other = Project::new("other", fx.b.path());
            app.workspace.active_project = Some(app.workspace.add_project(other));
            app.open_waiting_pane(late, made("one"), window, cx);
            assert_eq!(app.workspace.instances.len(), 1);
            assert_eq!(app.active_instance, None);
        });
    });
}

#[test]
fn a_task_is_taken_once_its_agent_is_there() {
    with_app(|cx, main, fx| {
        main.update(cx, |app, window, cx| {
            on_a_host(app, fx);
            let task = Task::new("Fixture", None, 0);
            let id = task.id;
            app.cloud.tasks.personal = vec![task];
            let status = |app: &MuxelApp| app.cloud.tasks.find(id).unwrap().1.status;
            for (answer, then) in [
                (Err(NoWorktree::NoCommit), TaskStatus::Todo),
                (made("one"), TaskStatus::InProgress),
            ] {
                let pane = waiting(app, fx.pid, window, cx);
                app.workspace.task_links.insert(pane.instance.id, id);
                app.open_waiting_pane(pane, answer, window, cx);
                assert_eq!(status(app), then);
            }
        });
    });
}

#[test]
fn a_pane_whose_worktree_is_gone_from_its_host_is_left_to_restart() {
    with_app(|cx, main, fx| {
        let pane = main.update(cx, |app, window, cx| {
            let mut instance = Instance::from_preset(fx.pid, &AgentPreset::shell());
            let (program, run) = if cfg!(windows) {
                ("cmd.exe", "/c")
            } else {
                ("sh", "-c")
            };
            instance.program = Some(program.into());
            instance.args = vec![run.into(), format!("exit {PANE_WORKTREE_GONE_EXIT}")];
            let iid = instance.id;
            app.workspace.add_instance(instance);
            app.workspace.project_mut(fx.pid).unwrap().layout = Some(PaneNode::leaf(iid));
            app.spawn_terminal(iid, window, cx);
            iid
        });
        let deadline = Instant::now() + Duration::from_secs(15);
        while !main.update(cx, |app, _, cx| app.terminals[&pane].read(cx).exited()) {
            assert!(Instant::now() < deadline, "the program didn't end");
            // Its output waits for gpui's clock, too.
            cx.executor().advance_clock(Duration::from_millis(10));
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        main.update(cx, |app, window, cx| {
            // Without a worktree on a host, that code is the program's own.
            app.tick(window, cx);
            assert!(app.terminals.contains_key(&pane));

            on_a_host(app, fx);
            app.remote_branch_poll_inflight = true;
            app.last_status.clear();
            let instance = app.workspace.instance_mut(pane).unwrap();
            instance.activity = Default::default();
            instance.use_tmux = true;
            instance.tmux_session = Some("fixture".into());
            instance.worktree_path = Some("/home/fixture/gone".into());
            // As when the connection dropped, and it is tried again and again.
            app.terminal_launches.remove(&pane);
            app.reconnecting.insert(pane, 1);
            app.tick(window, cx);
            assert!(!app.terminals.contains_key(&pane), "it takes what is typed");
            assert!(!app.terminal_launching.contains_key(&pane));
            assert!(!app.reconnecting.contains_key(&pane));
            assert!(app.failed_launches[&pane].contains("/home/fixture/gone"));
            let activity = &app.workspace.instance(pane).unwrap().activity;
            assert!(activity.completed_at.is_none(), "it says that it's done");
        });
    });
}

#[test]
fn a_pane_doesnt_open_after_its_project_was_closed_or_moved() {
    let changes: [fn(&mut MuxelApp, Uuid); 4] = [
        |app, pid| {
            let project = app.workspace.project_mut(pid).unwrap();
            project.remote.as_mut().unwrap().remote_root = "/srv/other".into();
        },
        |app, _| app.remotes.last_mut().unwrap().hostname = "localhost".into(),
        |app, _| app.remotes.last_mut().unwrap().jump_host = Some("other".into()),
        |app, pid| app.workspace.projects.retain(|project| project.id != pid),
    ];
    with_app(|cx, main, fx| {
        main.update(cx, |app, window, cx| {
            on_a_host(app, fx);
            for (name, change) in ["one", "two", "three", "four"].into_iter().zip(changes) {
                let pane = waiting(app, fx.pid, window, cx);
                change(app, fx.pid);
                app.open_waiting_pane(pane, made(name), window, cx);
                assert!(app.workspace.instances.is_empty(), "{name}");
                assert!(app.workspace.worktrees.is_empty(), "{name}");
                // Nobody else knows of it.
                let said = app.notifications.last().map(|event| event.subtitle.clone());
                let said = said.unwrap_or_default();
                assert!(said.contains(&format!("/home/fixture/{name}")), "{said}");
            }
        });
    });
}
