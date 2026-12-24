use super::popout_lifecycle_tests::{with_app_drawing, with_visual_app};
use super::{
    ConfirmAction, MuxelApp, Quit, WorkspaceMeta, pending_input::PendingKind, register_actions,
};
use crate::test_support::show_output;
use gpui::{AppContext as _, Context, Entity, VisualTestContext};
use muxel_core::autopilot::{AutoAction, AutoContinue, PaneActivity, STABLE_TICKS_REQUIRED};
use muxel_core::{Instance, PaneNode, Project};
use muxel_terminal::{
    AgentStatus, CommandSpec, TerminalLaunch, TerminalSession, TerminalView, TmuxInputRoute,
};
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

#[test]
fn empty_quit_dialog_keeps_its_heading_and_description() {
    with_app_drawing(true, |cx, window| {
        cx.update(register_actions);
        window
            .update(cx, |app, _, _| {
                app.show_terms = false;
                app.show_workspace_selector = false;
            })
            .unwrap();
        cx.dispatch_action(window.into(), Quit);
        let mut visual = VisualTestContext::from_window(window.into(), &*cx);
        visual.update(|window, cx| {
            let _ = window.draw(cx);
        });
        assert!(visual.debug_bounds("Quit muxel?").is_some());
        assert!(
            visual
                .debug_bounds("Running terminals will be closed.")
                .is_some()
        );
        assert!(visual.debug_bounds("quit-pending-input").is_none());
    });
}

#[test]
fn tray_quit_exits_when_quiet_and_cannot_confirm_a_pending_input_dialog() {
    with_app_drawing(false, |cx, window| {
        window
            .update(cx, |app, window, cx| {
                app.handle_tray_action(muxel_tray::TrayAction::Quit, window, cx);
                assert!(app.confirm_quit);
                assert!(!app.show_quit_confirm);
            })
            .unwrap();
    });
    with_app_drawing(false, |cx, window| {
        window
            .update(cx, |app, window, cx| {
                app.show_terms = false;
                app.show_workspace_selector = false;
                let input = app
                    .pending_inputs
                    .begin(PendingKind::Dictation, None)
                    .unwrap();
                for _ in 0..2 {
                    app.handle_tray_action(muxel_tray::TrayAction::Quit, window, cx);
                    assert!(app.show_quit_confirm);
                    assert!(!app.confirm_quit);
                    assert!(!input.interrupted());
                }
            })
            .unwrap();
    });
}

/// The X that Windows and macOS draw, and Alt+F4, ask the window to close.
/// With no workspace open and nothing running, both screens quit at once.
#[test]
fn closing_the_window_on_the_terms_or_the_workspace_picker_quits() {
    for terms in [true, false] {
        with_app_drawing(false, |cx, window| {
            window
                .update(cx, |app, _, _| {
                    app.show_terms = terms;
                    app.show_workspace_selector = true;
                    assert!(!app.minimize_to_tray_active());
                })
                .unwrap();
            let gone = VisualTestContext::from_window(window.into(), cx).simulate_close();
            assert!(!gone, "muxel ends the app itself");
            window
                .read_with(cx, |app, _| {
                    assert!(app.confirm_quit, "nothing happened, on the terms: {terms}");
                    assert!(!app.show_quit_confirm, "it asked where nothing shows it");
                })
                .unwrap();
        });
    }
}

/// The tray asks only about input it would interrupt, and the workspace picker
/// must not hide that question.
#[test]
fn tray_quit_over_the_workspace_picker_shows_its_question() {
    with_visual_app(|app, cx| {
        let _input = app.update(cx, |app, cx| {
            app.show_terms = false;
            app.current_workspace = Some(Uuid::new_v4());
            app.open_workspace_selector(cx);
            app.pending_inputs
                .begin(PendingKind::Dictation, None)
                .unwrap()
        });
        cx.update(|window, cx| {
            app.update(cx, |app, cx| {
                app.handle_tray_action(muxel_tray::TrayAction::Quit, window, cx);
                assert!(!app.confirm_quit);
            });
        });
        assert!(shows_the_question(cx));
    });
}

/// Open workspace `id` past the first-run screens, with a pane running in it.
fn run_a_pane(app: &Entity<MuxelApp>, id: Uuid, cx: &mut VisualTestContext) -> Uuid {
    cx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.show_terms = false;
            app.show_workspace_selector = false;
            app.current_workspace = Some(id);
            let project = app
                .workspace
                .add_project(Project::new("running", std::env::temp_dir()));
            app.workspace.active_project = Some(project);
            let mut instance = Instance::shell(project);
            instance.program = Some("cmd.exe".into());
            instance.args = ["/D", "/Q", "/C", "more"].map(String::from).to_vec();
            let pane = instance.id;
            let spec = CommandSpec::program("cmd.exe", instance.args.clone());
            let launch = TerminalLaunch::spawn(spec, (80, 24)).unwrap();
            let view = cx.new(|cx| TerminalView::new(launch, pane, Instant::now(), window, cx));
            app.workspace.add_instance(instance);
            app.workspace.project_mut(project).unwrap().layout = Some(PaneNode::leaf(pane));
            app.terminals.insert(pane, view);
            pane
        })
    })
}

/// Draw the window, and say whether it shows the Quit question.
fn shows_the_question(cx: &mut VisualTestContext) -> bool {
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.debug_bounds("Quit muxel?").is_some()
}

/// The workspace picker also opens over a running workspace, and a launch
/// straight into one can leave the terms in front of it. Quitting from either
/// stops every pane, so it asks first, where the question can be seen.
#[test]
fn quitting_from_the_picker_or_the_terms_over_a_running_workspace_asks_first() {
    with_visual_app(|app, cx| {
        let pane = run_a_pane(&app, Uuid::new_v4(), cx);
        for (terms, close_window) in [(false, true), (false, false), (true, true), (true, false)] {
            let from = format!("terms: {terms}, the window's X: {close_window}");
            app.update(cx, |app, cx| {
                app.show_terms = terms;
                if !terms {
                    app.open_workspace_selector(cx);
                }
            });
            assert!(!shows_the_question(cx), "{from}");
            // The X only ever asks, however often it is used.
            for _ in 0..if close_window { 2 } else { 1 } {
                if close_window {
                    assert!(!cx.simulate_close(), "{from}");
                } else {
                    app.update(cx, |app, cx| app.request_quit(cx));
                }
                let shown = shows_the_question(cx);
                app.read_with(cx, |app, _| {
                    assert!(!app.confirm_quit, "it quit without asking, {from}");
                    assert!(app.terminals.contains_key(&pane), "{from}");
                });
                assert!(shown, "the question isn't on screen, {from}");
            }
            app.update(cx, |app, cx| {
                app.cancel_quit_dialog();
                assert_eq!(app.show_terms, terms, "asking doesn't accept the terms");
                app.show_terms = false;
                cx.notify();
            });
        }
    });
}

/// Deleting the open workspace in the picker leaves its panes running, with no
/// workspace to go back to. The picker shows the question itself then.
#[test]
fn closing_the_picker_after_deleting_the_open_workspace_asks_first() {
    with_visual_app(|app, cx| {
        let id = Uuid::new_v4();
        let pane = run_a_pane(&app, id, cx);
        app.update(cx, |app, cx| {
            let ids = [id, Uuid::new_v4()];
            app.update_workspaces_index(|index| {
                let name = String::from("fixture");
                let entries = ids.map(|id| WorkspaceMeta {
                    id,
                    name: name.clone(),
                });
                index.workspaces.extend(entries);
            });
            app.open_workspace_selector(cx);
            app.delete_workspace(id, cx);
            assert!(app.current_workspace.is_none(), "the fixture deletes it");
        });
        assert!(!cx.simulate_close());
        let shown = shows_the_question(cx);
        app.read_with(cx, |app, _| {
            assert!(!app.confirm_quit, "it quit without asking");
            assert!(app.terminals.contains_key(&pane));
            assert!(app.show_workspace_selector, "there is nothing behind it");
        });
        assert!(shown, "the question isn't on screen");
    });
}

/// A confirm and the list of closing terminals draw above the Quit question,
/// and a window that isn't active may not be on screen. Asking twice used to
/// answer it unseen there.
#[test]
fn quitting_twice_never_answers_a_covered_question() {
    with_visual_app(|app, cx| {
        run_a_pane(&app, Uuid::new_v4(), cx);
        let cover = |app: &mut MuxelApp, cx: &mut Context<MuxelApp>| {
            let action = ConfirmAction::DeleteWorkspace(Uuid::new_v4());
            app.request_confirm("Delete workspace?", "", "Delete", action, cx);
            app.show_close_list = true;
        };
        for _ in 0..2 {
            app.update(cx, |app, cx| {
                cover(app, cx);
                app.request_quit(cx);
                assert!(!app.confirm_quit, "it answered a covered question");
                assert!(app.confirm.is_none() && !app.show_close_list);
            });
            assert!(shows_the_question(cx));
        }
        // As when muxel is minimized and Quit comes from the macOS app menu.
        cx.deactivate_window();
        app.update(cx, |app, cx| app.request_quit(cx));
        assert!(
            !app.read_with(cx, |app, _| app.confirm_quit),
            "it answered a question in a window that isn't active"
        );
        app.update(cx, |app, cx| app.request_quit(cx));
        assert!(
            app.read_with(cx, |app, _| app.confirm_quit),
            "seen, asked again"
        );
    });
}

/// Arm Auto on a fresh idle pane showing pending todos, so its next tick
/// continues. Returns its session.
fn armed_auto_pane(
    cx: &mut gpui::TestAppContext,
    window: gpui::WindowHandle<super::MuxelApp>,
) -> Arc<TerminalSession> {
    armed_auto_pane_in(cx, window, false)
}

/// [`armed_auto_pane`], as a client of tmux or not.
fn armed_auto_pane_in(
    cx: &mut gpui::TestAppContext,
    window: gpui::WindowHandle<super::MuxelApp>,
    tmux: bool,
) -> Arc<TerminalSession> {
    let (pane, view, session) = window
        .update(cx, |app, window, cx| {
            app._status_timer = gpui::Task::ready(());
            let pane = Uuid::new_v4();
            // It shows none of its input, which the pane would have to catch up with.
            let line = "echo ready& ping -n 600 127.0.0.1 >nul";
            let spec = CommandSpec::program(
                "cmd.exe",
                ["/D", "/Q", "/C", line].map(String::from).to_vec(),
            )
            .with_status_program(Some("claude".into()));
            let spec = if tmux {
                let route = |_: &[String], _: Option<&[u8]>| Err(std::io::Error::other("no tmux"));
                spec.with_tmux_input(TmuxInputRoute::new("muxel_fixture", true, route))
            } else {
                spec
            };
            let launch = TerminalLaunch::spawn(spec, (80, 24)).unwrap();
            let view = cx.new(|cx| TerminalView::new(launch, pane, Instant::now(), window, cx));
            let session = view.read(cx).session().clone();
            app.terminals.insert(pane, view.clone());
            (pane, view, session)
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !view.read_with(cx, |view, _| view.visible_text().contains("ready")) {
        assert!(Instant::now() < deadline, "the program never started");
        std::thread::sleep(Duration::from_millis(20));
        show_output(cx, &session);
    }
    session
        .process_probe_output(b"\x1b]7501;state=idle\x07\x1b[2J\x1b[H3 pending, 1 completed\r\n");
    // Reconcile the injected report with the view before running Auto.
    session.clear_bell();
    cx.run_until_parked();
    window
        .update(cx, |app, _, cx| {
            let view = view.read(cx);
            assert!(matches!(
                view.status(),
                AgentStatus::Idle | AgentStatus::Done
            ));
            let screen = view.visible_text();
            assert!(screen.contains("3 pending, 1 completed"));
            let mut auto = AutoContinue::default();
            auto.enable();
            for _ in 0..16 {
                if auto.clone().step(PaneActivity::Paused, &screen) != AutoAction::None {
                    break;
                }
                auto.step(PaneActivity::Paused, &screen);
            }
            assert_eq!(
                auto.clone().step(PaneActivity::Paused, &screen),
                AutoAction::Continue
            );
            app.auto.insert(pane, auto);
        })
        .unwrap();
    session
}

#[test]
fn auto_continue_presses_enter_only_after_the_submit_delay() {
    with_app_drawing(false, |cx, window| {
        let session = armed_auto_pane(cx, window);
        let before = session.input_rev();
        window
            .update(cx, |app, _, cx| app.tick_auto_continue(cx))
            .unwrap();
        let typed = session.input_rev();
        assert_ne!(typed, before, "the message was not typed");
        assert!(
            !session.has_submitted_turn(),
            "Enter went with the text in one write"
        );
        cx.executor()
            .advance_clock(Duration::from_millis(super::control_api::SUBMIT_DELAY_MS));
        show_output(cx, &session);
        assert_ne!(session.input_rev(), typed, "Enter was never pressed");
        assert!(session.has_submitted_turn());
    });
}

#[test]
fn auto_continue_withholds_enter_when_the_user_types_first() {
    with_app_drawing(false, |cx, window| {
        let session = armed_auto_pane(cx, window);
        window
            .update(cx, |app, _, cx| app.tick_auto_continue(cx))
            .unwrap();
        session.write_input(b"x");
        let typed = session.input_rev();
        cx.executor()
            .advance_clock(Duration::from_millis(super::control_api::SUBMIT_DELAY_MS));
        show_output(cx, &session);
        assert_eq!(
            session.input_rev(),
            typed,
            "Enter went over the user's typing"
        );
        assert!(!session.has_submitted_turn());
    });
}

/// The Enter would pick an answer.
#[test]
fn auto_continue_withholds_enter_when_the_agent_asks_something() {
    with_app_drawing(false, |cx, window| {
        let session = armed_auto_pane(cx, window);
        window
            .update(cx, |app, _, cx| app.tick_auto_continue(cx))
            .unwrap();
        assert_eq!(session.typed(), (1, true), "the message was not typed");
        session.process_probe_output(b"\x1b]7501;state=blocked:kind=question\x07");
        session.clear_bell();
        cx.run_until_parked();
        window
            .update(cx, |app, _, cx| {
                let view = app.terminals.values().next().unwrap().read(cx);
                assert_eq!(view.status(), AgentStatus::Blocked);
            })
            .unwrap();
        cx.executor()
            .advance_clock(Duration::from_millis(super::control_api::SUBMIT_DELAY_MS));
        show_output(cx, &session);
        assert_eq!(session.typed(), (1, true), "Enter answered the question");
        assert!(!session.has_submitted_turn());
    });
}

/// Its last screen can still show unfinished tasks.
#[test]
fn auto_continue_leaves_a_pane_alone_whose_program_has_exited() {
    with_app_drawing(false, |cx, window| {
        let session = armed_auto_pane(cx, window);
        let view = window
            .read_with(cx, |app, _| app.terminals.values().next().unwrap().clone())
            .unwrap();
        session.kill();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !view.read_with(cx, |view, _| view.exited()) {
            assert!(Instant::now() < deadline, "the pane didn't see the exit");
            cx.executor().advance_clock(Duration::from_millis(10));
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        session.process_probe_output(b"\x1b[2J\x1b[H3 pending, 1 completed\r\n");
        assert_eq!(run_auto(cx, window, &session), (0, false));
    });
}

/// Its text would stay in the prompt, and it would wait for that. In tmux the click
/// may have moved the focus to another split, which would get the Enter.
#[test]
fn a_click_withholds_auto_continues_enter_only_in_tmux() {
    for tmux in [false, true] {
        with_app_drawing(false, |cx, window| {
            let session = armed_auto_pane_in(cx, window, tmux);
            session.process_probe_output(b"\x1b[?1000h\x1b[?1006h");
            window
                .update(cx, |app, _, cx| app.tick_auto_continue(cx))
                .unwrap();
            assert_eq!(session.typed(), (1, true));
            session.report_mouse_button(0, 0, 0, true, false, false, false);
            session.report_mouse_button(0, 0, 0, false, false, false, false);
            cx.executor()
                .advance_clock(Duration::from_millis(super::control_api::SUBMIT_DELAY_MS));
            show_output(cx, &session);
            assert_eq!(session.has_submitted_turn(), !tmux, "tmux: {tmux}");
        });
    }
}

/// Draw Claude's prompt with `text` in it, and the cursor `column` characters in.
fn draw_prompt(session: &TerminalSession, text: &str, column: usize) {
    let rule = format!("\x1b[90m{}\x1b[39m", "─".repeat(20));
    draw_prompt_between(session, &rule, text, column);
}

fn draw_prompt_between(session: &TerminalSession, rule: &str, text: &str, column: usize) {
    let column = 3 + column;
    let prompt =
        format!("\x1b[?2004h\x1b[?25h\x1b[3;1H{rule}\r\n❯ {text}\x1b[K\r\n{rule}\x1b[4;{column}H");
    session.process_probe_output(prompt.as_bytes());
}

/// Run Auto for three minutes, or until it types. How often it tells that it waits,
/// and whether it typed.
fn run_auto(
    cx: &mut gpui::TestAppContext,
    window: gpui::WindowHandle<super::MuxelApp>,
    session: &TerminalSession,
) -> (usize, bool) {
    let before = session.typed();
    window
        .update(cx, |app, _, _| app.notifications.clear())
        .unwrap();
    for _ in 0..180 {
        show_output(cx, session);
        window
            .update(cx, |app, _, cx| app.tick_auto_continue(cx))
            .unwrap();
        if session.typed() != before {
            break;
        }
    }
    window
        .read_with(cx, |app, _| {
            let titles = app.notifications.iter().map(|n| &n.title);
            let told = titles.filter(|title| title.contains("Auto-continue is waiting"));
            (told.count(), session.typed() != before)
        })
        .unwrap()
}

/// Its own text and Enter would send that.
#[test]
fn auto_continue_waits_for_a_persons_draft() {
    with_app_drawing(false, |cx, window| {
        let session = armed_auto_pane(cx, window);
        // muxel finds no prompt here, so it goes by what was typed.
        session.write_input(b"half a prompt");
        assert_eq!(run_auto(cx, window, &session), (1, false));
        // It does now, and it's the same wait.
        draw_prompt(&session, "half a prompt", 13);
        assert_eq!(run_auto(cx, window, &session), (0, false));
        // They've gone back to its start, where the cursor of an empty prompt is, too.
        draw_prompt(&session, "half a prompt", 0);
        assert_eq!(run_auto(cx, window, &session), (0, false));
        // They've deleted it. This is a suggestion of Claude's.
        draw_prompt(&session, "\x1b[2mfix the tests\x1b[22m", 0);
        assert_eq!(run_auto(cx, window, &session), (0, true));
    });
    with_app_drawing(false, |cx, window| {
        let session = armed_auto_pane(cx, window);
        draw_prompt(&session, "from another tmux client", 24);
        assert_eq!(run_auto(cx, window, &session), (1, false));
    });
    with_app_drawing(false, |cx, window| {
        let session = armed_auto_pane(cx, window);
        // Up brings an earlier one back, so none of its text was typed.
        session.write_input(b"\x1b[A");
        draw_prompt(&session, "an earlier prompt", 0);
        assert_eq!(run_auto(cx, window, &session), (1, false));
    });
    with_app_drawing(false, |cx, window| {
        let session = armed_auto_pane(cx, window);
        // Claude without colours. This can be a suggestion as well, and nothing was typed.
        draw_prompt_between(&session, &"─".repeat(20), "fix the tests", 0);
        assert_eq!(run_auto(cx, window, &session), (0, true));
    });
}

/// The agent may not have drawn it yet.
#[test]
fn a_key_right_before_the_tick_holds_auto_continue() {
    with_app_drawing(false, |cx, window| {
        let session = armed_auto_pane(cx, window);
        draw_prompt(&session, "", 0);
        window
            .update(cx, |app, _, cx| {
                for _ in 0..STABLE_TICKS_REQUIRED {
                    app.tick_auto_continue(cx);
                }
                session.write_input(b"h");
                app.tick_auto_continue(cx);
            })
            .unwrap();
        assert_eq!(session.typed().0, 1);
        // It has left nothing there.
        assert_eq!(run_auto(cx, window, &session), (0, true));
    });
}

#[test]
fn auto_continue_cannot_type_after_departure_starts() {
    with_app_drawing(false, |cx, window| {
        let session = armed_auto_pane(cx, window);
        window
            .update(cx, |app, _, cx| {
                app.interrupt_pending_input(cx);
                let before = session.input_rev();
                app.tick_auto_continue(cx);
                assert_eq!(session.input_rev(), before);
                assert!(!session.has_submitted_turn());
            })
            .unwrap();
    });
}

#[test]
fn auto_continue_withholds_enter_once_departure_starts() {
    with_app_drawing(false, |cx, window| {
        let session = armed_auto_pane(cx, window);
        let typed = window
            .update(cx, |app, _, cx| {
                app.tick_auto_continue(cx);
                app.interrupt_pending_input(cx);
                session.input_rev()
            })
            .unwrap();
        cx.executor()
            .advance_clock(Duration::from_millis(super::control_api::SUBMIT_DELAY_MS));
        show_output(cx, &session);
        assert_eq!(session.input_rev(), typed, "Quit let Enter through");
        assert!(!session.has_submitted_turn());
    });
}

#[test]
fn quit_lists_startup_prompt_and_stops_it_before_typing() {
    with_app_drawing(true, |cx, window| {
        const STARTUP_DELAY: u32 = 4_000;
        cx.update(register_actions);
        let session = window
            .update(cx, |app, window, cx| {
                app._status_timer = gpui::Task::ready(());
                app._update_timer = gpui::Task::ready(());
                app.show_terms = false;
                app.show_workspace_selector = false;
                app.current_workspace = Some(Uuid::new_v4());
                window.activate_window();
                let root = muxel_store::data_dir().unwrap().join("quit-startup");
                std::fs::create_dir_all(&root).unwrap();
                let project = app.workspace.add_project(Project::new("startup", root));
                app.workspace.active_project = Some(project);
                let mut instance = Instance::shell(project);
                instance.custom_name = Some("Startup fixture".into());
                let pane = instance.id;
                app.workspace.add_instance(instance);
                app.workspace.project_mut(project).unwrap().layout = Some(PaneNode::leaf(pane));
                let spec =
                    CommandSpec::program("cmd.exe", ["/D", "/Q", "/K"].map(String::from).to_vec())
                        .with_startup_input("echo startup")
                        .with_startup_delay(STARTUP_DELAY)
                        .with_submit(true);
                let launch = TerminalLaunch::spawn(spec, (80, 24)).unwrap();
                let view = cx.new(|cx| TerminalView::new(launch, pane, Instant::now(), window, cx));
                let session = view.read(cx).session().clone();
                app.terminals.insert(pane, view);
                session
            })
            .unwrap();
        let before = session.input_rev();
        // Arm the configured delay without waiting for native PTY output.
        session.process_probe_output(b"fixture ready\r\n");
        cx.run_until_parked();
        cx.dispatch_action(window.into(), Quit);
        let mut visual = VisualTestContext::from_window(window.into(), &*cx);
        visual.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let listed = visual
            .debug_bounds("Startup prompt: Startup fixture")
            .is_some();
        cx.dispatch_action(window.into(), Quit);
        assert!(window.read_with(cx, |app, _| app.confirm_quit).unwrap());
        cx.executor()
            .advance_clock(Duration::from_millis(u64::from(STARTUP_DELAY) + 1_000));
        cx.run_until_parked();
        assert_eq!(
            session.input_rev(),
            before,
            "Quit let startup input through"
        );
        assert!(listed, "Quit did not list the startup prompt and its pane");
    });
}
