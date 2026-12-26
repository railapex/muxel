//! What you dictate is for the agent you spoke to, or for another one you picked
//! while you spoke. If yours can't get the words, no other does. They wait in the
//! feed.

use super::super::popout_lifecycle_tests::with_visual_app;
use super::super::{NotifKind, OpenFocus, ResourceOrigin};
use super::{
    MuxelApp, OnTerminal, SttState, dock, focused, live_terminal, pop_out, side_by_side, text_file,
    to_front, two_terminals,
};
use crate::stt::Recording;
use gpui::{
    AnyWindowHandle, App, AppContext, ClipboardItem, Entity, Modifiers, TestAppContext,
    VisualTestContext,
};
use muxel_core::{PaneNode, Project, RemoteLayout, TerminalLaunchReason, remove};
use std::time::{Duration, Instant};

const SAID: &str = "pick up some milk";

/// Start a dictation that hears `recording`, without the microphone.
fn record(cx: &mut TestAppContext, app: &Entity<MuxelApp>, recording: Recording) {
    app.update(cx, |app, cx| {
        let kind = super::super::pending_input::PendingKind::Dictation;
        let pending = app.pending_inputs.begin(kind, None).unwrap();
        app.keep_recording(recording, pending, cx);
        cx.notify();
    });
    cx.run_until_parked();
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
    record(cx, app, Recording::saying(SAID));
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

/// Let `app` run until `done`.
fn wait_until(
    cx: &mut TestAppContext,
    app: &Entity<MuxelApp>,
    done: impl Fn(&MuxelApp, &App) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !app.read_with(cx, |app, cx| done(app, cx)) {
        assert!(Instant::now() < deadline, "it never got there");
        cx.executor().advance_clock(Duration::from_millis(10));
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Its program ends, and its pane stays to show why.
fn crash(cx: &mut TestAppContext, app: &Entity<MuxelApp>, on: &OnTerminal) {
    app.update(cx, |app, _| app._status_timer = gpui::Task::ready(()));
    on.session.kill();
    wait_until(cx, app, |app, cx| app.terminals[&on.iid].read(cx).exited());
}

/// Its program ends, and starts again.
fn start_again(cx: &mut TestAppContext, app: &Entity<MuxelApp>, on: &OnTerminal) {
    on.session.kill();
    cx.update_window(on.window, |_, window, cx| {
        app.update(cx, |app, cx| {
            app._status_timer = gpui::Task::ready(());
            app.terminals.remove(&on.iid);
            app.spawn_terminal_deferred(on.iid, TerminalLaunchReason::Recovery, window, cx);
        })
    })
    .unwrap();
}

/// New Project on a folder where another machine works in the agent `on`.
fn open_its_folder(cx: &mut TestAppContext, app: &Entity<MuxelApp>, on: &OnTerminal) {
    cx.update_window(on.window, |_, window, cx| {
        app.update(cx, |app, cx| {
            let beside = app.workspace.project_mut(on.pid).unwrap();
            let folder = beside.root_path.join("saved");
            remove(&mut beside.layout, on.iid);
            let mut saved = Project::new("saved", folder.clone());
            saved.layout = Some(PaneNode::leaf(on.iid));
            let saved = RemoteLayout::capture(&saved, &app.workspace, u64::MAX / 2);
            app.workspace.remove_instance_meta(on.iid);
            std::fs::create_dir_all(folder.join(".muxel")).unwrap();
            std::fs::write(folder.join(".muxel/workspace.json"), saved.to_json()).unwrap();
            app.use_tmux = true;
            app.create_project_at(folder, "saved".into(), window, cx);
            app.use_tmux = false;
        })
    })
    .unwrap();
    cx.run_until_parked();
}

/// Pick the agent `on`, as a click in its pane does.
fn pick(cx: &mut TestAppContext, app: &Entity<MuxelApp>, on: &OnTerminal) {
    cx.update_window(on.window, |_, window, cx| {
        app.update(cx, |app, cx| app.focus_instance(on.iid, window, cx))
    })
    .unwrap();
    cx.run_until_parked();
}

/// Open a file beside `on`, and go on in it.
fn read_a_file(cx: &mut TestAppContext, app: &Entity<MuxelApp>, on: &OnTerminal) {
    cx.update_window(on.window, |_, window, cx| {
        app.update(cx, |app, cx| {
            let path = Some(text_file(app, on.pid, "notes.txt"));
            let beside = ResourceOrigin::Pane(on.iid);
            app.open_editor_at(on.pid, path, beside, OpenFocus::Focus, window, cx)
        })
    })
    .unwrap()
    .expect("the file opens");
    cx.run_until_parked();
}

/// Click what is drawn as `name`.
fn click(cx: &mut TestAppContext, window: AnyWindowHandle, name: &str) {
    let mut visual = VisualTestContext::from_window(window, cx);
    let drawn = visual.debug_bounds(name.to_string().leak());
    let drawn = drawn.unwrap_or_else(|| panic!("{name} isn't drawn"));
    visual.simulate_click(drawn.center(), Modifiers::none());
}

/// Click what is drawn as `name` for the newest entry in the feed.
fn click_in_feed(
    cx: &mut TestAppContext,
    app: &Entity<MuxelApp>,
    window: AnyWindowHandle,
    name: &str,
) {
    let entry = app.read_with(cx, |app, _| app.notifications.last().map(|n| n.id));
    let entry = entry.expect("nothing in the feed").simple();
    click(cx, window, &format!("{name} {entry}"));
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

/// The sentence was begun for yours, whatever makes another one active since.
#[test]
fn what_you_say_to_an_agent_that_ended_is_for_no_other_one() {
    let mut got_them = Vec::new();
    for way in ["you closed a search", "you docked it"] {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let [other, yours] = side_by_side(cx, &app, main);
            let popout = (way == "you docked it").then(|| pop_out(cx, &app, main, other.iid));
            to_front(cx, main);
            pick(cx, &app, &yours);
            let before = other.session.input_rev();
            let speaking = |cx: &mut TestAppContext| {
                if way == "you closed a search" {
                    cx.simulate_keystrokes(main, "ctrl-shift-f");
                }
                end(cx, &app, &yours);
                cx.run_until_parked();
                match popout {
                    Some(popout) => dock(cx, &app, main, popout, other.iid),
                    None => cx.simulate_keystrokes(main, "escape"),
                }
                let active = app.read_with(cx, |app, _| app.active_instance);
                assert_eq!(active, Some(other.iid), "{way}");
            };
            dictate(cx, &app, main, speaking, |_| {});
            if other.session.input_rev() != before {
                got_them.push(way);
            }
            let title = app.read_with(cx, |app, _| {
                app.notifications.last().map(|n| n.title.clone())
            });
            let title = title.unwrap_or_default();
            let ended = title.ends_with("ended before your words got there");
            assert!(ended || got_them.contains(&way), "{way}: {title:?}");
        });
    }
    assert!(got_them.is_empty(), "another agent got them: {got_them:?}");
}

#[test]
fn what_you_say_goes_to_the_agent_you_pick_while_you_speak() {
    for ended in [false, true] {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let [picked, yours] = side_by_side(cx, &app, main);
            let received = || [&picked, &yours].map(|on| on.session.input_rev());
            let before = received();
            let speaking = |cx: &mut TestAppContext| {
                if ended {
                    end(cx, &app, &yours);
                }
                pick(cx, &app, &picked);
            };
            dictate(cx, &app, main, speaking, |_| {});
            let after = received();
            assert_ne!(after[0], before[0], "the words went nowhere");
            assert_eq!(after[1], before[1], "the one you left got them");
        });
    }
}

/// The first program that runs in its pane is the one you meant. A shell in the place
/// of one that can't start isn't, and until then the words are for nobody else.
#[test]
fn what_you_say_to_an_agent_that_still_starts_is_for_no_other_one() {
    let mut wrong = Vec::new();
    for (it, kept) in [
        ("runs when you stop", None),
        ("still starts", Some("Picked couldn't take your words")),
        (
            "waits for its host",
            Some("Picked couldn't take your words"),
        ),
        ("can't start", Some("Picked couldn't take your words")),
        (
            "has ended",
            Some("Picked ended before your words got there"),
        ),
    ] {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let [picked, left] = side_by_side(cx, &app, main);
            app.update(cx, |app, _| {
                let instance = app.workspace.instance_mut(picked.iid).unwrap();
                instance.custom_name = Some("Picked".into());
                if it == "can't start" {
                    instance.program = Some("muxel-no-such-program.exe".into());
                }
            });
            let before = left.session.input_rev();
            let mut runs = None;
            let speaking = |cx: &mut TestAppContext| {
                match it {
                    "has ended" => crash(cx, &app, &picked),
                    "waits for its host" => {
                        picked.session.kill();
                        app.update(cx, |app, _| {
                            app._status_timer = gpui::Task::ready(());
                            app.terminals.remove(&picked.iid);
                        });
                    }
                    _ => start_again(cx, &app, &picked),
                }
                pick(cx, &app, &picked);
                let there = app.read_with(cx, |app, _| app.terminals.contains_key(&picked.iid));
                assert_eq!(there, it == "has ended");
                if ["runs when you stop", "can't start"].contains(&it) {
                    wait_until(cx, &app, |app, _| app.terminals.contains_key(&picked.iid));
                    app.read_with(cx, |app, cx| {
                        let view = app.terminals[&picked.iid].read(cx);
                        assert_eq!(view.launch_error().is_some(), it == "can't start");
                        runs = Some((view.session().input_rev(), view.session().clone()));
                    });
                }
            };
            dictate(cx, &app, main, speaking, |_| {});
            if left.session.input_rev() != before {
                wrong.push(format!("the one you left got them: it {it}"));
            }
            if let Some(kept) = kept {
                let title = app.read_with(cx, |app, _| {
                    app.notifications.last().map(|n| n.title.clone())
                });
                if title.as_deref() != Some(kept) {
                    wrong.push(format!("the feed says {title:?}: it {it}"));
                }
            } else {
                let (before, session) = runs.unwrap();
                assert_ne!(session.input_rev(), before, "the words went nowhere");
            }
        });
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// You close it while the words are being transcribed, and bring it back. Nothing is
/// typed in it any more then, but it didn't end.
#[test]
fn what_you_say_to_an_agent_you_closed_and_brought_back_waits_in_the_feed() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [_, yours] = side_by_side(cx, &app, main);
        app.update(cx, |app, _| {
            let instance = app.workspace.instance_mut(yours.iid).unwrap();
            instance.custom_name = Some("Yours".into());
        });
        let transcribing = |cx: &mut TestAppContext| {
            cx.update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| {
                    app.request_close_instance(yours.iid, cx);
                    assert!(app.is_closing(yours.iid));
                    app.undo_latest_close(window, cx);
                    assert!(!app.is_closing(yours.iid));
                })
            })
            .unwrap();
        };
        dictate(cx, &app, main, |_| {}, transcribing);
        let title = app.read_with(cx, |app, _| {
            app.notifications.last().map(|n| n.title.clone())
        });
        assert_eq!(title.as_deref(), Some("Yours couldn't take your words"));
    });
}

/// The bar lies over the pane beside yours, and its button picks nothing there.
#[test]
fn closing_a_bar_with_the_mouse_picks_no_other_agent() {
    for (bar, close) in [
        ("search", "terminal-search-close"),
        ("broadcast", "broadcast-close"),
    ] {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let [yours, below] = side_by_side(cx, &app, main);
            pick(cx, &app, &yours);
            let received = || [&yours, &below].map(|on| on.session.input_rev());
            let before = received();
            let speaking = |cx: &mut TestAppContext| {
                cx.update_window(main, |_, window, cx| {
                    app.update(cx, |app, cx| match bar {
                        "search" => app.open_term_search(window, cx),
                        _ => app.toggle_broadcast(window, cx),
                    })
                })
                .unwrap();
                cx.run_until_parked();
                click(cx, main, close);
            };
            dictate(cx, &app, main, speaking, |_| {});
            let after = received();
            assert_eq!(after[1], before[1], "another agent got them: {bar}");
            assert_ne!(after[0], before[0], "the words went nowhere: {bar}");
            if bar == "search" {
                assert_eq!(focused(cx, main), Some(yours.keyboard.clone()));
            }
        });
    }
}

/// You stop with the mouse. The bar with its Stop lies over the panes, and a click
/// there picks none of them.
#[test]
fn the_button_you_stop_with_picks_no_other_agent() {
    let mut wrong = Vec::new();
    for button in ["toolbar-dictate", "dictation-stop"] {
        for (yours, popped_out) in [(0, false), (1, false), (1, true)] {
            with_visual_app(|app, cx| {
                let main = cx.update(|window, _| window.window_handle());
                let cx: &mut TestAppContext = cx;
                let panes = side_by_side(cx, &app, main);
                pick(cx, &app, &panes[yours]);
                record(cx, &app, Recording::saying(SAID));
                if popped_out {
                    // A click on the toolbar takes the keyboard off the panes.
                    cx.update_window(main, |_, window, cx| {
                        app.update(cx, |app, cx| app.deselect_pane(window, cx))
                    })
                    .unwrap();
                    pop_out(cx, &app, main, panes[yours].iid);
                    to_front(cx, main);
                }
                let received = || panes.each_ref().map(|on| on.session.input_rev());
                let before = received();
                click(cx, main, button);
                cx.run_until_parked();
                let after = received();
                let got = [0, 1].map(|i| after[i] != before[i]);
                if got != [yours == 0, yours == 1] {
                    wrong.push((button, yours, popped_out, got));
                }
            });
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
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

/// Nobody reads what goes to its pane.
#[test]
fn what_you_say_to_a_pane_whose_program_ended_waits_in_the_feed() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [_, yours] = side_by_side(cx, &app, main);
        dictate(cx, &app, main, |cx| crash(cx, &app, &yours), |_| {});
        click_in_feed(cx, &app, main, "notification copy");
        assert_eq!(clipboard(cx).as_deref(), Some(SAID));
    });
}

/// You spoke to the one you picked last. Not even the one you began with gets them.
#[test]
fn what_you_say_to_the_agent_you_picked_is_not_for_the_one_you_left() {
    for crashed in [false, true] {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let [left, picked] = side_by_side(cx, &app, main);
            app.update(cx, |app, _| {
                let instance = app.workspace.instance_mut(picked.iid).unwrap();
                instance.custom_name = Some("Picked".into());
            });
            pick(cx, &app, &left);
            let before = left.session.input_rev();
            let speaking = |cx: &mut TestAppContext| {
                pick(cx, &app, &picked);
                if crashed {
                    crash(cx, &app, &picked);
                } else {
                    cx.simulate_keystrokes(main, "ctrl-shift-f");
                    end(cx, &app, &picked);
                    cx.run_until_parked();
                    cx.simulate_keystrokes(main, "escape");
                }
            };
            dictate(cx, &app, main, speaking, |_| {});
            assert_eq!(left.session.input_rev(), before, "crashed: {crashed}");
            let title = app.read_with(cx, |app, _| {
                app.notifications.last().map(|n| n.title.clone())
            });
            let title = title.as_deref();
            assert_eq!(title, Some("Picked ended before your words got there"));
        });
    }
}

/// As when a saved conversation can't be resumed, and muxel starts a new one in the
/// same pane.
#[test]
fn what_you_say_to_an_agent_is_not_for_the_next_one_in_its_pane() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [_, yours] = side_by_side(cx, &app, main);
        let start_another = |cx: &mut TestAppContext| {
            cx.update_window(main, |_, window, cx| {
                app.update(cx, |app, cx| {
                    let (_, view) = live_terminal(app, yours.pid, window, cx);
                    app.terminals.insert(yours.iid, view.clone());
                    view.read(cx).session().clone()
                })
            })
            .unwrap()
        };
        let mut next = None;
        let speaking = |cx: &mut TestAppContext| {
            let session = start_another(cx);
            next = Some((session.input_rev(), session));
        };
        dictate(cx, &app, main, speaking, |_| {});
        let (before, session) = next.unwrap();
        assert_eq!(session.input_rev(), before, "the next one got them");
        click_in_feed(cx, &app, main, "notification copy");
        assert_eq!(clipboard(cx).as_deref(), Some(SAID));
    });
}

/// Its agent is the active one then. You didn't pick it.
#[test]
fn a_project_that_opens_while_you_speak_gets_none_of_it() {
    for way in ["its own window closed", "New Project on its folder"] {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let closes = way == "its own window closed";
            let [yours, other] = if closes {
                two_terminals(cx, &app, main)
            } else {
                let [other, yours] = side_by_side(cx, &app, main);
                [yours, other]
            };
            to_front(cx, main);
            let received = || [&yours, &other].map(|on| on.session.input_rev());
            let before = received();
            let speaking = |cx: &mut TestAppContext| {
                if closes {
                    cx.update_window(other.window, |_, window, _| window.remove_window())
                        .unwrap();
                    cx.run_until_parked();
                } else {
                    open_its_folder(cx, &app, &other);
                }
                let active = app.read_with(cx, |app, _| app.active_instance);
                assert_eq!(active, Some(other.iid), "{way}");
            };
            dictate(cx, &app, main, speaking, |_| {});
            let after = received();
            assert_eq!(after[1], before[1], "another agent got them: {way}");
            assert_ne!(after[0], before[0], "the words went nowhere: {way}");
        });
    }
}

/// With the wake phrase on you can begin while you are in a file, to say it. These
/// words are something else.
#[test]
fn what_you_say_to_no_agent_waits_in_the_feed() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let panes = side_by_side(cx, &app, main);
        app.update(cx, |app, _| app.settings.stt_wake_command = true);
        read_a_file(cx, &app, &panes[1]);
        let received = || panes.each_ref().map(|on| on.session.input_rev());
        let before = received();
        dictate(cx, &app, main, |_| {}, |_| {});
        assert_eq!(received(), before, "an agent got them");
        let title = app.read_with(cx, |app, _| {
            app.notifications.last().map(|n| n.title.clone())
        });
        assert_eq!(title.as_deref(), Some("No agent was active for your words"));
        click_in_feed(cx, &app, main, "notification copy");
        assert_eq!(clipboard(cx).as_deref(), Some(SAID));
    });
}

/// They are nowhere else.
#[test]
fn newer_entries_leave_your_words_in_the_feed() {
    with_visual_app(|app, cx| {
        let main = cx.update(|window, _| window.window_handle());
        let cx: &mut TestAppContext = cx;
        let [_, yours] = side_by_side(cx, &app, main);
        dictate(cx, &app, main, |cx| end(cx, &app, &yours), |_| {});
        let titles = app.update(cx, |app, _| {
            let words = app.notifications.last().expect("the words are gone").id;
            for i in 0..60 {
                app.add_event(NotifKind::Success, format!("event {i}"), "");
            }
            let kept = app.notifications.iter().filter(|n| n.id == words);
            let kept = kept.count();
            let newer = app.notifications.iter().filter(|n| n.id != words);
            (kept, newer.map(|n| n.title.clone()).collect::<Vec<_>>())
        });
        let newest: Vec<_> = (10..60).map(|i| format!("event {i}")).collect();
        assert_eq!(titles, (1, newest));
    });
}

/// You are somewhere else by the time the words come: in a search or a file, which
/// you may have opened before you stopped, or in the agent beside it. That one can
/// have the keyboard without a pick, as a pane you open does.
#[test]
fn what_you_say_leaves_the_keyboard_where_you_type() {
    let mut took = Vec::new();
    for place in [
        "a search you stopped in",
        "a search you stopped in with the button",
        "a search",
        "a file you stopped in",
        "a page you stopped in",
        "a pane you opened and stopped in",
        "another agent",
    ] {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let [other, yours] = side_by_side(cx, &app, main);
            let received = || [&other, &yours].map(|on| on.session.input_rev());
            let before = received();
            let go = |cx: &mut TestAppContext| match place {
                "another agent" => pick(cx, &app, &other),
                "a pane you opened and stopped in" => {
                    cx.update_window(main, |_, window, cx| {
                        app.update(cx, |app, cx| {
                            app.focus_instance_with_attendance(other.iid, true, window, cx)
                        })
                    })
                    .unwrap();
                }
                "a file you stopped in" => read_a_file(cx, &app, &yours),
                "a page you stopped in" => {
                    let url = "https://example.test/first".to_string();
                    let beside = ResourceOrigin::Pane(yours.iid);
                    let focus = OpenFocus::Focus;
                    cx.update_window(main, |_, window, cx| {
                        app.update(cx, |app, cx| {
                            let pid = yours.pid;
                            app.open_browser_in_project(pid, url, beside, None, focus, window, cx)
                        })
                    })
                    .unwrap()
                    .expect("the page opens");
                }
                _ => cx.simulate_keystrokes(main, "ctrl-shift-f"),
            };
            if place.ends_with("the button") {
                record(cx, &app, Recording::saying(SAID));
                go(cx);
                click(cx, main, "toolbar-dictate");
                cx.run_until_parked();
            } else if place.contains("stopped in") {
                dictate(cx, &app, main, go, |_| {});
            } else {
                dictate(cx, &app, main, |_| {}, go);
            }
            let words = received();
            assert_eq!(words[0], before[0], "another agent got the words: {place}");
            assert_ne!(words[1], before[1], "the words went nowhere: {place}");
            cx.simulate_keystrokes(main, "x enter");
            if received()[1] != words[1] {
                took.push(place);
            }
        });
    }
    assert!(took.is_empty(), "the agent got what was typed in {took:?}");
}

/// Starting a dictation brings the main window to the front, and the words take you
/// back to your agent's window. Where you go yourself while you speak, you stay.
#[test]
fn the_words_take_you_back_only_from_where_the_dictation_took_you() {
    let mut wrong = Vec::new();
    for (place, yours, stop_in) in [
        ("the agent's window", 1, 1),
        ("the main window", 1, 0),
        ("a project you went to in the main window", 1, 0),
        ("another project's window", 0, 1),
    ] {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let panes = two_terminals(cx, &app, main);
            to_front(cx, panes[yours].window);
            let received = || panes.each_ref().map(|on| on.session.input_rev());
            let before = received();
            let speaking = |cx: &mut TestAppContext| {
                to_front(cx, panes[stop_in].window);
                if place.starts_with("a project") {
                    cx.update_window(main, |_, window, cx| {
                        app.update(cx, |app, cx| app.select_project(panes[0].pid, window, cx))
                    })
                    .unwrap();
                }
            };
            dictate(cx, &app, panes[stop_in].window, speaking, |_| {});
            let after = received();
            let got = [0, 1].map(|i| after[i] != before[i]);
            let front = app.read_with(cx, |app, _| app.window_in_front());
            let ends_in = if place.starts_with("a project") { 0 } else { 1 };
            let there = &panes[ends_in];
            let typing = focused(cx, there.window) == Some(there.keyboard.clone());
            if got != [yours == 0, yours == 1] || front != Some(there.window) || !typing {
                wrong.push((place, got, typing));
            }
        });
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// Only the main window says that a dictation failed. It comes to the front for that,
/// unless you are in a file or in another app.
#[test]
fn a_dictation_that_fails_brings_the_main_window_to_the_front() {
    for place in ["the agent", "a file", "another app"] {
        with_visual_app(|app, cx| {
            let main = cx.update(|window, _| window.window_handle());
            let cx: &mut TestAppContext = cx;
            let [_, yours] = two_terminals(cx, &app, main);
            record(cx, &app, Recording::silent());
            if place == "a file" {
                read_a_file(cx, &app, &yours);
            }
            if place == "another app" {
                VisualTestContext::from_window(yours.window, cx).deactivate_window();
            }
            cx.simulate_keystrokes(yours.window, "ctrl-shift-m");
            let (failed, front) = app.read_with(cx, |app, _| {
                let failed = matches!(app.stt_state, SttState::Error { .. });
                (failed, app.window_in_front())
            });
            assert!(failed, "it didn't fail");
            let there = match place {
                "the agent" => Some(main),
                "a file" => Some(yours.window),
                _ => None,
            };
            assert!(front == there, "from {place}");
        });
    }
}
