//! What you type while one of the dialogs of [`super::front_dialog`] is in front.

use super::placement_tests::record;
use super::popout_lifecycle_tests::{focused_pane, with_visual_app};
use super::reminders_ui::Ringing;
use super::{ConfirmAction, MuxelApp, WorktreeDispose};
use gpui::{
    Context, Entity, FocusHandle, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers,
    VisualTestContext, Window, point, px,
};
use muxel_core::{PaneNode, Project, SplitDirection};
use muxel_terminal::TerminalSession;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Shows {
    Reminder,
    Closing,
    Worktree,
    List,
}

const ALL: [Shows; 4] = [
    Shows::Reminder,
    Shows::Closing,
    Shows::Worktree,
    Shows::List,
];

/// The main window with an agent that has the keyboard.
struct Fixture {
    app: Entity<MuxelApp>,
    project: Uuid,
    /// Closed a moment ago, with Undo still possible.
    closed: Uuid,
    pane: Uuid,
    agent: Arc<TerminalSession>,
}

fn with_an_agent(run: impl FnOnce(&Fixture, &mut VisualTestContext)) {
    with_visual_app(|app, cx| {
        let project = cx.update(|window, cx| {
            window.activate_window();
            app.update(cx, |app, _| {
                app.main_window = Some(window.window_handle());
                app.show_terms = false;
                app.show_workspace_selector = false;
                app.current_workspace = Some(Uuid::new_v4());
                app.settings.confirm_close_terminal = false;
                let root = muxel_store::data_dir().unwrap().join("project");
                std::fs::create_dir_all(&root).unwrap();
                let project = app.workspace.add_project(Project::new("project", root));
                app.workspace.active_project = Some(project);
                project
            })
        });
        let (closed, _) = cx.update(|window, cx| focused_pane(&app, project, window, cx));
        app.update(cx, |app, cx| {
            app.hold_closes(vec![(closed, true)], None, cx)
                .expect("the pane is closing")
        });
        let (pane, view) = cx.update(|window, cx| focused_pane(&app, project, window, cx));
        cx.run_until_parked();
        let agent = view.read_with(cx, |view, _| view.session().clone());
        let fixture = Fixture {
            app,
            project,
            closed,
            pane,
            agent,
        };
        assert!(fixture.gets(cx, "x"), "the agent has the keyboard");
        run(&fixture, cx);
    });
}

fn question() -> WorktreeDispose {
    WorktreeDispose {
        project_id: Uuid::new_v4(),
        close_after: Vec::new(),
        close_rest: Vec::new(),
        wid: Uuid::new_v4(),
        name: "worktree".into(),
        color: 0,
        path: "worktree".into(),
        root: "project".into(),
        branch: "muxel/worktree".into(),
        changed: 1,
        unmerged: 0,
        base_label: "main".into(),
    }
}

impl Fixture {
    fn update<T>(
        &self,
        cx: &mut VisualTestContext,
        change: impl FnOnce(&mut MuxelApp, &mut Window, &mut Context<MuxelApp>) -> T,
    ) -> T {
        let result = cx.update(|window, cx| {
            self.app.update(cx, |app, cx| {
                let result = change(app, window, cx);
                cx.notify();
                result
            })
        });
        cx.run_until_parked();
        result
    }

    /// Whether `keys` reach the agent.
    fn gets(&self, cx: &mut VisualTestContext, keys: &str) -> bool {
        let before = self.agent.input_rev();
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
        self.agent.input_rev() != before
    }

    fn rings(&self, cx: &mut VisualTestContext) {
        self.update(cx, |app, window, cx| {
            app.reminders.ringing = vec![Ringing {
                pid: self.project,
                id: "water".into(),
                due: 0,
                message: "Water the seedlings".into(),
                agent: None,
            }];
            app.reminders.popup = true;
            app.reminders.raise_pending = true;
            app.poll_reminders(window, cx);
        });
    }

    fn open(&self, cx: &mut VisualTestContext, shows: Shows) {
        match shows {
            Shows::Reminder => {
                self.rings(cx);
                a_moment(cx);
            }
            Shows::Closing => self.update(cx, |app, _, _| app.show_close_list = true),
            Shows::Worktree => self.update(cx, |app, _, _| {
                app.pending_worktree_dispose.push_back(question())
            }),
            // Ctrl+Shift+/ on a US keyboard.
            Shows::List => {
                self.gets(cx, "ctrl-?");
            }
        }
        assert!(self.is_open(cx, shows), "{shows:?} isn't there");
    }

    fn is_open(&self, cx: &VisualTestContext, shows: Shows) -> bool {
        self.app.read_with(cx, |app, _| match shows {
            Shows::Reminder => app.reminders.popup,
            Shows::Closing => app.show_close_list,
            Shows::Worktree => !app.pending_worktree_dispose.is_empty(),
            Shows::List => app.show_keys,
        })
    }

    /// Put the keyboard on the first button of the toolbar.
    fn to_the_toolbar(&self, cx: &mut VisualTestContext) {
        self.update(cx, |app, window, cx| window.focus(&app.focus_handle, cx));
        self.gets(cx, "tab");
        let focus = self.app.read_with(cx, |app, _| app.focus_handle.clone());
        assert_ne!(focused(cx), Some(focus), "no button has it");
    }
}

fn focused(cx: &mut VisualTestContext) -> Option<FocusHandle> {
    cx.update(|window, cx| window.focused(cx))
}

/// Longer than a reminder waits for you to stop typing.
fn a_moment(cx: &mut VisualTestContext) {
    cx.executor().advance_clock(Duration::from_millis(800));
    cx.run_until_parked();
}

/// Press `key` and let it go, as a button needs it.
fn press(cx: &mut VisualTestContext, key: &str) {
    let keystroke = Keystroke::parse(key).unwrap();
    cx.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(KeyUpEvent { keystroke });
    cx.run_until_parked();
}

/// Nor does muxel take what it leaves to a terminal: Ctrl+P would open its palette, with
/// the keyboard on nothing.
#[test]
fn what_you_type_stays_out_of_the_agent_behind() {
    with_an_agent(|fixture, cx| {
        for shows in ALL {
            fixture.open(cx, shows);
            for key in ["x", "tab", "shift-tab", "ctrl-p", "ctrl-s", "ctrl-v"] {
                assert!(!fixture.gets(cx, key), "{shows:?}: {key} reached the agent");
                if shows != Shows::Reminder {
                    assert!(fixture.is_open(cx, shows), "{shows:?}: {key} closed it");
                }
            }
            fixture.app.read_with(cx, |app, _| {
                assert!(!app.show_search_palette, "{shows:?}");
                assert!(!app.is_closing(fixture.pane), "{shows:?}: the agent went");
            });
            a_moment(cx);
            assert!(!fixture.gets(cx, "escape"), "{shows:?}");
            assert!(!fixture.is_open(cx, shows), "{shows:?}: Escape did nothing");
            for key in ["x", "tab", "shift-tab"] {
                assert!(fixture.gets(cx, key), "{shows:?}: {key} is still kept");
            }
        }
    });
}

/// Undo has only a few seconds, and then the closed terminal and its worktree are gone.
#[test]
fn undo_works_with_any_of_them_in_front() {
    for shows in ALL {
        with_an_agent(|fixture, cx| {
            fixture.open(cx, shows);
            cx.simulate_keystrokes("ctrl-alt-z");
            cx.run_until_parked();
            let closing = fixture
                .app
                .read_with(cx, |app, _| app.is_closing(fixture.closed));
            assert!(!closing, "{shows:?}: Undo did nothing");
        });
    }
    // Nor does a reminder that just came up keep it.
    with_an_agent(|fixture, cx| {
        fixture.rings(cx);
        cx.simulate_keystrokes("ctrl-alt-z");
        cx.run_until_parked();
        let closing = fixture
            .app
            .read_with(cx, |app, _| app.is_closing(fixture.closed));
        assert!(!closing, "Undo did nothing");
    });
}

#[test]
fn tab_goes_round_the_buttons_of_the_dialog() {
    for shows in [Shows::Reminder, Shows::Closing, Shows::Worktree] {
        with_an_agent(|fixture, cx| {
            fixture.open(cx, shows);
            let mut round = Vec::new();
            loop {
                press(cx, "tab");
                let on = focused(cx).unwrap();
                if round.first() == Some(&on) {
                    break;
                }
                assert!(!round.contains(&on), "{shows:?}: it left out the first one");
                round.push(on);
            }
            assert!(round.len() > 1, "{shows:?}: {}", round.len());
            for on in round.iter().rev() {
                press(cx, "shift-tab");
                assert_eq!(focused(cx).as_ref(), Some(on), "{shows:?}: back");
            }
            // All of them were its own: the last one closes it.
            press(cx, "shift-tab");
            press(cx, "enter");
            assert!(!fixture.is_open(cx, shows), "{shows:?}: Enter did nothing");
            assert!(
                fixture.gets(cx, "x"),
                "{shows:?}: the agent has no keyboard"
            );
        });
    }
}

/// A button that has the keyboard keeps it, so Tab goes on from there.
#[test]
fn the_keyboard_gets_into_the_dialog_from_the_toolbar() {
    for shows in [Shows::Reminder, Shows::Closing, Shows::Worktree] {
        for keys in [&["shift-tab"][..], &["shift-tab", "tab", "shift-tab"]] {
            with_an_agent(|fixture, cx| {
                fixture.to_the_toolbar(cx);
                fixture.open(cx, shows);
                // The first button of the window, and the last one is the dialog's.
                for key in keys {
                    press(cx, key);
                }
                press(cx, "enter");
                assert!(!fixture.is_open(cx, shows), "{shows:?}: {keys:?}");
            });
        }
    }
}

/// Alt+F4 closes the window and Alt+Space opens its menu, unless muxel says that it used
/// the key.
#[test]
fn the_windows_own_keys_still_work() {
    for shows in ALL {
        for toolbar in [false, true] {
            with_an_agent(|fixture, cx| {
                if toolbar {
                    fixture.to_the_toolbar(cx);
                }
                fixture.open(cx, shows);
                for key in ["alt-f4", "alt-space"] {
                    let key = Keystroke::parse(key).unwrap();
                    let used = cx.update(|window, cx| window.dispatch_keystroke(key.clone(), cx));
                    assert!(!used, "{shows:?}, toolbar {toolbar}: {key}");
                }
                cx.simulate_keystrokes("f11");
                cx.run_until_parked();
                let full = cx.update(|window, _| window.is_fullscreen());
                assert!(full, "{shows:?}, toolbar {toolbar}: F11 did nothing");
            });
        }
    }
}

/// A row that waits for its new shortcut in the window that Settings has of its own gets
/// it, whatever is open in the main window.
#[test]
fn settings_in_its_own_window_records_a_shortcut_meanwhile() {
    with_an_agent(|fixture, cx| {
        fixture.update(cx, |app, _, cx| {
            app.settings.settings_floating = true;
            app.show_settings = true;
            app.float_settings(cx);
        });
        let settings = fixture
            .app
            .read_with(cx, |app, _| app.settings_window)
            .expect("Settings has its own window");
        fixture.open(cx, Shows::List);
        let mut there = VisualTestContext::from_window(settings.into(), cx);
        for (key, bound) in [("ctrl-alt-i", "ctrl-alt-i"), ("escape", "ctrl-alt-i")] {
            fixture.app.update(&mut there, |app, cx| {
                app.start_key_recording("ToggleSidebar".into(), cx)
            });
            there.simulate_keystrokes(key);
            there.run_until_parked();
            fixture.app.read_with(&there, |app, _| {
                assert_eq!(app.effective_keystroke("ToggleSidebar"), bound, "{key}");
                assert_eq!(app.settings_ui.kb_recording, None, "{key} did nothing");
                assert!(app.show_keys, "{key} closed the list");
            });
        }
    });
}

#[test]
fn a_dictation_can_be_stopped_beside_the_shortcut_list() {
    with_an_agent(|fixture, cx| {
        let off = fixture.update(cx, |app, _, _| {
            record(app, false);
            app.stt_recording.as_ref().unwrap().0.off()
        });
        fixture.open(cx, Shows::List);
        let stop = cx.debug_bounds("dictation-stop").expect("its Stop button");
        cx.simulate_click(stop.center(), Modifiers::default());
        cx.run_until_parked();
        assert!(off.load(Ordering::Relaxed), "the microphone is still on");
    });
}

/// A reminder can bring muxel forward over another program. What is typed on there goes
/// nowhere, an Escape in the middle of it included.
#[test]
fn a_reminder_takes_what_was_meant_for_another_program() {
    with_an_agent(|fixture, cx| {
        // Press `keys`, one every `gap` milliseconds, and say whether it's still there.
        let stays_after = |cx: &mut VisualTestContext, keys: &str, gap: u64| {
            for key in keys.split(' ') {
                cx.executor().advance_clock(Duration::from_millis(gap));
                assert!(!fixture.gets(cx, key), "{key} reached the agent");
            }
            fixture.is_open(cx, Shows::Reminder)
        };
        // Typing on in vim: a word, Escape twice, and `:wq`.
        fixture.rings(cx);
        assert!(stays_after(
            cx,
            "h i escape escape : w q enter tab enter",
            400
        ));
        assert!(!stays_after(cx, "escape", 800));

        // Somebody who wants it gone presses Escape until it works.
        fixture.rings(cx);
        assert!(stays_after(cx, "escape escape", 300));
        assert!(!stays_after(cx, "escape", 300));
        assert!(fixture.gets(cx, "x"), "the agent has the keyboard again");

        // Once they stopped, nobody waits between Tab and Enter.
        fixture.open(cx, Shows::Reminder);
        press(cx, "shift-tab");
        press(cx, "enter");
        assert!(!fixture.is_open(cx, Shows::Reminder));
    });
}

/// The popup may have been there a while when muxel comes forward. It waits again then:
/// somebody can come back in mid-sentence.
#[test]
fn a_reminder_waits_again_once_the_window_is_in_front() {
    with_an_agent(|fixture, cx| {
        fixture.rings(cx);
        cx.deactivate_window();
        a_moment(cx);
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        fixture.gets(cx, "escape");
        assert!(fixture.is_open(cx, Shows::Reminder), "it was gone at once");
        a_moment(cx);
        fixture.gets(cx, "escape");
        assert!(!fixture.is_open(cx, Shows::Reminder));
    });
}

/// It can be cancelled elsewhere while you type into its popup. That stays until you stop,
/// so the rest of the sentence doesn't reach the agent.
#[test]
fn a_reminder_cancelled_elsewhere_stays_until_typing_stops() {
    with_an_agent(|fixture, cx| {
        fixture.rings(cx);
        assert!(!fixture.gets(cx, "h"));
        // The project's file doesn't have it any more.
        fixture.update(cx, |app, _, cx| {
            app.reload_reminders(vec![fixture.project], cx)
        });
        let ringing = |cx: &VisualTestContext| {
            fixture
                .app
                .read_with(cx, |app, _| app.reminders.ringing.len())
        };
        assert_eq!(ringing(cx), 0);
        assert!(!fixture.gets(cx, "i enter"), "typing reached the agent");
        a_moment(cx);
        assert!(!fixture.is_open(cx, Shows::Reminder));
        assert!(fixture.gets(cx, "x"));
    });
}

/// It can't take the keyboard from the dialog, and has it once that is gone.
#[test]
fn a_pane_that_starts_behind_the_dialog_has_the_keyboard_after_it() {
    for shows in ALL {
        with_an_agent(|fixture, cx| {
            fixture.open(cx, shows);
            let (_, view) =
                cx.update(|window, cx| focused_pane(&fixture.app, fixture.project, window, cx));
            cx.run_until_parked();
            let new = Fixture {
                app: fixture.app.clone(),
                agent: view.read_with(cx, |view, _| view.session().clone()),
                ..*fixture
            };
            assert!(!new.gets(cx, "x"), "{shows:?}: it got the key");
            a_moment(cx);
            new.gets(cx, "escape");
            assert!(!new.is_open(cx, shows), "{shows:?}");
            assert!(new.gets(cx, "x"), "{shows:?}: it has no keyboard");
        });
    }
}

/// The dialogs only take the keyboard from a pane. You go on in a text field.
#[test]
fn a_text_field_keeps_the_keyboard() {
    with_an_agent(|fixture, cx| {
        fixture.update(cx, |app, window, cx| app.toggle_broadcast(window, cx));
        cx.simulate_keystrokes("a");
        for (shows, key) in [
            (Shows::List, "b"),
            (Shows::Reminder, "c"),
            (Shows::Worktree, "d"),
        ] {
            fixture.open(cx, shows);
            assert!(!fixture.gets(cx, key));
        }
        fixture.app.read_with(cx, |app, cx| {
            assert_eq!(app.broadcast_input.read(cx).value().as_str(), "abcd");
        });
    });
}

/// Escape is for the one in front. A confirm keeps all keys, as ever.
#[test]
fn escape_answers_one_at_a_time() {
    with_an_agent(|fixture, cx| {
        fixture.open(cx, Shows::List);
        fixture.open(cx, Shows::Worktree);
        fixture.open(cx, Shows::Closing);
        fixture.open(cx, Shows::Reminder);
        fixture.update(cx, |app, _, cx| {
            let action = ConfirmAction::DeleteProject(fixture.project);
            app.request_confirm("Remove project?", "", "Remove", action, cx);
        });
        let open = |cx: &VisualTestContext| {
            let confirm = fixture.app.read_with(cx, |app, _| app.confirm.is_some());
            (confirm, ALL.map(|shows| fixture.is_open(cx, shows)))
        };
        assert_eq!(open(cx), (true, [true; 4]));
        for left in [
            [true, true, true, true],
            [false, true, true, true],
            [false, false, true, true],
            [false, false, false, true],
            [false, false, false, false],
        ] {
            assert!(!fixture.gets(cx, "escape"));
            assert_eq!(open(cx), (false, left));
        }
        assert!(fixture.gets(cx, "x"), "the agent has no keyboard");
    });
}

/// Beside it, a click closes the dialog too.
#[test]
fn a_click_beside_the_dialog_gives_the_keyboard_back() {
    for shows in ALL {
        for tabbed in [false, true] {
            with_an_agent(|fixture, cx| {
                fixture.open(cx, shows);
                if tabbed {
                    press(cx, "tab");
                }
                cx.simulate_click(point(px(8.0), px(200.0)), Modifiers::default());
                cx.run_until_parked();
                assert!(!fixture.is_open(cx, shows), "{shows:?}: the click missed");
                assert!(fixture.gets(cx, "x"), "{shows:?}, tabbed: {tabbed}");
            });
        }
    }
}

#[test]
fn escape_in_the_commit_message_keeps_the_worktree() {
    with_an_agent(|fixture, cx| {
        fixture.open(cx, Shows::Worktree);
        // Past the last button.
        press(cx, "tab");
        cx.simulate_keystrokes("a space b");
        cx.run_until_parked();
        fixture.app.read_with(cx, |app, cx| {
            assert_eq!(app.dispose_commit_input.read(cx).value().as_str(), "a b");
        });
        fixture.gets(cx, "escape");
        assert!(!fixture.is_open(cx, Shows::Worktree));
        assert!(fixture.gets(cx, "x"), "the agent has no keyboard");
    });
}

/// Keep closes the pane that was typed in. Nobody picked the one beside it, so what you type
/// next isn't for that, nor for a button of the toolbar. Undo works.
#[test]
fn the_pane_beside_the_one_that_closed_isnt_typed_in() {
    with_an_agent(|fixture, cx| {
        let (closing, _) =
            cx.update(|window, cx| focused_pane(&fixture.app, fixture.project, window, cx));
        fixture.update(cx, |app, window, cx| {
            let project = app.workspace.project_mut(fixture.project).unwrap();
            let mut layout = Some(PaneNode::leaf(fixture.pane));
            muxel_core::split(
                &mut layout,
                fixture.pane,
                SplitDirection::Horizontal,
                closing,
            );
            project.layout = layout;
            app.focus_instance(closing, window, cx);
        });
        assert!(!fixture.gets(cx, "x"), "the other pane has the keyboard");
        fixture.update(cx, |app, _, _| {
            app.pending_worktree_dispose.push_back(WorktreeDispose {
                close_after: vec![closing],
                changed: 0,
                unmerged: 1,
                ..question()
            });
        });
        assert!(!fixture.gets(cx, "escape"));
        let is_closing =
            |cx: &VisualTestContext| fixture.app.read_with(cx, |app, _| app.is_closing(closing));
        assert!(is_closing(cx));
        assert!(!fixture.gets(cx, "x"), "nobody picked the next pane");
        let root = fixture.app.read_with(cx, |app, _| app.focus_handle.clone());
        press(cx, "tab");
        assert_eq!(focused(cx), Some(root), "Tab went to the toolbar");
        cx.simulate_keystrokes("ctrl-alt-z");
        cx.run_until_parked();
        assert!(!is_closing(cx), "Undo did nothing");
    });
}

/// Enter twice would answer a question you haven't read.
#[test]
fn the_next_question_doesnt_get_the_enter_for_this_one() {
    with_an_agent(|fixture, cx| {
        fixture.open(cx, Shows::Worktree);
        fixture.open(cx, Shows::Worktree);
        let left = |cx: &VisualTestContext| {
            fixture
                .app
                .read_with(cx, |app, _| app.pending_worktree_dispose.len())
        };
        press(cx, "shift-tab");
        press(cx, "enter");
        assert_eq!(left(cx), 1, "Enter did nothing");
        press(cx, "enter");
        assert_eq!(left(cx), 1, "Enter answered the next one");
        fixture.gets(cx, "escape");
        assert_eq!(left(cx), 0);
    });
}

/// A button can go while the dialog stays.
#[test]
fn the_dialog_keeps_the_keyboard_when_its_button_goes() {
    with_an_agent(|fixture, cx| {
        fixture.open(cx, Shows::Worktree);
        press(cx, "shift-tab");
        fixture.update(cx, |app, _, _| {
            let question = app.pending_worktree_dispose.front_mut().unwrap();
            (question.changed, question.unmerged) = (0, 1);
        });
        assert!(!fixture.gets(cx, "x enter"));
        assert!(!fixture.gets(cx, "escape"));
        assert!(!fixture.is_open(cx, Shows::Worktree), "Escape did nothing");
        assert!(fixture.gets(cx, "x"), "the agent has no keyboard");
    });
}

/// The list closes by itself once nothing can be brought back. If you were about to press
/// one of its buttons, the agent must not get the Enter.
#[test]
fn a_list_that_closes_by_itself_leaves_no_enter_to_the_agent() {
    for tabbed in [false, true] {
        with_an_agent(|fixture, cx| {
            // With tmux, the close would wait for a shared layout to be read first.
            fixture.update(cx, |app, _, _| app.use_tmux = false);
            fixture.open(cx, Shows::Closing);
            if tabbed {
                press(cx, "tab");
            }
            fixture.update(cx, |app, _, cx| {
                app.expire_closes(Instant::now() + Duration::from_secs(600), cx)
            });
            cx.run_until_parked();
            assert!(!fixture.is_open(cx, Shows::Closing), "it's still there");
            assert_eq!(fixture.gets(cx, "enter"), !tabbed, "tabbed: {tabbed}");
        });
    }
}

/// The workspace selector hides the dialog and the agent for a while.
#[test]
fn the_agent_has_the_keyboard_after_the_workspace_selector() {
    with_an_agent(|fixture, cx| {
        fixture.open(cx, Shows::List);
        fixture.update(cx, |app, _, _| app.show_workspace_selector = true);
        fixture.update(cx, |app, _, _| app.show_workspace_selector = false);
        assert!(!fixture.gets(cx, "x"), "the list is back in front");
        fixture.gets(cx, "escape");
        assert!(!fixture.is_open(cx, Shows::List));
        assert!(fixture.gets(cx, "x"));
    });
}

/// With the keyboard on nothing, as after a click on the toolbar, it's still on nothing
/// after the dialog.
#[test]
fn no_pane_gets_a_keyboard_that_none_had() {
    for shows in ALL {
        with_an_agent(|fixture, cx| {
            fixture.update(cx, |app, window, cx| window.focus(&app.focus_handle, cx));
            fixture.open(cx, shows);
            fixture.gets(cx, "escape");
            assert!(!fixture.is_open(cx, shows), "{shows:?}: Escape did nothing");
            assert!(!fixture.gets(cx, "x"), "{shows:?}: the agent got it");
        });
    }
}

/// A pane you pick with a shortcut while the dialog is there has the keyboard after it.
#[test]
fn a_pane_you_pick_meanwhile_has_the_keyboard_after_the_dialog() {
    with_an_agent(|fixture, cx| {
        let (other, _) =
            cx.update(|window, cx| focused_pane(&fixture.app, fixture.project, window, cx));
        fixture.update(cx, |app, window, cx| {
            let project = app.workspace.project_mut(fixture.project).unwrap();
            let mut layout = Some(PaneNode::leaf(fixture.pane));
            let beside = SplitDirection::Horizontal;
            muxel_core::split(&mut layout, fixture.pane, beside, other);
            project.layout = layout;
            app.focus_instance(other, window, cx);
        });
        fixture.open(cx, Shows::List);
        // Next pane.
        assert!(!fixture.gets(cx, "ctrl-}"));
        assert!(!fixture.gets(cx, "x"), "it got the key under the list");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(fixture.gets(cx, "x"), "it has no keyboard");
    });
}

/// The pane you typed in went by itself, and nobody gets what you type until you pick one.
/// The dialog's buttons work all the same, and after it, Tab still goes to none of the
/// toolbar's, which the next Enter would press.
#[test]
fn tab_works_in_the_dialog_after_a_pane_went_by_itself_and_not_after_that() {
    for shows in ALL {
        with_an_agent(|fixture, cx| {
            let root = fixture.app.read_with(cx, |app, _| app.focus_handle.clone());
            fixture.update(cx, |app, _, cx| app.close_instance(fixture.pane, cx));
            assert_eq!(focused(cx).as_ref(), Some(&root), "{shows:?}");
            fixture.open(cx, shows);
            let itself = focused(cx);
            assert_ne!(itself.as_ref(), Some(&root), "{shows:?} has no keyboard");
            press(cx, "tab");
            // The list has no button.
            assert_eq!(focused(cx) == itself, shows == Shows::List, "{shows:?}");
            a_moment(cx);
            press(cx, "escape");
            assert!(!fixture.is_open(cx, shows), "{shows:?}: Escape did nothing");
            for key in ["tab", "shift-tab"] {
                press(cx, key);
                assert_eq!(
                    focused(cx).as_ref(),
                    Some(&root),
                    "{shows:?}: {key} after it"
                );
            }
        });
    }
}
