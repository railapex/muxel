//! A pane closed in its own window can come back for a while. Nothing shows up on another
//! computer before it does.

use super::{
    MuxelApp, new_pane_tests::Row, recoverable_close::CLOSE_GRACE, remote_editor_tests::with_app,
};
use gpui::{TestAppContext, WindowHandle};
use muxel_core::{PaneNode, SplitDirection, add_tab_at, split_beside};
use std::time::{Duration, Instant};

impl Row {
    /// All four panes are docked.
    fn docked_here(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) -> Self {
        let row = Self::open(cx, window);
        window
            .update(cx, |app, _, _| {
                row.dock_second(&mut app.workspace.project_mut(row.pid).unwrap().layout);
            })
            .unwrap();
        row
    }

    /// The second pane is in its own window.
    fn popped_out(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) -> Self {
        let row = Self::docked_here(cx, window);
        row.pop_out(cx, window);
        row
    }

    fn pop_out(&self, cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) {
        window
            .update(cx, |app, window, cx| {
                app.pop_out_instance(self.panes[1], window, cx);
                assert!(app.popouts.contains_key(&self.panes[1]));
            })
            .unwrap();
    }

    /// Close the second pane, and its window if it has one.
    fn close_second(&self, cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) {
        window
            .update(cx, |app, _, cx| {
                // What the window's own close button does.
                app.request_close_instance(self.panes[1], cx);
            })
            .unwrap();
        cx.run_until_parked();
        window
            .read_with(cx, |app, _| {
                assert!(app.is_closing(self.panes[1]));
                assert!(app.popouts.is_empty());
            })
            .unwrap();
    }

    fn undo(&self, cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) {
        window
            .update(cx, |app, window, cx| {
                let close = app.close_groups.last().expect("it can be undone").id;
                app.undo_close(close, window, cx);
                assert!(self.goes_on(app, cx), "it's another program now");
            })
            .unwrap();
    }

    /// The time to undo is up. muxel looks at the shared layout first.
    fn time_is_up(&self, cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) {
        for look_first in [true, false] {
            window
                .update(cx, |app, _, cx| {
                    let later = Instant::now() + CLOSE_GRACE + Duration::from_secs(1);
                    app.expire_closes(later, cx);
                })
                .unwrap();
            if look_first {
                self.look(cx, window);
            }
        }
    }
}

/// The other computer would start a program for it, and lose that again when the time is up.
#[test]
fn a_pane_that_is_not_shared_stays_so_until_undo() {
    for (own_window, undone) in [(true, true), (true, false), (false, true), (false, false)] {
        with_app(|cx, window| {
            let row = Row::open(cx, window);
            let shared = row.share(cx, window);
            let docked = [row.panes[0], row.panes[2], row.panes[3]];
            assert_eq!(row.listed(&shared), docked);
            // It's new, and not shared yet.
            window
                .update(cx, |app, _, _| {
                    row.dock_second(&mut app.workspace.project_mut(row.pid).unwrap().layout);
                })
                .unwrap();
            if own_window {
                row.pop_out(cx, window);
            }

            row.close_second(cx, window);
            let now = row.share(cx, window);
            assert_eq!(row.listed(&now), docked, "it can still be undone");
            window
                .read_with(cx, |app, _| {
                    // If muxel ends before the countdown does, this is what it has saved.
                    let saved = app.workspace_with_closes_restored();
                    let saved = saved.project(row.pid).unwrap().instances();
                    assert_eq!(saved, row.panes);
                })
                .unwrap();

            if undone {
                row.undo(cx, window);
                let shared = row.share(cx, window);
                assert_eq!(row.listed(&shared), row.panes);
            } else {
                row.time_is_up(cx, window);
                window
                    .read_with(cx, |app, _| {
                        assert!(app.workspace.instance(row.panes[1]).is_none());
                    })
                    .unwrap();
                let shared = row.share(cx, window);
                assert_eq!(row.listed(&shared), docked);
            }
        });
    }
}

/// Closed right after it went into its own window. The other computer still has it docked,
/// with a program of its own.
#[test]
fn a_pane_that_is_still_shared_stays_so_until_its_close_is_final() {
    for undone in [true, false] {
        with_app(|cx, window| {
            let row = Row::docked_here(cx, window);
            row.share(cx, window);
            row.pop_out(cx, window);
            row.close_second(cx, window);
            let shared = row.share(cx, window);
            assert_eq!(
                row.listed(&shared),
                row.panes,
                "its program would end there"
            );

            let mut left = row.panes.to_vec();
            if undone {
                row.undo(cx, window);
            } else {
                row.time_is_up(cx, window);
                left.remove(1);
            }
            let shared = row.share(cx, window);
            assert_eq!(row.listed(&shared), left);
        });
    }
}

/// The layout without it is being saved while its window closes.
#[test]
fn a_pane_that_is_just_leaving_the_shared_layout_is_added_only_by_undo() {
    with_app(|cx, window| {
        let row = Row::docked_here(cx, window);
        row.share(cx, window);
        row.pop_out(cx, window);
        window
            .update(cx, |app, window, cx| {
                app.push_remote_layout_now(row.pid, window, cx);
                assert!(app.remote_push_inflight.contains(&row.pid));
                app.request_close_instance(row.panes[1], cx);
            })
            .unwrap();
        cx.run_until_parked();
        let shared = row.share(cx, window);
        let docked = [row.panes[0], row.panes[2], row.panes[3]];
        assert_eq!(row.listed(&shared), docked);

        row.undo(cx, window);
        let shared = row.share(cx, window);
        assert_eq!(row.listed(&shared), row.panes);
    });
}

/// Closed together with a docked pane. The other computer closes the one before or after it,
/// and that comes in while both can come back, or right after they did.
fn a_layout_comes_in(undone_first: bool) {
    for gone in [0, 2] {
        with_app(|cx, window| {
            let row = Row::popped_out(cx, window);
            row.share(cx, window);
            window
                .update(cx, |app, _, cx| {
                    let both = vec![(row.panes[1], true), (row.panes[3], true)];
                    app.hold_closes(both, None, cx).unwrap();
                })
                .unwrap();
            cx.run_until_parked();
            row.closes_there(row.panes[gone]);
            if undone_first {
                row.undo(cx, window);
                row.look(cx, window);
            } else {
                row.look(cx, window);
                row.undo(cx, window);
            }
            window
                .read_with(cx, |app, cx| {
                    let mut left = row.panes.to_vec();
                    left.remove(gone);
                    assert_eq!(row.docked(app), left);
                    assert!(row.goes_on(app, cx));
                })
                .unwrap();
        });
    }
}

#[test]
fn undo_works_after_a_layout_from_another_computer() {
    a_layout_comes_in(false);
}

#[test]
fn an_undone_close_stays_undone_when_a_layout_comes_in() {
    a_layout_comes_in(true);
}

/// Another computer can still have it docked, or dock it while it's closing. That layout
/// comes in by itself, or with **Reconnect**, which takes all of it. If this computer has a
/// newer change, only the pane comes in.
#[test]
fn a_pane_docked_on_another_computer_comes_back_once() {
    for comes_in in [
        "before",
        "by itself",
        "with Reconnect",
        "with a newer change",
    ] {
        with_app(|cx, window| {
            let row = Row::popped_out(cx, window);
            row.share(cx, window);
            let [first, second, third, fourth] = row.panes;
            let mut place = [first, third, second, fourth];
            let pane = window
                .read_with(cx, |app, _| app.workspace.instance(second).cloned())
                .unwrap();
            row.changes_there(|layout| {
                let beside = SplitDirection::Horizontal;
                assert!(split_beside(
                    &mut layout.layout,
                    third,
                    beside,
                    second,
                    false
                ));
                layout.instances.extend(pane);
            });
            if comes_in == "before" {
                row.look(cx, window);
            }
            row.close_second(cx, window);
            match comes_in {
                "by itself" => row.look(cx, window),
                "with Reconnect" => row.reconnect(cx, window),
                "with a newer change" => {
                    window
                        .update(cx, |app, _, _| row.changes_here(app))
                        .unwrap();
                    row.share(cx, window);
                    // It opens beside the last one then.
                    place = [first, third, fourth, second];
                }
                _ => {}
            }
            let closing = window
                .read_with(cx, |app, _| {
                    assert!(app.is_closing(second));
                    let shared = app.sync_capture(row.pid, 1).unwrap().layout.unwrap();
                    (row.docked(app), shared.collect_instances())
                })
                .unwrap();

            row.undo(cx, window);
            window
                .read_with(cx, |app, _| {
                    assert_eq!(row.docked(app), place, "{comes_in}");
                    let listed = app.workspace.instances.iter().map(|pane| pane.id);
                    let listed = listed.filter(|pane| *pane == second).count();
                    assert_eq!(listed, 1, "{comes_in}");
                })
                .unwrap();
            assert_eq!(closing.0, [first, third, fourth], "{comes_in}");
            assert_eq!(closing.1, place, "{comes_in}");
        });
    }
}

/// The other computer reads only every few seconds. It can see that the pane had left when it's
/// already back here. What ran there goes on all the same.
#[test]
fn a_program_on_another_computer_goes_on_until_undo_arrives_there() {
    with_app(|cx, window| {
        let row = Row::docked_here(cx, window);
        let before = row.share(cx, window);
        row.pop_out(cx, window);
        let left = row.share(cx, window);
        row.close_second(cx, window);
        assert_eq!(row.share(cx, window), left);
        row.undo(cx, window);
        let back = row.share(cx, window);

        // From here on this is the other computer, which has read the first one.
        window
            .update(cx, |app, _, _| {
                let read = row.read(&before).content_key();
                app.remember_layout_synced(row.pid, read);
            })
            .unwrap();
        for (later, shared) in (1..).zip([left, back]) {
            row.changes_there(|layout| {
                *layout = row.read(&shared);
                layout.updated_at = u64::from(u32::MAX) + 10 * later;
            });
            row.look(cx, window);
            window
                .read_with(cx, |app, cx| {
                    assert_eq!(row.docked(app), row.panes, "{later}");
                    assert!(row.goes_on(app, cx), "{later}");
                    // The mark goes once the pane is shared again.
                    assert_eq!(app.is_only_here(row.panes[1]), later == 1, "{later}");
                })
                .unwrap();
        }
    });
}

/// One of three tabs, and the one after it is closed before it comes back.
#[test]
fn undo_brings_a_tab_back_to_the_others() {
    with_app(|cx, window| {
        let row = Row::open(cx, window);
        let [first, second, third, _] = row.panes;
        window
            .update(cx, |app, window, cx| {
                let mut tabs = Some(PaneNode::leaf(first));
                assert!(add_tab_at(&mut tabs, first, second, 1));
                assert!(add_tab_at(&mut tabs, first, third, 2));
                app.workspace.project_mut(row.pid).unwrap().layout = tabs;
                app.pop_out_instance(second, window, cx);
            })
            .unwrap();
        row.close_second(cx, window);
        window
            .update(cx, |app, _, cx| app.close_pane(third, "close", false, cx))
            .unwrap();
        row.undo(cx, window);
        window
            .read_with(cx, |app, _| {
                let layout = app.workspace.project(row.pid).unwrap().layout.as_ref();
                let tabs = layout.unwrap().tab_group(second).unwrap();
                assert_eq!(tabs, [first, second]);
            })
            .unwrap();
    });
}
