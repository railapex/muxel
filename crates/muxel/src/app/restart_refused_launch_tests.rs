use super::{UpdateState, popout_lifecycle_tests::with_app};
use crate::update::RelaunchPlan;
use muxel_core::{Instance, PaneNode, Project};
use std::time::{Duration, Instant};
use uuid::Uuid;

#[test]
fn restart_failure_retries_a_refused_restore_wave_launch() {
    with_app(|cx, window| {
        let (release, cleanup) = async_channel::bounded::<()>(1);
        let pane = window
            .update(cx, |app, _, cx| {
                app._status_timer = gpui::Task::ready(());
                app._update_timer = gpui::Task::ready(());
                app.show_terms = false;
                app.show_workspace_selector = false;
                app.current_workspace = Some(Uuid::new_v4());
                app.use_tmux = false;
                let root = muxel_store::data_dir().unwrap().join("restore fixture");
                std::fs::create_dir_all(&root).unwrap();
                let pid = app
                    .workspace
                    .add_project(Project::new("Restore fixture", root.clone()));
                app.workspace.active_project = Some(pid);
                let mut shell = Instance::shell(pid);
                shell.program = Some("cmd.exe".into());
                shell.args = ["/D", "/Q", "/K"].map(String::from).to_vec();
                let pane = shell.id;
                app.workspace.add_instance(shell);
                app.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(pane));
                app.close_tmux_kills
                    .push(cx.background_executor().spawn(async move {
                        cleanup.recv().await.unwrap();
                    }));
                app.update_state = UpdateState::Ready {
                    plan: RelaunchPlan::Executable(root.join("missing replacement.exe")),
                    error: None,
                };
                app.begin_pending_restart(cx);
                pane
            })
            .unwrap();
        cx.run_until_parked();
        window
            .update(cx, |app, window, cx| {
                assert!(app.restart_preparing);
                // This is the step used for every terminal in a deferred
                // restore wave. Only its admission is refused.
                assert!(app.prepare_terminal_spawn(pane, window, cx).is_none());
                assert!(!app.terminal_launching.contains_key(&pane));
            })
            .unwrap();
        release.send_blocking(()).unwrap();

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            cx.executor().advance_clock(Duration::from_millis(40));
            cx.run_until_parked();
            if window
                .read_with(cx, |app, _| app.terminals.contains_key(&pane))
                .unwrap()
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the refused restore did not retry"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            window
                .read_with(cx, |app, _| {
                    matches!(app.update_state, UpdateState::Ready { error: Some(_), .. })
                        && !app.confirm_quit
                })
                .unwrap()
        );
    });
}
