//! Text typed while a dialog shows goes to the dialog's box or nowhere, never to
//! the agent behind it, and the keyboard stays in the box.

use super::hotbar::MainView;
use super::popout_lifecycle_tests::{focused_pane, with_visual_app};
use super::{
    ConfirmAction, GitModalKind, ImportState, MuxelApp, PasswordAction, PlacementMode,
    RemoteRestartCompletion, UpdateState, WorktreeDispose,
};
use gpui::{
    Context, Entity, EntityInputHandler, Focusable as _, KeyDownEvent, KeyUpEvent, Keystroke,
    VisualTestContext, Window,
};
use gpui_component::input::InputEvent;
use muxel_core::{Instance, PaneNode, Project, RemoteHost, RemoteRef, SshAuth};
use muxel_terminal::{TerminalSession, TerminalView};
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

/// A project shown in the main window, past the first-run screens.
fn shown_project(app: &Entity<MuxelApp>, cx: &mut VisualTestContext) -> Uuid {
    cx.update(|window, cx| {
        app.update(cx, |app, _| {
            app.main_window = Some(window.window_handle());
            app.show_terms = false;
            app.show_workspace_selector = false;
            app.current_workspace = Some(Uuid::new_v4());
            app.use_tmux = false;
            app.use_worktree = false;
            let project = add_project(app, "shown");
            app.workspace.active_project = Some(project);
            project
        })
    })
}

fn add_project(app: &mut MuxelApp, name: &str) -> Uuid {
    let root = muxel_store::data_dir().unwrap().join(name);
    std::fs::create_dir_all(&root).unwrap();
    app.workspace.add_project(Project::new(name, root))
}

/// A project on a host whose password isn't saved, with one pane that has not
/// started. Nothing connects: the password is asked for first.
fn add_password_project(app: &mut MuxelApp) -> Uuid {
    app.remote_branch_poll_inflight = true;
    let mut host = RemoteHost::new("build box", "unused.invalid");
    host.auth = SshAuth::Password;
    let project = add_project(app, "remote");
    let pane = Instance::shell(project);
    let remote = app.workspace.project_mut(project).unwrap();
    remote.layout = Some(PaneNode::leaf(pane.id));
    remote.remote = Some(RemoteRef {
        host_id: host.id,
        remote_root: "/srv".into(),
    });
    app.workspace.add_instance(pane);
    app.remotes.push(host);
    project
}

fn agent_in(
    app: &Entity<MuxelApp>,
    project: Uuid,
    cx: &mut VisualTestContext,
) -> (Uuid, Entity<TerminalView>) {
    let agent = cx.update(|window, cx| focused_pane(app, project, window, cx));
    cx.run_until_parked();
    agent
}

fn session(view: &Entity<TerminalView>, cx: &VisualTestContext) -> Arc<TerminalSession> {
    view.read_with(cx, |view, _| view.session().clone())
}

fn in_app<R>(
    app: &Entity<MuxelApp>,
    cx: &mut VisualTestContext,
    f: impl FnOnce(&mut MuxelApp, &mut Window, &mut Context<MuxelApp>) -> R,
) -> R {
    let result = cx.update(|window, cx| app.update(cx, |app, cx| f(app, window, cx)));
    cx.run_until_parked();
    result
}

fn password(app: &Entity<MuxelApp>, cx: &VisualTestContext) -> String {
    app.read_with(cx, |app, cx| {
        assert!(
            app.password_prompt.is_some(),
            "nothing asks for the password"
        );
        app.password_prompt_input.read(cx).value().to_string()
    })
}

/// A project's host needs its password.
fn ask_password(app: &Entity<MuxelApp>, project: Uuid, cx: &mut VisualTestContext) {
    in_app(app, cx, |app, window, cx| {
        let action = PasswordAction::Connect(project);
        app.prompt_password(Uuid::new_v4(), action, window, cx);
    });
}

fn cancel_password(app: &Entity<MuxelApp>, cx: &mut VisualTestContext) {
    in_app(app, cx, |app, window, cx| {
        app.close_password_prompt(window, cx)
    });
}

/// Opens the message box of the pane's Auto button, empty.
fn open_message_box(app: &Entity<MuxelApp>, pane: Uuid, cx: &mut VisualTestContext) {
    in_app(app, cx, |app, window, cx| {
        app.open_auto_message_popup(pane, window, cx);
        app.auto_message_input
            .update(cx, |input, cx| input.set_value("", window, cx));
    });
}

fn message(app: &Entity<MuxelApp>, cx: &VisualTestContext) -> String {
    app.read_with(cx, |app, cx| {
        app.auto_message_input.read(cx).value().to_string()
    })
}

/// A project window that opens, as at startup, asks for its host's password in
/// the main window. Nobody pressed a key there, and an agent has its keyboard.
#[test]
fn a_password_goes_to_the_prompt_when_another_window_asked() {
    with_visual_app(|app, cx| {
        let project = shown_project(&app, cx);
        let (_, agent) = agent_in(&app, project, cx);
        let agent = session(&agent, cx);
        in_app(&app, cx, |app, window, cx| {
            app.settings.settings_floating = false;
            let remote = add_password_project(app);
            let display = cx.displays().remove(0);
            app.open_project_on_monitor(remote, display.id(), display.uuid().unwrap(), window, cx);
        });
        let before = agent.input_rev();
        cx.simulate_keystrokes("p w");
        assert_eq!(
            (password(&app, cx).as_str(), agent.input_rev() - before),
            ("pw", 0),
            "what the prompt got, and how often the agent got something"
        );

        // Cancelled, it leaves the window its shortcuts.
        cancel_password(&app, cx);
        cx.simulate_keystrokes("ctrl-<");
        assert!(app.read_with(cx, |app, _| app.show_settings));
    });
}

/// Test connection in Settings' own window asks for the password in the main window.
/// A desktop can refuse to bring that one forward, as Wayland may. What is typed next
/// is meant for the prompt, and a field of Settings would show it.
#[test]
fn a_settings_field_gives_up_the_keyboard_when_the_password_prompt_opens() {
    with_visual_app(|app, cx| {
        let project = shown_project(&app, cx);
        in_app(&app, cx, |app, _, cx| {
            app.settings.settings_floating = true;
            app.show_settings = true;
            app.float_settings(cx);
        });
        let own = app.read_with(cx, |app, _| app.settings_window).unwrap();
        let settings = &mut VisualTestContext::from_window(own.into(), &cx.cx);
        in_app(&app, settings, |app, window, cx| {
            window.activate_window();
            let field = app.settings_ui.search.read(cx).focus_handle(cx);
            window.focus(&field, cx);
        });
        let typed = |cx: &VisualTestContext| {
            app.read_with(cx, |app, cx| {
                app.settings_ui.search.read(cx).value().to_string()
            })
        };
        settings.simulate_keystrokes("a");
        assert_eq!(typed(settings), "a");

        ask_password(&app, project, settings);
        settings.simulate_keystrokes("p w");
        assert_eq!(typed(settings), "a", "the field got the password");

        in_app(&app, settings, |_, window, _| window.activate_window());
        settings.simulate_keystrokes("b");
        assert_eq!(typed(settings), "ab", "the field has no keyboard any more");
    });
}

/// A row of Keybindings that waits for its shortcut would take the password's first
/// letter.
#[test]
fn the_shortcut_recorder_waits_while_the_password_prompt_is_open() {
    with_visual_app(|app, cx| {
        let project = shown_project(&app, cx);
        in_app(&app, cx, |app, _, cx| {
            app.settings.settings_floating = false;
            app.show_settings = true;
            app.start_key_recording("ToggleSidebar".into(), cx);
        });
        ask_password(&app, project, cx);
        cx.simulate_keystrokes("p w");
        assert_eq!(password(&app, cx), "pw");
        cancel_password(&app, cx);
        cx.simulate_keystrokes("ctrl-alt-y");
        let bound = app.read_with(cx, |app, _| app.effective_keystroke("ToggleSidebar"));
        assert_eq!(bound, "ctrl-alt-y", "the row stopped waiting");
    });
}

/// The pane that needs the password is picked right after the prompt opens.
#[test]
fn a_new_pane_leaves_the_keyboard_in_the_password_prompt() {
    with_visual_app(|app, cx| {
        shown_project(&app, cx);
        in_app(&app, cx, |app, window, cx| {
            let remote = add_password_project(app);
            app.workspace.active_project = Some(remote);
            let beside = app.workspace.project(remote).unwrap().first_instance();
            app.place_and_spawn(
                remote,
                Instance::shell(remote),
                PlacementMode::Tab,
                beside,
                None,
                window,
                cx,
            );
        });
        cx.simulate_keystrokes("p w");
        assert_eq!(password(&app, cx), "pw");
    });
}

/// The broadcast bar under the prompt shows what is typed into it, and Enter
/// there sends that to every agent.
#[test]
fn tab_does_not_leave_the_password_prompt() {
    with_visual_app(|app, cx| {
        let project = shown_project(&app, cx);
        agent_in(&app, project, cx);
        cx.simulate_keystrokes("ctrl-shift-i");
        assert!(app.read_with(cx, |app, _| app.broadcasting));
        ask_password(&app, project, cx);
        for keys in ["tab", "shift-tab"] {
            let before = password(&app, cx);
            for _ in 0..6 {
                cx.simulate_keystrokes(keys);
                cx.simulate_keystrokes("s");
                let shown = app.read_with(cx, |app, cx| app.broadcast_input.read(cx).value());
                assert_eq!(shown.as_str(), "", "the broadcast bar after {keys}");
            }
            let after = password(&app, cx);
            assert_ne!(after, before, "{keys} never came back to the box");
        }
    });
}

/// So does what is typed in any other dialog. The broadcast bar stays open behind it.
#[test]
fn tab_stays_in_a_dialog_with_a_box() {
    with_visual_app(|app, cx| {
        let project = shown_project(&app, cx);
        let (pane, _) = agent_in(&app, project, cx);
        cx.simulate_keystrokes("ctrl-shift-i");
        assert!(app.read_with(cx, |app, _| app.broadcasting));
        for dialog in ["message", "branch", "palette"] {
            in_app(&app, cx, |app, window, cx| match dialog {
                "message" => app.open_auto_message_popup(pane, window, cx),
                "branch" => app.open_git_modal(project, GitModalKind::NewBranch, window, cx),
                _ => app.open_search_palette(window, cx),
            });
            let typed = |cx: &VisualTestContext| {
                let input = app.read_with(cx, |app, _| match dialog {
                    "message" => app.auto_message_input.clone(),
                    "branch" => app.git_action_input.clone(),
                    _ => app.search_input.clone(),
                });
                input.read_with(cx, |input, _| input.value().to_string())
            };
            for keys in ["tab", "shift-tab"] {
                let before = typed(cx);
                for _ in 0..4 {
                    cx.simulate_keystrokes(keys);
                    cx.simulate_keystrokes("s");
                    let shown = app.read_with(cx, |app, cx| app.broadcast_input.read(cx).value());
                    assert_eq!(shown.as_str(), "", "the bar behind {dialog} after {keys}");
                }
                assert_ne!(typed(cx), before, "{dialog}: {keys} never came back");
            }
            in_app(&app, cx, |app, window, cx| match dialog {
                "message" => app.close_auto_message_popup(cx),
                "branch" => app.close_git_modal(cx),
                _ => app.close_search_palette(window, cx),
            });
        }
    });
}

/// The message box of the Auto button used to be drawn over the prompt, with the
/// keyboard in the password box under it.
#[test]
fn the_password_prompt_is_in_front_of_the_message_box() {
    with_visual_app(|app, cx| {
        let project = shown_project(&app, cx);
        let (pane, _) = agent_in(&app, project, cx);
        open_message_box(&app, pane, cx);
        cx.simulate_keystrokes("a");
        ask_password(&app, project, cx);
        cx.simulate_keystrokes("p w");
        assert_eq!(
            (password(&app, cx).as_str(), message(&app, cx).as_str()),
            ("pw", "a")
        );
        cancel_password(&app, cx);
        cx.simulate_keystrokes("b");
        assert_eq!(message(&app, cx), "ab");
    });
}

/// You ask to quit with half the password typed. The rest still goes into the prompt, and
/// the question isn't drawn before the prompt is gone. Nobody has seen it by then, so
/// asking again doesn't answer it.
#[test]
fn the_quit_question_waits_until_the_password_prompt_is_gone() {
    with_visual_app(|app, cx| {
        cx.update(|_, cx| super::register_actions(cx));
        let project = shown_project(&app, cx);
        agent_in(&app, project, cx);
        in_app(&app, cx, |_, window, _| window.activate_window());
        ask_password(&app, project, cx);
        // Whether it was asked, is drawn, and was answered.
        let question = |cx: &VisualTestContext| {
            app.read_with(cx, |app, _| {
                (
                    app.show_quit_confirm,
                    app.main_draws_quit(),
                    app.confirm_quit,
                )
            })
        };
        cx.simulate_keystrokes("p ctrl-q w ctrl-q d");
        assert_eq!(password(&app, cx), "pwd");
        assert_eq!(question(cx), (true, false, false));
        cancel_password(&app, cx);
        assert_eq!(question(cx), (true, true, false));
    });
}

#[test]
fn the_password_prompt_gives_the_keyboard_back() {
    with_visual_app(|app, cx| {
        let project = shown_project(&app, cx);
        let (other, _) = agent_in(&app, project, cx);
        let (pane, agent) = agent_in(&app, project, cx);
        in_app(&app, cx, |app, window, cx| {
            let layout = &mut app.workspace.project_mut(project).unwrap().layout;
            let beside = muxel_core::SplitDirection::Horizontal;
            assert!(muxel_core::split(layout, pane, beside, other));
            app.focus_instance(pane, window, cx);
        });
        let agent = session(&agent, cx);
        let before = agent.input_rev();
        ask_password(&app, project, cx);
        cx.simulate_keystrokes("p");
        assert_eq!(agent.input_rev(), before, "the agent got the password");
        cancel_password(&app, cx);
        cx.simulate_keystrokes("x");
        assert_ne!(
            agent.input_rev(),
            before,
            "the agent has the keyboard again"
        );

        // A pane picked meanwhile gets it instead.
        let keyboard = |cx: &mut VisualTestContext| {
            in_app(&app, cx, |app, window, cx| {
                (app.pane_with_keyboard(window, cx), app.active_instance)
            })
        };
        ask_password(&app, project, cx);
        in_app(&app, cx, |app, window, cx| {
            app.focus_instance(other, window, cx)
        });
        cx.simulate_keystrokes("p");
        assert_eq!(password(&app, cx), "p");
        cancel_password(&app, cx);
        assert_eq!(keyboard(cx), (Some(other), Some(other)));

        // What had it is gone, maybe in the middle of a sentence. No pane gets the rest,
        // not even one that starts, until one is picked.
        open_message_box(&app, pane, cx);
        ask_password(&app, project, cx);
        in_app(&app, cx, |app, _, cx| app.close_auto_message_popup(cx));
        cancel_password(&app, cx);
        cx.update(|window, cx| assert!(app.read(cx).focus_handle.is_focused(window)));
        let started = in_app(&app, cx, |app, window, cx| {
            let started = app.active_instance;
            app.focus_launched(started.unwrap(), true, window, cx);
            started
        });
        assert_eq!(keyboard(cx), (None, started));
    });
}

fn key_down(cx: &mut VisualTestContext, key: &str, is_held: bool) {
    cx.simulate_event(KeyDownEvent {
        keystroke: Keystroke::parse(key).unwrap(),
        is_held,
        prefer_character_input: false,
    });
}

fn key_up(cx: &mut VisualTestContext, key: &str) {
    let keystroke = Keystroke::parse(key).unwrap();
    cx.simulate_event(KeyUpEvent { keystroke });
}

/// Enter submits the password as it goes down, and Escape cancels a question.
/// Held a little longer, they would send a draft or stop the agent.
#[test]
fn a_held_key_that_closed_a_dialog_does_not_go_on_into_the_agent() {
    with_visual_app(|app, cx| {
        let project = shown_project(&app, cx);
        let (_, agent) = agent_in(&app, project, cx);
        let agent = session(&agent, cx);
        // The agent had both of them before.
        for key in ["enter", "escape"] {
            key_down(cx, key, false);
            key_up(cx, key);
        }
        let before = agent.input_rev();

        ask_password(&app, project, cx);
        cx.simulate_keystrokes("p");
        key_down(cx, "enter", false);
        assert!(app.read_with(cx, |app, _| app.password_prompt.is_none()));
        key_down(cx, "enter", true);
        assert_eq!(agent.input_rev(), before, "Enter went on into the agent");
        key_up(cx, "enter");

        in_app(&app, cx, |app, _, cx| {
            let action = ConfirmAction::DeleteProject(project);
            app.request_confirm("Remove?", "", "Remove", action, cx);
        });
        key_down(cx, "escape", false);
        assert!(app.read_with(cx, |app, _| app.confirm.is_none()));
        key_down(cx, "escape", true);
        assert_eq!(agent.input_rev(), before, "Escape went on into the agent");
        key_up(cx, "escape");

        // So does one of two questions that follow each other.
        for question in ["Remove?", "Remove this too?"] {
            in_app(&app, cx, |app, _, cx| {
                let action = ConfirmAction::DeleteProject(project);
                app.request_confirm(question, "", "Remove", action, cx);
            });
            key_down(cx, "escape", question != "Remove?");
        }
        let still_asks = app.read_with(cx, |app, _| app.confirm.is_some());
        assert!(still_asks, "Escape answered the next question too");
        key_up(cx, "escape");
        in_app(&app, cx, |app, _, cx| app.cancel_confirm(cx));

        // One that goes down in the terminal repeats there.
        for key in ["enter", "backspace", "up"] {
            for is_held in [false, true, true] {
                let before = agent.input_rev();
                key_down(cx, key, is_held);
                assert_ne!(agent.input_rev(), before, "{key}, held {is_held}");
            }
            key_up(cx, key);
        }
    });
}

/// The prompt gives the keyboard back to a button of the question behind it.
#[test]
fn a_held_enter_does_not_answer_the_question_behind_the_password_prompt() {
    with_visual_app(|app, cx| {
        let project = shown_project(&app, cx);
        let folder = muxel_store::data_dir().unwrap().join("no-worktree");
        in_app(&app, cx, |app, _, cx| {
            app.pending_worktree_dispose.push_back(WorktreeDispose {
                project_id: project,
                close_after: Vec::new(),
                close_rest: Vec::new(),
                wid: Uuid::new_v4(),
                name: "fix".into(),
                color: 0,
                path: folder.clone(),
                root: folder,
                branch: "muxel/fix".into(),
                changed: 0,
                unmerged: 1,
                base_label: "main".into(),
            });
            cx.notify();
        });
        let asks = |cx: &VisualTestContext| {
            app.read_with(cx, |app, _| !app.pending_worktree_dispose.is_empty())
        };
        // Its buttons are the last things Tab goes to: Keep, Discard and Merge.
        for back in 1..=3 {
            in_app(&app, cx, |app, window, cx| {
                window.focus(&app.focus_handle, cx);
                for _ in 0..back {
                    window.focus_prev(cx);
                }
            });
            ask_password(&app, project, cx);
            cx.simulate_keystrokes("p");
            key_down(cx, "enter", false);
            assert!(app.read_with(cx, |app, _| app.password_prompt.is_none()));
            key_down(cx, "enter", true);
            key_up(cx, "enter");
            assert!(asks(cx), "it pressed button {back} from the end");
        }
        // Pressed there, Enter does answer.
        key_down(cx, "enter", false);
        key_up(cx, "enter");
        assert!(!asks(cx), "no button had the keyboard");
    });
}

/// Enter in the broadcast bar sends what is in it to every agent.
#[test]
fn a_held_enter_does_not_send_a_broadcast_behind_the_password_prompt() {
    with_visual_app(|app, cx| {
        let project = shown_project(&app, cx);
        let (_, agent) = agent_in(&app, project, cx);
        let agent = session(&agent, cx);
        cx.simulate_keystrokes("ctrl-shift-i");
        key_up(cx, "i");
        cx.simulate_keystrokes("d r a f t");
        let before = agent.input_rev();
        ask_password(&app, project, cx);
        cx.simulate_keystrokes("p");
        key_down(cx, "enter", false);
        assert!(app.read_with(cx, |app, _| app.password_prompt.is_none()));
        key_down(cx, "enter", true);
        key_up(cx, "enter");
        let left = app.read_with(cx, |app, cx| app.broadcast_input.read(cx).value());
        assert_eq!((left.as_str(), agent.input_rev()), ("draft", before));

        key_down(cx, "enter", false);
        assert_ne!(agent.input_rev(), before, "the bar has the keyboard again");
    });
}

/// The mouse can close a dialog while a key is down. Each `simulate_keystrokes`
/// is the key going down, and it stays down until `key_up`. That is also how a
/// held key comes on X11, which doesn't say that it is held.
#[test]
fn a_letter_or_tab_held_across_cancel_does_not_reach_the_agent() {
    with_visual_app(|app, cx| {
        let project = shown_project(&app, cx);
        let (_, agent) = agent_in(&app, project, cx);
        let agent = session(&agent, cx);
        // Each comes up as itself, but a character can have another name by then: with
        // Shift let go first or pressed since, and `2` is `é` on a French keyboard.
        for (key, up) in [
            ("x", "x"),
            ("tab", "tab"),
            ("#", "3"),
            ("3", "#"),
            ("2", "é"),
        ] {
            ask_password(&app, project, cx);
            let before = agent.input_rev();
            cx.simulate_keystrokes(key);
            cancel_password(&app, cx);
            cx.simulate_keystrokes(key);
            assert_eq!(agent.input_rev(), before, "{key} went on into the agent");
            key_up(cx, up);
            cx.simulate_keystrokes(key);
            assert_ne!(agent.input_rev(), before, "{key} is dead");
        }
    });
}

/// A click doesn't say that a key was let go, and a button of the title bar leaves the
/// keyboard where it is.
#[test]
fn a_held_enter_does_not_send_a_broadcast_after_a_click() {
    with_visual_app(|app, cx| {
        let project = shown_project(&app, cx);
        let (_, agent) = agent_in(&app, project, cx);
        let agent = session(&agent, cx);
        cx.simulate_keystrokes("ctrl-shift-i");
        key_up(cx, "i");
        cx.simulate_keystrokes("d r a f t");
        let before = agent.input_rev();
        ask_password(&app, project, cx);
        cx.simulate_keystrokes("p");
        key_down(cx, "enter", false);
        let sidebar = |cx: &VisualTestContext| app.read_with(cx, |app, _| app.sidebar_collapsed);
        let was = sidebar(cx);
        let button = cx.debug_bounds("toggle-sidebar").unwrap();
        cx.simulate_click(button.center(), Default::default());
        assert_ne!(sidebar(cx), was, "the click missed the button");
        key_down(cx, "enter", true);
        let left = app.read_with(cx, |app, cx| app.broadcast_input.read(cx).value());
        assert_eq!((left.as_str(), agent.input_rev()), ("draft", before));
    });
}

/// Typed quickly, the next letter goes down before the last one comes up.
#[test]
fn letting_go_of_one_letter_does_not_let_go_of_another() {
    with_visual_app(|app, cx| {
        let project = shown_project(&app, cx);
        let (_, agent) = agent_in(&app, project, cx);
        let agent = session(&agent, cx);
        ask_password(&app, project, cx);
        cx.simulate_keystrokes("a b");
        key_up(cx, "a");
        assert_eq!(password(&app, cx), "ab");
        cancel_password(&app, cx);
        let before = agent.input_rev();
        cx.simulate_keystrokes("b b");
        assert_eq!(agent.input_rev(), before, "b went on into the agent");
    });
}

/// A letter from an input method never comes up, and neither does a key that is let go
/// in another program.
#[test]
fn a_key_nobody_let_go_of_works_again_after_a_moment() {
    with_visual_app(|app, cx| {
        let project = shown_project(&app, cx);
        let (_, agent) = agent_in(&app, project, cx);
        let agent = session(&agent, cx);
        ask_password(&app, project, cx);
        cx.simulate_keystrokes("a");
        cancel_password(&app, cx);
        let before = agent.input_rev();
        // GNOME waits this long for the first repeat if you let it, and the next one
        // comes after that.
        for _ in 0..2 {
            cx.executor().advance_clock(Duration::from_secs(2));
            cx.simulate_keystrokes("a");
            assert_eq!(agent.input_rev(), before, "a went on into the agent");
        }
        cx.executor().advance_clock(Duration::from_secs(3));
        cx.simulate_keystrokes("a");
        assert_ne!(agent.input_rev(), before, "a is dead");
    });
}

/// What Enter in a box starts can take seconds, and a repeat that came meanwhile waits
/// for that.
#[test]
fn a_repeat_that_waited_for_a_slow_answer_is_still_one() {
    with_visual_app(|app, cx| {
        let project = shown_project(&app, cx);
        let (_, agent) = agent_in(&app, project, cx);
        let agent = session(&agent, cx);
        ask_password(&app, project, cx);
        cx.simulate_keystrokes("p");
        let input = app.read_with(cx, |app, _| app.password_prompt_input.clone());
        let _slow = cx.update(|_, cx| {
            cx.subscribe(&input, |_, event: &InputEvent, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    // Only the time: `advance_clock` runs tasks too, and they need the app.
                    let dispatcher = cx.background_executor().dispatcher().clone();
                    let scheduler = dispatcher.as_test().unwrap().scheduler();
                    scheduler.clock().advance(Duration::from_secs(5));
                }
            })
        });
        key_down(cx, "enter", false);
        assert!(app.read_with(cx, |app, _| app.password_prompt.is_none()));
        let before = agent.input_rev();
        key_down(cx, "enter", true);
        assert_eq!(agent.input_rev(), before, "Enter went on into the agent");
    });
}

/// The box goes with its dialog, and what had the keyboard is nowhere when the key
/// comes up.
#[test]
fn a_key_that_closed_a_box_works_again_once_it_is_let_go() {
    with_visual_app(|app, cx| {
        let project = shown_project(&app, cx);
        let (pane, agent) = agent_in(&app, project, cx);
        let agent = session(&agent, cx);
        open_message_box(&app, pane, cx);
        key_down(cx, "escape", false);
        assert!(app.read_with(cx, |app, _| app.auto_message_popup.is_none()));
        key_up(cx, "escape");
        in_app(&app, cx, |app, window, cx| {
            app.focus_instance(pane, window, cx)
        });
        let before = agent.input_rev();
        key_down(cx, "escape", false);
        assert_ne!(agent.input_rev(), before, "Escape is dead");
    });
}

#[test]
fn a_held_key_repeats_in_the_dialog_it_went_down_in() {
    with_visual_app(|app, cx| {
        let project = shown_project(&app, cx);
        let (pane, _) = agent_in(&app, project, cx);
        open_message_box(&app, pane, cx);
        cx.simulate_keystrokes("a a a a");
        cx.simulate_keystrokes("backspace backspace");
        assert_eq!(message(&app, cx), "aa");
    });
}

/// In a window with very many buttons, Tab can end on one outside the prompt.
#[test]
fn a_button_tab_ends_on_does_not_have_the_keyboard_after_the_prompt() {
    with_visual_app(|app, cx| {
        let project = shown_project(&app, cx);
        let (_, agent) = agent_in(&app, project, cx);
        let agent = session(&agent, cx);
        ask_password(&app, project, cx);
        in_app(&app, cx, |_, window, cx| {
            // Past Cancel and Connect.
            for _ in 0..3 {
                window.focus_next(cx);
            }
        });
        cx.simulate_keystrokes("p");
        assert_eq!(password(&app, cx), "p");
        cancel_password(&app, cx);
        let before = agent.input_rev();
        cx.simulate_keystrokes("x");
        assert_ne!(
            agent.input_rev(),
            before,
            "the agent has the keyboard again"
        );
    });
}

/// The workspace selector is drawn instead of the workspace and its prompt.
#[test]
fn a_password_prompt_behind_the_workspace_selector_waits_for_the_keyboard() {
    with_visual_app(|app, cx| {
        let project = shown_project(&app, cx);
        in_app(&app, cx, |app, window, cx| {
            app.show_workspace_selector = true;
            app.workspace_name_input.update(cx, |name, cx| {
                name.set_value("", window, cx);
                name.focus(window, cx);
            });
            cx.notify();
        });
        ask_password(&app, project, cx);
        cx.simulate_keystrokes("n");
        let name = app.read_with(cx, |app, cx| app.workspace_name_input.read(cx).value());
        assert_eq!((name.as_str(), password(&app, cx).as_str()), ("n", ""));
        in_app(&app, cx, |app, _, cx| {
            app.show_workspace_selector = false;
            cx.notify();
        });
        cx.simulate_keystrokes("p");
        assert_eq!(password(&app, cx), "p");
    });
}

/// A restart on a host ends when the host answers, whatever is being typed then.
#[test]
fn a_pane_that_starts_by_itself_leaves_the_keyboard_in_a_box() {
    with_visual_app(|app, cx| {
        let project = shown_project(&app, cx);
        let (pane, old) = agent_in(&app, project, cx);
        open_message_box(&app, pane, cx);
        cx.simulate_keystrokes("a");
        let completion = app.update(cx, |app, _| RemoteRestartCompletion {
            instance: pane,
            project,
            workspace: app.current_workspace,
            token: app
                .terminal_restarts
                .begin(app.workspace.instance(pane).unwrap())
                .unwrap(),
            owner_generation: app.terminal_restarts.owner_generation(pane),
            host: "build box".into(),
            session: "session".into(),
            killed: Ok(()),
        });
        MuxelApp::complete_remote_restart(&app.downgrade(), completion, &mut cx.cx);
        cx.run_until_parked();
        let new = app.read_with(cx, |app, _| app.terminals[&pane].clone());
        assert_ne!(new, old, "the pane did not start again");
        cx.simulate_keystrokes("b");
        assert_eq!(message(&app, cx), "ab");

        // So does the first pane of a host that connects.
        in_app(&app, cx, |app, window, cx| {
            app.focus_connected(pane, window, cx)
        });
        cx.simulate_keystrokes("c");
        assert_eq!(message(&app, cx), "abc");

        // The box is gone, and it still has the focus.
        in_app(&app, cx, |app, window, cx| {
            app.close_auto_message_popup(cx);
            window.refresh();
        });
        in_app(&app, cx, |app, window, cx| {
            app.focus_connected(pane, window, cx)
        });
        let focused = cx.update(|window, cx| new.focus_handle(cx).is_focused(window));
        assert!(focused, "the pane never got the keyboard");
    });
}

#[test]
fn text_typed_over_a_dialog_does_not_reach_the_agent_behind_it() {
    type Open = fn(&mut MuxelApp, Uuid, &mut Window, &mut Context<MuxelApp>);
    let dialogs: [(&str, Open); 4] = [
        ("Settings", |app, _, window, cx| {
            app.settings.settings_floating = false;
            app.toggle_settings(window, cx);
        }),
        ("update", |app, _, _, cx| {
            app.update_state = UpdateState::UpToDate;
            app.open_update_modal(cx);
        }),
        ("new remote project", |app, _, window, cx| {
            app.open_remote_project_modal(window, cx)
        }),
        ("Import", |app, project, _, cx| {
            app.import = Some(ImportState {
                project,
                found: Some(Vec::new()),
                error: None,
            });
            cx.notify();
        }),
    ];
    with_visual_app(|app, cx| {
        let project = shown_project(&app, cx);
        let (pane, agent) = agent_in(&app, project, cx);
        let agent = session(&agent, cx);
        for (name, open) in dialogs {
            in_app(&app, cx, |app, window, cx| open(app, project, window, cx));
            let before = agent.input_rev();
            cx.simulate_keystrokes("x");
            key_up(cx, "x");
            assert_eq!(agent.input_rev(), before, "{name}");
            in_app(&app, cx, |app, window, cx| {
                app.show_settings = false;
                app.show_update_modal = false;
                app.show_new_remote = false;
                app.import = None;
                app.focus_instance(pane, window, cx);
            });
            cx.simulate_keystrokes("x");
            assert_ne!(agent.input_rev(), before, "after {name}");
        }
    });
}

/// The word being typed shows in the box, and is replaced by the finished one.
#[test]
fn a_dialogs_box_keeps_text_from_an_input_method() {
    with_visual_app(|app, cx| {
        let project = shown_project(&app, cx);
        let (pane, _) = agent_in(&app, project, cx);
        open_message_box(&app, pane, cx);
        in_app(&app, cx, |app, window, cx| {
            app.auto_message_input.update(cx, |input, cx| {
                input.replace_and_mark_text_in_range(None, "に", None, window, cx)
            });
        });
        assert_eq!(message(&app, cx), "に");
        cx.update(|window, cx| {
            let finished = Keystroke {
                modifiers: Default::default(),
                key: "日".into(),
                key_char: Some("日本".into()),
            };
            window.dispatch_keystroke(finished, cx);
        });
        cx.run_until_parked();
        assert_eq!(message(&app, cx), "日本");
    });
}

#[test]
fn pane_shortcuts_do_nothing_from_a_dialogs_box() {
    with_visual_app(|app, cx| {
        let project = shown_project(&app, cx);
        let other = app.update(cx, |app, _| add_project(app, "other"));
        agent_in(&app, other, cx);
        let (tab, _) = agent_in(&app, project, cx);
        let (pane, _) = agent_in(&app, project, cx);
        in_app(&app, cx, |app, window, cx| {
            app.settings.settings_floating = false;
            let layout = &mut app.workspace.project_mut(project).unwrap().layout;
            assert!(muxel_core::add_tab(layout, pane, tab));
            app.focus_instance(pane, window, cx);
        });
        let behind = |app: &Entity<MuxelApp>, cx: &VisualTestContext| {
            app.read_with(cx, |app, _| {
                assert!(app.main_view == MainView::Panes, "the dashboard opened");
                (
                    app.workspace.active_project,
                    app.active_instance,
                    app.workspace.instances.len(),
                    app.confirm.is_some(),
                    [
                        app.show_search_palette,
                        app.show_find_panel,
                        app.broadcasting,
                    ],
                )
            })
        };
        let before = behind(&app, cx);
        open_message_box(&app, pane, cx);
        let mut typed = String::new();
        for keys in [
            "ctrl-tab",
            "ctrl-shift-tab",
            "ctrl-}",
            "alt-2",
            "ctrl-2",
            "ctrl-t",
            "ctrl-shift-w",
            "ctrl-shift-e",
            "ctrl-shift-p",
            "ctrl-shift-f",
            "ctrl-shift-i",
        ] {
            cx.simulate_keystrokes(keys);
            cx.simulate_keystrokes("m");
            typed.push('m');
            assert_eq!(message(&app, cx), typed, "typed after {keys}");
            assert_eq!(behind(&app, cx), before, "{keys}");
        }
        cx.simulate_keystrokes("ctrl-<");
        assert!(
            app.read_with(cx, |app, _| app.show_settings),
            "Settings still opens"
        );

        // Find in Project is drawn over the palette.
        in_app(&app, cx, |app, window, cx| {
            app.show_settings = false;
            app.close_auto_message_popup(cx);
            app.open_find_panel(window, cx);
        });
        cx.simulate_keystrokes("ctrl-shift-p");
        assert!(!app.read_with(cx, |app, _| app.show_search_palette));
    });
}
