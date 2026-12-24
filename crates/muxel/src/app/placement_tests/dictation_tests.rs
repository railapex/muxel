//! What you dictate is for the agent you were in, or for another one you picked
//! while you spoke. If that one can't get the words, no other does. They wait in
//! the feed.

use super::super::popout_lifecycle_tests::with_visual_app;
use super::super::{OpenFocus, ResourceOrigin};
use super::{
    MuxelApp, OnTerminal, SttState, focused, pop_out, side_by_side, text_file, to_front,
    two_terminals,
};
use gpui::{AnyWindowHandle, ClipboardItem, Entity, Modifiers, TestAppContext, VisualTestContext};
use std::time::{Duration, Instant};

const SAID: &str = "pick up some milk";

/// Start recording [`SAID`], without the microphone.
fn record(cx: &mut TestAppContext, app: &Entity<MuxelApp>) {
    app.update(cx, |app, _| {
        let kind = super::super::pending_input::PendingKind::Dictation;
        let pending = app.pending_inputs.begin(kind, None).unwrap();
        app.stt_recording = Some((crate::stt::Recording::saying(SAID), pending));
        app.stt_state = SttState::Recording;
    });
}

/// Dictate [`SAID`] in `window`. `speaking` happens before you stop, and
/// `transcribing` before the words are there.
fn dictate(
    cx: &mut TestAppContext,
    app: &Entity<MuxelApp>,
    window: AnyWindowHandle,
    speaking: impl FnOnce(&mut TestAppContext),
    transcribing: impl FnOnce(&mut TestAppContext),
) {
    record(cx, app);
    speaking(cx);
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        app.update(cx, |app, cx| app.toggle_speech(window, cx))
    })
    .unwrap();
    transcribing(cx);
    cx.run_until_parked();
}

/// As the status tick closes a pane once its program has ended.
fn end(cx: &mut TestAppContext, app: &Entity<MuxelApp>, on: &OnTerminal) {
    app.update(cx, |app, cx| {
        app.close_instance_inner(on.iid, "auto-close (exit)", cx)
    });
}

/// Click what is drawn as `name` for the newest entry in the feed.
fn click_in_feed(
    cx: &mut TestAppContext,
    app: &Entity<MuxelApp>,
    window: AnyWindowHandle,
    name: &str,
) {
    let entry = app.read_with(cx, |app, _| app.notifications.last().map(|n| n.id));
    let id = format!("{name} {}", entry.expect("nothing in the feed").simple());
    let mut visual = VisualTestContext::from_window(window, cx);
    let drawn = visual.debug_bounds(id.clone().leak());
    let drawn = drawn.unwrap_or_else(|| panic!("{id} isn't drawn"));
    visual.simulate_click(drawn.center(), Modifiers::none());
}

fn clipboard(cx: &mut TestAppContext) -> Option<String> {
    cx.update(|cx| cx.read_from_clipboard())?.text()
}

#[test]
fn what_you_say_to_an_agent_that_ends_waits_in_the_feed() {
    for (only_one, speaking) in [(false, true), (false, false), (true, true)] {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let [other, yours] = side_by_side(cx, &app, main);
            app.update(cx, |app, cx| {
                app.settings.stt_autosubmit = true;
                let instance = app.workspace.instance_mut(yours.iid).unwrap();
                instance.custom_name = Some("Yours".into());
                if only_one {
                    app.close_instance(other.iid, cx);
                }
                cx.write_to_clipboard(ClipboardItem::new_string("mine".into()));
            });
            let before = other.session.input_rev();
            let ends = |cx: &mut TestAppContext| end(cx, &app, &yours);
            let nothing = |_: &mut TestAppContext| {};
            if speaking {
                dictate(cx, &app, main, ends, nothing);
            } else {
                dictate(cx, &app, main, nothing, ends);
            }
            assert_eq!(other.session.input_rev(), before, "another agent got them");

            app.read_with(cx, |app, _| {
                let kept = app.notifications.last().expect("the words are gone");
                assert_eq!(kept.title, "Yours ended before your words got there");
                let elsewhere = app
                    .build_tray_model()
                    .notifications
                    .into_iter()
                    .map(|n| n.label)
                    .chain(
                        app.dev_log
                            .iter()
                            .map(|e| format!("{} {}", e.title, e.detail)),
                    )
                    .find(|line| line.contains(SAID));
                assert_eq!(elsewhere, None);
            });
            click_in_feed(cx, &app, main, "notification");
            assert_eq!(clipboard(cx).as_deref(), Some("mine"));
            click_in_feed(cx, &app, main, "notification copy");
            assert_eq!(clipboard(cx).as_deref(), Some(SAID));
        });
    }
}

#[test]
fn what_you_say_goes_to_the_agent_you_picked_after_yours_ended() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [picked, yours] = side_by_side(cx, &app, main);
        let before = picked.session.input_rev();
        let pick = |cx: &mut TestAppContext| {
            end(cx, &app, &yours);
            cx.run_until_parked();
            cx.update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| app.focus_instance(picked.iid, window, cx))
            })
            .unwrap();
        };
        dictate(cx, &app, main, pick, |_| {});
        assert_ne!(picked.session.input_rev(), before, "the words went nowhere");
    });
}

/// It is still there in its own window, and only the one you typed in meanwhile
/// ended.
#[test]
fn what_you_say_to_an_agent_you_popped_out_still_gets_there() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [typed_in, yours] = side_by_side(cx, &app, main);
        let before = yours.session.input_rev();
        let speaking = |cx: &mut TestAppContext| {
            pop_out(cx, &app, main, yours.iid);
            to_front(cx, main);
            assert_eq!(focused(cx, main), Some(typed_in.keyboard.clone()));
            end(cx, &app, &typed_in);
        };
        dictate(cx, &app, main, speaking, |_| {});
        assert_ne!(yours.session.input_rev(), before, "the words went nowhere");
    });
}

/// Its pane stays, to show why it ended, and nobody reads what goes there.
#[test]
fn what_you_say_to_a_pane_whose_program_ended_waits_in_the_feed() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [_, yours] = side_by_side(cx, &app, main);
        app.update(cx, |app, _| app._status_timer = gpui::Task::ready(()));
        let ends = |cx: &mut TestAppContext| {
            yours.session.kill();
            let deadline = Instant::now() + Duration::from_secs(20);
            let exited = |cx: &TestAppContext| {
                app.read_with(cx, |app, cx| app.terminals[&yours.iid].read(cx).exited())
            };
            while !exited(cx) {
                assert!(Instant::now() < deadline, "its program didn't end");
                cx.executor().advance_clock(Duration::from_millis(10));
                cx.run_until_parked();
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        dictate(cx, &app, main, ends, |_| {});
        click_in_feed(cx, &app, main, "notification copy");
        assert_eq!(clipboard(cx).as_deref(), Some(SAID));
    });
}

/// You went on to a file, and that isn't an agent.
#[test]
fn what_you_say_while_no_agent_is_active_waits_in_the_feed() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let panes = side_by_side(cx, &app, main);
        let received = || panes.each_ref().map(|on| on.session.input_rev());
        let before = received();
        let read_a_file = |cx: &mut TestAppContext| {
            cx.update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| {
                    let path = Some(text_file(app, panes[1].pid, "notes.txt"));
                    let beside = ResourceOrigin::Pane(panes[1].iid);
                    let focus = OpenFocus::Focus;
                    app.open_editor_at(panes[1].pid, path, beside, focus, window, cx)
                })
            })
            .unwrap()
            .expect("the file opens");
        };
        dictate(cx, &app, main, read_a_file, |_| {});
        assert_eq!(received(), before, "an agent got them");
        let title = app.read_with(cx, |app, _| {
            app.notifications.last().map(|n| n.title.clone())
        });
        assert_eq!(title.as_deref(), Some("No agent was active for your words"));
        click_in_feed(cx, &app, main, "notification copy");
        assert_eq!(clipboard(cx).as_deref(), Some(SAID));
    });
}

/// You type somewhere else by the time the words come: in a search, which you may
/// have opened before you stopped, or in the agent beside it.
#[test]
fn what_you_say_leaves_the_keyboard_where_you_type() {
    let mut took = Vec::new();
    for place in ["a search you stopped in", "a search", "another agent"] {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let [other, yours] = side_by_side(cx, &app, main);
            let received = || [&other, &yours].map(|on| on.session.input_rev());
            let before = received();
            let go = |cx: &mut TestAppContext| {
                if place == "another agent" {
                    cx.update_window(main, |_, window, cx| {
                        app.update(cx, |app, cx| app.focus_instance(other.iid, window, cx))
                    })
                    .unwrap();
                } else {
                    cx.simulate_keystrokes(main, "ctrl-shift-f");
                }
            };
            if place == "a search you stopped in" {
                dictate(cx, &app, main, go, |_| {});
            } else {
                dictate(cx, &app, main, |_| {}, go);
            }
            let words = received();
            assert_eq!(words[0], before[0], "another agent got the words");
            assert_ne!(words[1], before[1], "the words went nowhere");
            cx.simulate_keystrokes(main, "x enter");
            if received()[1] != words[1] {
                took.push(place);
            }
        });
    }
    assert!(took.is_empty(), "the agent got what was typed in {took:?}");
}

/// Its project has a window of its own, and you stop there with the shortcut. Only
/// starting a dictation brings the main window to the front.
#[test]
fn stopping_in_the_agents_own_window_leaves_you_there() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [_, yours] = two_terminals(cx, &app, main);
        let before = yours.session.input_rev();
        record(cx, &app);
        cx.simulate_keystrokes(yours.window, "ctrl-shift-m");
        assert_ne!(yours.session.input_rev(), before, "the words went nowhere");
        let front = app.read_with(cx, |app, _| app.window_in_front());
        assert!(front == Some(yours.window), "another window came forward");
        assert_eq!(focused(cx, yours.window), Some(yours.keyboard));
    });
}
