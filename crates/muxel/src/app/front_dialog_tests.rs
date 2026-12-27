//! What you type while one of the dialogs of [`super::front_dialog`] is in front.

use super::placement_tests::{record, text_file};
use super::popout_lifecycle_tests::{focused_pane, with_visual_app};
use super::reminders_ui::Ringing;
use super::{ConfirmAction, MuxelApp, WorktreeDispose};
use gpui::{
    ClipboardItem, Context, Entity, FocusHandle, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers,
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
        id: Uuid::new_v4(),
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

    /// As it comes up by itself. Only you open the shortcut list and the closing one.
    fn comes_up(&self, cx: &mut VisualTestContext, shows: Shows) {
        match shows {
            Shows::Reminder => self.rings(cx),
            Shows::Closing => self.update(cx, |app, _, _| app.open_close_list()),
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

    /// It's there, and has the keyboard if it takes that.
    fn open(&self, cx: &mut VisualTestContext, shows: Shows) {
        self.comes_up(cx, shows);
        a_moment(cx);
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

/// Longer than a dialog that came up by itself waits for you to stop typing.
fn a_moment(cx: &mut VisualTestContext) {
    cx.executor().advance_clock(Duration::from_millis(800));
    cx.run_until_parked();
}

/// The same after you typed in the agent. It notes that by the real clock, which stands still
/// here, so what is left of the pause then is all of it.
fn you_stop(cx: &mut VisualTestContext) {
    for _ in 0..2 {
        a_moment(cx);
    }
}

/// Press `key` and let it go, as a button needs it.
fn press(cx: &mut VisualTestContext, key: &str) {
    key_down(cx, key, false);
    let keystroke = Keystroke::parse(key).unwrap();
    cx.simulate_event(KeyUpEvent { keystroke });
    cx.run_until_parked();
}

/// `again`: it's still down, and Windows sends it once more.
fn key_down(cx: &mut VisualTestContext, key: &str, again: bool) {
    cx.simulate_event(KeyDownEvent {
        keystroke: Keystroke::parse(key).unwrap(),
        is_held: again,
        prefer_character_input: false,
    });
    cx.run_until_parked();
}

/// Nor does muxel take what it leaves to a terminal: Ctrl+P would open its palette, with
/// the keyboard on nothing.
#[test]
fn what_you_type_stays_out_of_the_agent_behind() {
    with_an_agent(|fixture, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string("copied".into()));
        for shows in ALL {
            fixture.open(cx, shows);
            for key in ["x", "tab", "shift-tab", "ctrl-p", "ctrl-s", "ctrl-v"] {
                assert!(!fixture.gets(cx, key), "{shows:?}: {key} reached the agent");
                assert!(fixture.is_open(cx, shows), "{shows:?}: {key} closed it");
            }
            for key in ["ctrl-shift-v", "shift-insert"] {
                assert!(!fixture.gets(cx, key), "{shows:?}: {key} pasted");
            }
            fixture.app.read_with(cx, |app, _| {
                assert!(!app.show_search_palette, "{shows:?}");
                assert!(!app.is_closing(fixture.pane), "{shows:?}: the agent went");
            });
            a_moment(cx);
            assert!(!fixture.gets(cx, "escape"), "{shows:?}");
            assert!(!fixture.is_open(cx, shows), "{shows:?}: Escape did nothing");
            for key in ["x", "tab", "shift-tab", "ctrl-shift-v"] {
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
    let presses = |key| [Shows::Reminder, Shows::Closing, Shows::Worktree].map(|s| (s, key));
    for (shows, key) in [presses("enter"), presses("space")].concat() {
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
            press(cx, key);
            assert!(!fixture.is_open(cx, shows), "{shows:?}: {key} did nothing");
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
        // It comes up while another program is in front.
        let rings = |cx: &mut VisualTestContext| {
            cx.deactivate_window();
            fixture.rings(cx);
            assert!(cx.update(|window, _| window.is_window_active()));
        };
        // Press `keys`, one every `gap` milliseconds, and say whether it's still there.
        let stays_after = |cx: &mut VisualTestContext, keys: &str, gap: u64| {
            for key in keys.split(' ') {
                cx.executor().advance_clock(Duration::from_millis(gap));
                assert!(!fixture.gets(cx, key), "{key} reached the agent");
            }
            fixture.is_open(cx, Shows::Reminder)
        };
        // Typing on in vim: a word, Escape twice, and `:wq`.
        rings(cx);
        assert!(stays_after(
            cx,
            "h i escape escape : w q enter tab enter",
            400
        ));
        // Shift is down early, for the colon. That isn't Escape, however long they wait.
        assert!(stays_after(cx, "x shift-escape : w q enter", 400));
        assert!(stays_after(cx, "shift-escape", 800));
        assert!(!stays_after(cx, "escape", 800));

        // Somebody who wants it gone presses Escape until it works.
        rings(cx);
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

/// It can be cancelled elsewhere just before you press one of its buttons. The agent has the
/// keyboard back once you've stopped, so it doesn't get that Enter.
#[test]
fn a_reminder_cancelled_elsewhere_gives_the_keyboard_back_after_a_pause() {
    with_an_agent(|fixture, cx| {
        fixture.open(cx, Shows::Reminder);
        press(cx, "tab");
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
        assert!(!fixture.is_open(cx, Shows::Reminder));
        assert!(!fixture.gets(cx, "enter i tab"), "the agent got it");
        a_moment(cx);
        assert!(fixture.gets(cx, "x"), "the agent has no keyboard");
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

/// The dialogs only take the keyboard from a terminal. You go on in a text field.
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
        cx.simulate_click(point(px(8.0), px(200.0)), Modifiers::default());
        cx.run_until_parked();
        assert!(!fixture.is_open(cx, Shows::Reminder), "the click missed");
        assert!(!fixture.gets(cx, "e"), "the agent got it after a click");
        fixture.app.read_with(cx, |app, cx| {
            assert_eq!(app.broadcast_input.read(cx).value().as_str(), "abcde");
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
            // Each is new in front, so an Escape too many doesn't close the next one.
            assert!(!fixture.gets(cx, "escape"));
            assert_eq!(open(cx), (false, left));
            assert!(!fixture.gets(cx, "escape") || left == [false; 4]);
            assert_eq!(open(cx), (false, left));
            a_moment(cx);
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
        // The message box comes first.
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

/// You close the reminder, write on, and answer the question.
#[test]
fn a_reminder_in_the_middle_of_a_commit_message_changes_nothing() {
    with_an_agent(|fixture, cx| {
        fixture.open(cx, Shows::Worktree);
        press(cx, "tab");
        cx.simulate_keystrokes("a");
        fixture.open(cx, Shows::Reminder);
        cx.simulate_keystrokes("b");
        cx.simulate_click(point(px(8.0), px(200.0)), Modifiers::default());
        cx.run_until_parked();
        assert!(!fixture.is_open(cx, Shows::Reminder), "the click missed");
        cx.simulate_keystrokes("c");
        cx.run_until_parked();
        fixture.app.read_with(cx, |app, cx| {
            assert_eq!(app.dispose_commit_input.read(cx).value().as_str(), "abc");
        });
        fixture.gets(cx, "escape");
        assert!(!fixture.is_open(cx, Shows::Worktree));
        assert!(fixture.gets(cx, "x"), "the agent has no keyboard");
    });
}

/// Keep closes the pane that was typed in. The one beside it is next, and Undo works.
#[test]
fn once_the_question_is_answered_you_go_on_in_the_next_pane() {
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
        a_moment(cx);
        assert!(!fixture.gets(cx, "escape"));
        let is_closing =
            |cx: &VisualTestContext| fixture.app.read_with(cx, |app, _| app.is_closing(closing));
        assert!(is_closing(cx));
        assert!(fixture.gets(cx, "x"), "the next pane has no keyboard");
        cx.simulate_keystrokes("ctrl-alt-z");
        cx.run_until_parked();
        assert!(!is_closing(cx), "Undo did nothing");
    });
}

/// Enter twice would answer a question you haven't read. The next one can be about the same
/// worktree.
#[test]
fn the_next_question_doesnt_get_the_enter_for_this_one() {
    for same in [false, true] {
        with_an_agent(|fixture, cx| {
            fixture.open(cx, Shows::Worktree);
            fixture.open(cx, Shows::Worktree);
            if same {
                fixture.update(cx, |app, _, _| {
                    let questions = &mut app.pending_worktree_dispose;
                    questions[1].wid = questions[0].wid;
                });
            }
            let left = |cx: &VisualTestContext| {
                fixture
                    .app
                    .read_with(cx, |app, _| app.pending_worktree_dispose.len())
            };
            press(cx, "shift-tab");
            press(cx, "enter");
            assert_eq!(left(cx), 1, "Enter did nothing");
            for after in ["at once", "after a moment"] {
                press(cx, "enter");
                assert_eq!(left(cx), 1, "same {same}: Enter answered it {after}");
                assert!(!fixture.gets(cx, "x"), "the agent got the next key");
                a_moment(cx);
            }
            fixture.gets(cx, "escape");
            assert_eq!(left(cx), 0);
        });
    }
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
        a_moment(cx);
        assert!(!fixture.gets(cx, "escape"));
        assert!(!fixture.is_open(cx, Shows::Worktree), "Escape did nothing");
        assert!(fixture.gets(cx, "x"), "the agent has no keyboard");
    });
}

/// The list closes by itself once nothing can be brought back. You can be about to press one
/// of its buttons, so the agent has the keyboard back only once you've stopped.
#[test]
fn a_list_that_closes_by_itself_gives_the_keyboard_back_after_a_pause() {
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
            for key in ["enter", "x", "tab", "enter"] {
                cx.executor().advance_clock(Duration::from_millis(400));
                assert!(!fixture.gets(cx, key), "tabbed {tabbed}: {key}");
            }
            // Nor did one of them go to a button of the toolbar.
            a_moment(cx);
            assert!(fixture.gets(cx, "x"), "tabbed {tabbed}: it has no keyboard");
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
        a_moment(cx);
        assert!(!fixture.gets(cx, "x"), "the list is back in front");
        a_moment(cx);
        fixture.gets(cx, "escape");
        assert!(!fixture.is_open(cx, Shows::List));
        assert!(fixture.gets(cx, "x"));
    });
}

/// You clicked on the toolbar, so that Ctrl+P is muxel's. It still is after the dialog.
#[test]
fn a_dialog_gives_no_agent_the_keyboard_that_none_had() {
    for shows in ALL {
        with_an_agent(|fixture, cx| {
            fixture.update(cx, |app, window, cx| app.deselect_pane(window, cx));
            fixture.open(cx, shows);
            fixture.gets(cx, "escape");
            assert!(!fixture.is_open(cx, shows), "{shows:?}: Escape did nothing");
            assert!(!fixture.gets(cx, "x"), "{shows:?}: the agent got it");
            assert!(
                !fixture.gets(cx, "ctrl-p"),
                "{shows:?}: the agent got Ctrl+P"
            );
            let palette = fixture.app.read_with(cx, |app, _| app.show_search_palette);
            assert!(palette, "{shows:?}: Ctrl+P did nothing");
        });
    }
}

/// You look up the palette's shortcut and try it. The list can be closed from there too.
#[test]
fn the_agent_has_the_keyboard_after_the_palette_and_the_shortcut_list() {
    for keys in [["escape", "ctrl-?"], ["ctrl-?", "escape"]] {
        with_an_agent(|fixture, cx| {
            for key in ["ctrl-?", "ctrl-shift-p"] {
                assert!(!fixture.gets(cx, key));
            }
            let open = |cx: &VisualTestContext| {
                let app = &fixture.app;
                app.read_with(cx, |app, _| (app.show_keys, app.show_search_palette))
            };
            assert_eq!(open(cx), (true, true));
            for key in keys {
                assert!(!fixture.gets(cx, key));
            }
            assert_eq!(open(cx), (false, false), "{keys:?}");
            assert!(fixture.gets(cx, "x"), "{keys:?}: it has no keyboard");
        });
    }
}

/// One that comes up by itself in the middle of a line. What you type goes on to the agent,
/// and not to a button you haven't seen.
#[test]
fn what_you_are_typing_goes_on_to_the_agent_until_you_stop() {
    for shows in [Shows::Reminder, Shows::Worktree] {
        with_an_agent(|fixture, cx| {
            // The last key was a while ago, and the next one is on its way.
            a_moment(cx);
            fixture.comes_up(cx, shows);
            for key in ["tab", "tab", "enter", "space", "escape", "x"] {
                cx.executor().advance_clock(Duration::from_millis(400));
                assert!(fixture.gets(cx, key), "{shows:?}: {key} is lost");
            }
            assert!(fixture.is_open(cx, shows), "{shows:?}: a key answered it");
            // Enter is still down, and comes again.
            for _ in 0..3 {
                let before = fixture.agent.input_rev();
                cx.executor().advance_clock(Duration::from_millis(400));
                key_down(cx, "enter", true);
                assert_ne!(fixture.agent.input_rev(), before, "{shows:?}");
            }
            you_stop(cx);
            assert!(!fixture.gets(cx, "x"), "{shows:?}: it has no keyboard");
            a_moment(cx);
            fixture.gets(cx, "escape");
            assert!(!fixture.is_open(cx, shows), "{shows:?}: Escape did nothing");
            assert!(fixture.gets(cx, "x"), "{shows:?}: the agent has none");
        });
    }
}

/// It came up a while ago, but you were in the palette. Back in the agent, you type on.
#[test]
fn a_question_that_came_up_over_the_palette_waits_for_a_pause_after_it() {
    with_an_agent(|fixture, cx| {
        fixture.gets(cx, "ctrl-shift-p");
        fixture.open(cx, Shows::Worktree);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        let palette = |cx: &VisualTestContext| {
            let app = &fixture.app;
            app.read_with(cx, |app, _| app.show_search_palette)
        };
        assert!(!palette(cx), "Escape did nothing");
        for key in ["tab", "tab", "enter"] {
            assert!(fixture.gets(cx, key), "{key} is lost");
        }
        assert!(fixture.is_open(cx, Shows::Worktree), "it was answered");
        you_stop(cx);
        assert!(!fixture.gets(cx, "x"), "the question has no keyboard");
    });
}

/// No key says so while a word is written with an input method. Taking the keyboard would
/// drop it.
#[test]
fn a_word_being_written_with_an_input_method_isnt_lost() {
    with_an_agent(|fixture, cx| {
        let agent = &fixture.agent;
        let has_keyboard = |cx: &mut VisualTestContext| {
            let on = focused(cx);
            fixture.app.read_with(cx, |app, cx| {
                let view = app.terminals[&fixture.pane].read(cx);
                on == Some(gpui::Focusable::focus_handle(view, cx))
            })
        };
        fixture.rings(cx);
        agent.set_ime_preedit("nih".into(), None);
        for _ in 0..3 {
            a_moment(cx);
            assert!(agent.is_composing(), "the word is gone");
        }
        // It's done, and the next one begins.
        agent.set_ime_preedit(String::new(), None);
        agent.write_user_input("\u{4f60}\u{597d}".as_bytes());
        cx.executor().advance_clock(Duration::from_millis(400));
        cx.run_until_parked();
        assert!(has_keyboard(cx), "it was taken in between");
        for _ in 0..2 {
            a_moment(cx);
        }
        assert!(!has_keyboard(cx), "the reminder doesn't get it");
    });
}

/// You click into the question before the pause is over, so you've seen it.
#[test]
fn a_click_into_a_dialog_that_came_up_by_itself_gives_it_the_keyboard() {
    with_an_agent(|fixture, cx| {
        fixture.comes_up(cx, Shows::Worktree);
        let middle = cx.update(|window, _| {
            let size = window.viewport_size();
            point(size.width / 2., size.height / 2.)
        });
        cx.simulate_click(middle, Modifiers::default());
        cx.run_until_parked();
        assert!(fixture.is_open(cx, Shows::Worktree), "the click missed");
        assert!(!fixture.gets(cx, "x"), "the agent got it");
        fixture.gets(cx, "escape");
        assert!(!fixture.is_open(cx, Shows::Worktree), "Escape did nothing");
        assert!(fixture.gets(cx, "x"), "the agent has no keyboard");
    });
}

/// You opened it, so you know that it's there. The question about a worktree is tested with
/// the close that asks it.
#[test]
fn a_dialog_you_opened_answers_at_once() {
    for shows in [Shows::Reminder, Shows::Closing, Shows::List] {
        with_an_agent(|fixture, cx| {
            if shows == Shows::Reminder {
                fixture.open(cx, shows);
                fixture.gets(cx, "escape");
                // The alarm in the title bar.
                fixture.update(cx, |app, _, cx| app.open_reminder_popup(cx));
            } else {
                fixture.comes_up(cx, shows);
            }
            assert!(fixture.is_open(cx, shows), "{shows:?}");
            assert!(!fixture.gets(cx, "x"), "{shows:?}: the agent got it");
            assert!(
                !fixture.gets(cx, "escape"),
                "{shows:?}: the agent got Escape"
            );
            assert!(!fixture.is_open(cx, shows), "{shows:?}: Escape did nothing");
            assert!(fixture.gets(cx, "x"), "{shows:?}: the agent has none");
        });
    }
}

/// Held down for something else, Escape comes again and again, also after the pause.
#[test]
fn an_escape_that_is_held_down_closes_nothing() {
    with_an_agent(|fixture, cx| {
        cx.deactivate_window();
        fixture.rings(cx);
        for _ in 0..5 {
            cx.executor().advance_clock(Duration::from_millis(400));
            let before = fixture.agent.input_rev();
            key_down(cx, "escape", true);
            assert!(fixture.is_open(cx, Shows::Reminder));
            assert_eq!(fixture.agent.input_rev(), before, "the agent got it");
        }
    });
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

/// A path on a remote host only opens once the host says that the file is there. A dialog
/// that came up after the click keeps the keyboard, and you go on in the agent after it.
#[test]
fn a_file_that_opens_late_leaves_the_dialog_the_keyboard() {
    for shows in ALL {
        with_an_agent(|fixture, cx| {
            let (left, _) =
                cx.update(|window, cx| focused_pane(&fixture.app, fixture.project, window, cx));
            fixture.update(cx, |app, window, cx| {
                let project = app.workspace.project_mut(fixture.project).unwrap();
                let mut layout = Some(PaneNode::leaf(left));
                let beside = SplitDirection::Horizontal;
                muxel_core::split(&mut layout, left, beside, fixture.pane);
                project.layout = layout;
                app.focus_instance(fixture.pane, window, cx);
            });
            fixture.open(cx, shows);
            let dialog = focused(cx);
            fixture.update(cx, |app, window, cx| {
                let file = text_file(app, fixture.project, "late.txt");
                let link = muxel_terminal::OpenLink {
                    url: muxel_terminal::file_uri(&file),
                    pane: left,
                };
                app.on_open_link(&link, window, cx);
                assert_eq!(app.editors.len(), 1, "{shows:?}: the file isn't open");
            });
            assert!(
                focused(cx) == dialog,
                "{shows:?}: the file has the keyboard"
            );
            a_moment(cx);
            press(cx, "escape");
            assert!(!fixture.is_open(cx, shows), "{shows:?}: Escape did nothing");
            assert!(fixture.gets(cx, "x"), "{shows:?}: it has no keyboard");
        });
    }
}
