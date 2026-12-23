//! A window with nothing new to show draws nothing, and what a clock or a silent
//! change moves in it is still drawn. No test advances the wall clock, so the
//! times here are a few seconds short of reading differently.

use super::diff_refresh_tests::{Fixture, Main, secondary_window, with_app};
use super::hotbar::MainView;
use super::{ImportState, LaunchTicket, MuxelApp, NotifKind};
use gpui::TestAppContext;
use muxel_core::import::{ImportCandidate, ImportSource};
use muxel_core::reminders::Reminder;
use muxel_core::workflow::run::{RunRecord, SkipReason, SkipRecord, WorkflowRunFile};
use muxel_core::workflow::{Trigger, Workflow};
use muxel_core::{
    AgentActivity, AgentActivityState, AgentPreset, Instance, PaneNode, Project,
    TerminalLaunchReason,
};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// The main window's frames so far.
fn frames() -> usize {
    super::MAIN_TEST_RENDERS.with(|count| count.get())
}

/// What the app does once a second. The fixture stops its timer.
fn second(cx: &mut TestAppContext, main: &Main) {
    cx.executor().advance_clock(Duration::from_secs(1));
    main.update(cx, |app, window, cx| {
        app.tick(window, cx);
        app.observe_workflows(window, cx);
        app.tick_libraries(cx);
        app.tick_task_links(cx);
    });
    cx.run_until_parked();
}

/// Let the app find out what it reads in the background, until a second passes
/// with no frame.
fn settle(cx: &mut TestAppContext, main: &Main) {
    for _ in 0..20 {
        let before = frames();
        second(cx, main);
        if frames() == before {
            return;
        }
    }
    panic!("the window is redrawn every second with nothing new to show");
}

/// Change something and draw it.
fn draw(cx: &mut TestAppContext, main: &Main, change: impl FnOnce(&mut MuxelApp)) {
    main.update(cx, |app, _, cx| {
        change(app);
        cx.notify();
    });
    cx.run_until_parked();
}

/// `arrange` a time that reads differently in the seconds it's given, and check
/// that the window goes quiet and is then redrawn by it.
fn assert_moves(
    cx: &mut TestAppContext,
    main: &Main,
    what: &str,
    mut arrange: impl FnMut(&mut MuxelApp, i64),
) {
    for wait in [3, 6, 12] {
        let arranged = Instant::now();
        draw(cx, main, |app| arrange(app, wait));
        settle(cx, main);
        // Quiet, with a second to spare: the next frame can only be the time's.
        if arranged.elapsed() < Duration::from_secs(wait as u64 - 1) {
            return assert_redrawn(cx, main, what);
        }
    }
    panic!("the machine is too slow to tell");
}

/// `what` changes in a moment, or has just changed with no frame asked for.
fn assert_redrawn(cx: &mut TestAppContext, main: &Main, what: &str) {
    let before = frames();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let last = Instant::now() >= deadline;
        second(cx, main);
        if frames() > before {
            return;
        }
        assert!(
            !last,
            "{what} changed and the window still shows the old one"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn unix_now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// An agent in a project that isn't open, so nothing runs in it. Its row is in
/// the sidebar.
fn agent_at_rest(app: &mut MuxelApp, fx: &Fixture, activity: AgentActivity) -> Uuid {
    let mut project = Project::new("other", fx.b.path().to_path_buf());
    let mut agent = Instance::from_preset(project.id, &AgentPreset::opencode());
    agent.activity = activity;
    let iid = agent.id;
    project.layout = Some(PaneNode::leaf(iid));
    app.workspace.add_project(project);
    app.workspace.add_instance(agent);
    iid
}

/// Finished `secs` seconds ago, and seen since.
fn finished(secs: i64) -> AgentActivity {
    let at = (unix_now() - secs) * 1000;
    AgentActivity {
        completed_at: Some(at),
        last_attended_at: Some(at),
        last_state: Some(AgentActivityState::Done),
        ..Default::default()
    }
}

const FIVE_MINUTES: i64 = 5 * 60;

#[test]
fn an_agent_rows_age_moves_with_no_terminal_running() {
    with_app(|cx, main, fx| {
        let mut agent = None;
        assert_moves(cx, main, "how long ago the agent finished", |app, wait| {
            let activity = finished(FIVE_MINUTES - wait);
            let iid = *agent.get_or_insert_with(|| agent_at_rest(app, fx, activity.clone()));
            app.workspace.instance_mut(iid).unwrap().activity = activity;
        });
    });
}

/// The main window hides its sidebar. The other window's frame is the one that
/// goes out of date.
#[test]
fn an_agent_rows_age_moves_in_a_project_window() {
    with_app(|cx, main, fx| {
        let mut agent = None;
        draw(cx, main, |app| {
            agent = Some(agent_at_rest(app, fx, finished(2 * 3600)));
            app.sidebar_collapsed = true;
            app.secondary_sidebar_shown.insert(fx.pid);
        });
        secondary_window(cx, main, fx.pid);
        assert_moves(
            cx,
            main,
            "the row's age in the project window",
            |app, wait| {
                let agent = app.workspace.instance_mut(agent.unwrap()).unwrap();
                agent.activity = finished(FIVE_MINUTES - wait);
            },
        );
    });
}

#[test]
fn a_finish_that_has_been_read_is_drawn_as_read() {
    with_app(|cx, main, fx| {
        let mut agent = None;
        draw(cx, main, |app| {
            let mut unread = finished(2 * 3600);
            unread.last_attended_at = None;
            agent = Some(agent_at_rest(app, fx, unread));
        });
        settle(cx, main);
        main.update(cx, |app, _, _| {
            let agent = app.workspace.instance_mut(agent.unwrap()).unwrap();
            agent.activity.attend(unix_now() * 1000);
        });
        assert_redrawn(cx, main, "the finish");
    });
}

#[test]
fn a_row_stops_saying_loading_when_its_launch_is_given_up() {
    with_app(|cx, main, fx| {
        let mut agent = None;
        draw(cx, main, |app| {
            let iid = agent_at_rest(app, fx, AgentActivity::default());
            app.terminal_launching.insert(
                iid,
                LaunchTicket {
                    token: 1,
                    reason: TerminalLaunchReason::Restore,
                    since: Instant::now(),
                    startup: None,
                    pending_startup: None,
                    suppress_startup: false,
                },
            );
            agent = Some(iid);
        });
        settle(cx, main);
        main.update(cx, |app, _, _| {
            app.terminal_launching.remove(&agent.unwrap());
        });
        assert_redrawn(cx, main, "the loading row");
    });
}

#[test]
fn a_feed_entry_added_without_a_redraw_is_drawn_by_the_next_second() {
    with_app(|cx, main, _| {
        settle(cx, main);
        main.update(cx, |app, _, _| {
            app.add_event(NotifKind::Error, "Worktree kept", "It holds a commit.");
        });
        assert_redrawn(cx, main, "the feed");
        settle(cx, main);
        // An entry that follows something unfolding keeps its place in the feed.
        main.update(cx, |app, _, _| {
            let id = app.notifications.last().unwrap().id;
            app.put_event(id, NotifKind::Success, "Worktree kept", "It was merged.");
        });
        assert_redrawn(cx, main, "the feed's newest entry");
    });
}

#[test]
fn a_reminders_countdown_moves_in_a_quiet_window() {
    with_app(|cx, main, fx| {
        main.update(cx, |app, window, cx| {
            app.workspace.project_mut(fx.pid).unwrap().reminders_enabled = true;
            app.set_main_view(MainView::Reminders, window, cx);
        });
        settle(cx, main);
        assert_moves(cx, main, "how far off the reminder is", |app, wait| {
            let list = app.reminders.lists.get_mut(&fx.pid).expect("a read list");
            assert!(list.loaded);
            // "in 6 min", and "in 5 min" from five minutes before.
            let due = unix_now() + FIVE_MINUTES + wait;
            list.entries = vec![Reminder::new(due, "Stretch", None)];
        });
    });
}

#[test]
fn an_importable_conversations_age_moves_in_a_quiet_window() {
    with_app(|cx, main, fx| {
        assert_moves(cx, main, "the conversation's age", |app, wait| {
            app.import = Some(ImportState {
                project: fx.pid,
                found: Some(vec![ImportCandidate {
                    source: ImportSource::Conversation {
                        session_id: "fixture".into(),
                        modified: unix_now() - FIVE_MINUTES + wait,
                    },
                    program: Some("codex".into()),
                    preset_id: None,
                    preset_name: "Codex".into(),
                    cwd: "/work".into(),
                    in_tree: true,
                    summary: None,
                }]),
                error: None,
            });
        });
    });
}

/// Draw one card in the Workflows view with the runs `arrange` gives it, for a
/// time that reads differently in the seconds it's given.
fn assert_card_moves(what: &str, arrange: impl Fn(&mut MuxelApp, Uuid, &mut WorkflowRunFile, u64)) {
    with_app(|cx, main, fx| {
        let preset = AgentPreset::claude();
        let mut workflow = Workflow::new("Tidy up", fx.pid);
        workflow.prompt = "Tidy up.".into();
        workflow.author.preset_id = Some(preset.id);
        workflow.enabled = true;
        workflow.schedule.trigger = Trigger::EveryHours { hours: 1 };
        let id = workflow.id;
        main.update(cx, |app, window, cx| {
            app.presets = vec![preset];
            app.workflows = vec![workflow];
            app.set_main_view(MainView::Workflows, window, cx);
        });
        settle(cx, main);
        assert_moves(cx, main, what, |app, wait| {
            let mut file = WorkflowRunFile::new(id);
            // Scheduled already, half an hour off. The engine would do it later,
            // which draws a frame.
            file.arm(unix_now() as u64 - 1800);
            arrange(app, id, &mut file, wait as u64);
            // Where the engine reads it, or its next look would replace it.
            let engine = app.workflow_engine.as_mut().expect("an engine");
            engine.store().save_runs(&file).unwrap();
            engine.forget_file(id);
            app.workflows_ui.files.insert(id, file);
        });
    });
}

fn run_finished_at(finished_at: u64) -> RunRecord {
    serde_json::from_value(serde_json::json!({
        "id": Uuid::new_v4(),
        "finished_at": finished_at,
        "outcome": "passed",
        "summary": "Nothing to tidy.",
    }))
    .unwrap()
}

/// Five minutes ago, in `wait` seconds.
fn nearly_five_minutes_ago(wait: u64) -> u64 {
    unix_now() as u64 - 5 * 60 + wait
}

#[test]
fn a_finished_runs_age_moves_in_a_quiet_window() {
    assert_card_moves("the last run's age", |_, _, file, wait| {
        file.push_record(run_finished_at(nearly_five_minutes_ago(wait)));
    });
}

#[test]
fn an_older_runs_age_moves_in_the_opened_history() {
    assert_card_moves("an older run's age", |app, id, file, wait| {
        file.push_record(run_finished_at(nearly_five_minutes_ago(wait)));
        // The newest, whose own age stays "just now".
        file.push_record(run_finished_at(unix_now() as u64));
        app.workflows_ui.history_open.insert(id);
    });
}

#[test]
fn a_skipped_runs_age_moves_in_a_quiet_window() {
    assert_card_moves("the skipped run's age", |_, _, file, wait| {
        file.last_skip = Some(SkipRecord {
            at: nearly_five_minutes_ago(wait),
            reason: SkipReason::Paused,
        });
    });
}

#[test]
fn a_next_runs_countdown_moves_in_a_quiet_window() {
    assert_card_moves("the next run", |_, _, file, wait| {
        // Every hour, so due in five minutes and `wait` seconds: "in 6 min",
        // then "in 5 min".
        file.arm(unix_now() as u64 + 5 * 60 + wait - 3600);
    });
}

/// Panes with a real program in them.
#[cfg(windows)]
mod live {
    use super::*;
    use gpui::{AppContext, Entity};
    use muxel_terminal::{AgentStatus, CommandSpec, TerminalLaunch, TerminalSession, TerminalView};
    use std::sync::Arc;

    /// Prints `ready`, then titles its tab with each line it reads.
    const TITLES: &str = "[Console]::Title = 'first'; [Console]::WriteLine('ready'); while ($null -ne ($l = [Console]::ReadLine())) { [Console]::Title = $l }";

    /// Reports each state it reads the way an agent does.
    const REPORTS: &str = "while ($null -ne ($l = [Console]::ReadLine())) { [Console]::Write([char]27 + ']7501;state=' + $l + [char]7) }";

    struct Running {
        view: Entity<TerminalView>,
        session: Arc<TerminalSession>,
    }

    impl Drop for Running {
        fn drop(&mut self) {
            self.session.kill();
        }
    }

    /// Run `spec` in the pane `iid`.
    fn run(cx: &mut TestAppContext, main: &Main, iid: Uuid, spec: CommandSpec) -> Running {
        // A marker that never shows keeps output from reading as Working.
        let spec = spec.with_markers(vec!["never shown".into()], Vec::new());
        main.update(cx, |app, window, cx| {
            let launch = TerminalLaunch::spawn(spec, (80, 24)).expect("spawn the fixture");
            let view = cx.new(|cx| TerminalView::new(launch, iid, Instant::now(), window, cx));
            app.terminals.insert(iid, view.clone());
            cx.notify();
            let session = view.read(cx).session().clone();
            Running { view, session }
        })
    }

    fn powershell(script: &str) -> CommandSpec {
        let program = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32/WindowsPowerShell/v1.0/powershell.exe");
        let args = ["-NoProfile", "-Command", script].map(String::from);
        CommandSpec::program(program.to_string_lossy(), args.into())
    }

    /// Runs until something is typed, and prints nothing.
    fn silent() -> CommandSpec {
        let args = ["/d", "/q", "/c", "more"].map(String::from);
        CommandSpec::program("cmd.exe", args.into())
    }

    fn wait_for(
        cx: &mut TestAppContext,
        pane: &Running,
        what: &str,
        until: impl Fn(&TerminalView) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !pane.view.read_with(cx, |view, _| until(view)) {
            assert!(Instant::now() < deadline, "{what} never came");
            // The PTY reader is a real thread; the drain's timer is gpui's clock.
            cx.executor().advance_clock(Duration::from_millis(300));
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn an_idle_window_with_an_agent_draws_nothing_for_a_minute() {
        with_app(|cx, main, fx| {
            let mut agent = Instance::from_preset(fx.pid, &AgentPreset::opencode());
            // "done · 2h" for the next half hour.
            agent.activity = finished(2 * 3600 + 1800);
            let iid = agent.id;
            draw(cx, main, |app| {
                app.workspace.add_instance(agent);
                let project = app.workspace.project_mut(fx.pid).unwrap();
                project.layout = Some(PaneNode::leaf(iid));
            });
            let pane = run(cx, main, iid, powershell(TITLES));
            wait_for(cx, &pane, "the first line", |view| {
                view.visible_text().contains("ready")
            });
            settle(cx, main);
            let before = frames();
            for _ in 0..60 {
                second(cx, main);
            }
            assert_eq!(
                frames() - before,
                0,
                "frames drawn with nothing new to show"
            );
        });
    }

    /// The first title waits three seconds to be saved. The second must not wait
    /// with it to be shown.
    #[test]
    fn a_second_title_soon_after_the_first_is_drawn() {
        with_app(|cx, main, fx| {
            let mut agent = None;
            draw(cx, main, |app| {
                agent = Some(agent_at_rest(app, fx, AgentActivity::default()));
            });
            let pane = run(cx, main, agent.unwrap(), powershell(TITLES));
            wait_for(cx, &pane, "the first title", |view| {
                view.title().as_deref() == Some("first")
            });
            settle(cx, main);
            main.update(cx, |app, _, _| {
                app.auto_name_save_due = Some(Instant::now() + Duration::from_secs(60));
            });
            pane.session.write_input(b"second\r");
            wait_for(cx, &pane, "the second title", |view| {
                view.title().as_deref() == Some("second")
            });
            assert_redrawn(cx, main, "the tab's title");
        });
    }

    #[test]
    fn a_silent_programs_row_stops_saying_loading_after_a_minute() {
        with_app(|cx, main, fx| {
            let mut agent = None;
            draw(cx, main, |app| {
                agent = Some(agent_at_rest(app, fx, AgentActivity::default()));
            });
            let iid = agent.unwrap();
            let _pane = run(cx, main, iid, silent());
            draw(cx, main, |app| {
                app.terminal_launches.insert(iid, (Instant::now(), false));
            });
            settle(cx, main);
            draw(cx, main, |app| {
                let launched = Instant::now() - Duration::from_secs(57);
                app.terminal_launches.insert(iid, (launched, false));
            });
            assert!(main.update(cx, |app, _, cx| app.terminal_is_loading(iid, cx)));
            assert_redrawn(cx, main, "the loading row");
        });
    }

    /// A turn that starts and finishes between two looks leaves the agent done, as
    /// it was. The new finish hasn't been seen, and its tab says so.
    #[test]
    fn a_second_finish_is_drawn() {
        with_app(|cx, main, fx| {
            let agent = Instance::from_preset(fx.pid, &AgentPreset::codex());
            let iid = agent.id;
            draw(cx, main, |app| {
                app.workspace.add_instance(agent);
                let project = app.workspace.project_mut(fx.pid).unwrap();
                project.layout = Some(PaneNode::leaf(iid));
                // The tab is then the only place that shows it.
                app.sidebar_collapsed = true;
                app.window_active = false;
            });
            let spec = powershell(REPORTS).with_status_program(Some("codex".into()));
            let pane = run(cx, main, iid, spec);
            let mut finishes = 0;
            let mut turn = |cx: &mut TestAppContext| {
                for state in ["working", "done"] {
                    pane.session.write_input(format!("{state}\r").as_bytes());
                    wait_for(cx, &pane, state, |view| {
                        let seen = view.runtime_snapshot();
                        let done = seen.status == AgentStatus::Done;
                        if state == "done" {
                            done && seen.completion_revision > finishes
                        } else {
                            seen.status == AgentStatus::Working
                        }
                    });
                }
                finishes = pane
                    .view
                    .read_with(cx, |view, _| view.runtime_snapshot().completion_revision);
            };
            turn(cx);
            settle(cx, main);
            draw(cx, main, |app| {
                let agent = app.workspace.instance_mut(iid).unwrap();
                agent.activity.attend(unix_now() * 1000 + 1000);
            });
            settle(cx, main);
            turn(cx);
            // What the terminal itself had drawn.
            cx.executor().advance_clock(Duration::from_secs(1));
            cx.run_until_parked();
            assert_redrawn(cx, main, "the finish");
        });
    }
}
