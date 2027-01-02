//! Exercise the drawn rows and the shortcuts, including while sorting is held.
use super::{Modifiers, MouseButton, Pixels, Point, Sidebar, Uuid, point, px, with_app};

impl Sidebar<'_> {
    #[track_caller]
    fn above(&mut self, first: Uuid, second: Uuid) {
        assert!(self.row(first).unwrap().top() < self.row(second).unwrap().top());
    }

    fn start(&mut self, pane: Uuid) {
        self.change(|app, _| {
            app.note_user_start(pane);
            app.collect_moves();
        });
    }

    fn drag_row_to(&mut self, pane: Uuid, to: Point<Pixels>) {
        let from = self.row(pane).unwrap().center();
        let (left, none) = (MouseButton::Left, Modifiers::none());
        let along = |x| point(from.x + px(x), from.y);
        self.cx.simulate_mouse_move(from, None, none);
        self.cx.simulate_mouse_down(from, left, none);
        self.cx.simulate_mouse_move(along(12.), left, none);
        self.settle();
        assert!(self.cx.update(|_, cx| cx.has_active_drag()));
        self.cx.simulate_mouse_move(along(24.), left, none);
        self.cx.simulate_mouse_move(to, left, none);
        self.cx.simulate_mouse_up(to, left, none);
        assert!(!self.cx.update(|_, cx| cx.has_active_drag()));
    }

    fn leave(&mut self) {
        let view = self.view();
        let out = point(view.right() + px(30.), view.center().y);
        self.cx.simulate_mouse_move(out, None, Modifiers::none());
    }
}

#[test]
fn next_attention_finds_a_saved_unread_reply_in_an_unopened_project() {
    with_app(|cx, main, fx| {
        let mut sidebar = Sidebar::new(cx, main);
        let (other, panes) = sidebar.project("unopened", 2);
        let unread = panes[1];
        main.update(&mut sidebar.cx, |app, window, cx| {
            // Saved literal commands stay stopped even on project selection.
            for id in panes {
                let pane = app.workspace.instance_mut(id).unwrap();
                pane.literal_argv = true;
                pane.activity.completed_at = Some(500);
                if id != unread {
                    pane.activity.last_attended_at = Some(600);
                }
            }
            assert_eq!(app.workspace.active_project, Some(fx.pid));
            assert!(!app.terminals.contains_key(&unread));
            app.focus_attention(window, cx);
            assert_eq!(app.workspace.active_project, Some(other));
            assert_eq!(app.active_instance, Some(unread));
        });
    });
}

#[test]
fn stopped_rows_use_last_work_and_hold_until_the_pointer_leaves() {
    with_app(|cx, main, _| {
        let mut sidebar = Sidebar::new(cx, main);
        let (_, panes) = sidebar.project("stopped", 60);
        let (a, b, c) = (panes[0], panes[1], panes[59]);
        sidebar.settle();
        let at = sidebar.row(a).unwrap().center();
        sidebar.cx.simulate_mouse_move(at, None, Modifiers::none());
        sidebar.change(|app, _| {
            app.workspace
                .instance_mut(b)
                .unwrap()
                .activity
                .work_started_at = Some(300);
            app.workspace.instance_mut(c).unwrap().activity.completed_at = Some(500);
            // When they stop, the later work wins over the order of the starts.
            app.pending_moves
                .lock()
                .unwrap()
                .extend([(a, 100), (b, 200), (c, 150)]);
            app.collect_moves();
        });
        assert_eq!(sidebar.row(a).unwrap().center(), at);
        sidebar.leave();
        sidebar.above(c, b);
        sidebar.above(b, a);
        sidebar.settle();
        assert!(sidebar.row(panes[58]).is_none());
    });
}

#[test]
fn a_changing_title_keeps_the_next_row_under_the_pointer() {
    with_app(|cx, main, _| {
        let mut sidebar = Sidebar::new(cx, main);
        let (_, panes) = sidebar.project("titles", 2);
        let title = |app: &mut super::super::MuxelApp, name: &str| {
            app.workspace.instance_mut(panes[0]).unwrap().custom_name = Some(name.into());
        };
        sidebar.change(|app, _| title(app, "first\nsecond"));
        sidebar.settle();
        let before = sidebar.row(panes[1]).unwrap();
        sidebar
            .cx
            .simulate_mouse_move(before.center(), None, Modifiers::none());
        sidebar.change(|app, _| title(app, "first"));
        assert_eq!(sidebar.row(panes[1]), Some(before));
        sidebar.leave();
        assert!(sidebar.row(panes[1]).unwrap().top() < before.top());
    });
}

#[test]
fn a_spacer_does_not_keep_the_height_of_an_old_title() {
    with_app(|cx, main, _| {
        let mut sidebar = Sidebar::new(cx, main);
        let (_, panes) = sidebar.project("scroll", 100);
        let title = |app: &mut super::super::MuxelApp, name: &str| {
            app.workspace.instance_mut(panes[0]).unwrap().custom_name = Some(name.into());
        };
        sidebar.change(|app, _| title(app, "first\nsecond"));
        sidebar.settle();
        let before = sidebar.row(panes[0]).unwrap();
        let short = sidebar.row(panes[1]).unwrap().size.height;
        assert!(before.size.height > short);
        sidebar
            .cx
            .simulate_mouse_move(before.center(), None, Modifiers::none());
        sidebar.change(|app, _| title(app, "first"));
        assert_eq!(sidebar.row(panes[0]), Some(before));

        sidebar.wheel_to_the_end();
        assert!(sidebar.row(panes[0]).is_none());
        sidebar.leave();
        assert!(sidebar.row(panes[0]).is_none());
        let at = sidebar.view().center();
        sidebar.cx.simulate_mouse_move(at, None, Modifiers::none());
        sidebar.wheel(-100_000.0);
        assert_eq!(sidebar.row(panes[0]).unwrap().size.height, short);
    });
}

#[test]
fn typing_does_not_move_a_row_under_the_pointer() {
    with_app(|cx, main, _| {
        let mut sidebar = Sidebar::new(cx, main);
        let (_, panes) = sidebar.project("typing", 2);
        sidebar.settle();
        let at = sidebar.row(panes[0]).unwrap().center();
        sidebar.cx.simulate_mouse_move(at, None, Modifiers::none());
        sidebar.start(panes[1]);
        sidebar.cx.simulate_keystrokes("a");
        sidebar.settle();
        sidebar.above(panes[0], panes[1]);
        sidebar.leave();
        sidebar.above(panes[1], panes[0]);
    });
}

#[cfg(windows)]
#[test]
fn leaving_the_window_releases_the_list_and_returning_holds_it_again() {
    with_app(|cx, main, _| {
        let mut sidebar = Sidebar::new(cx, main);
        let (_, panes) = sidebar.project("window", 3);
        sidebar.settle();
        let at = sidebar.row(panes[0]).unwrap().center();
        sidebar.cx.simulate_mouse_move(at, None, Modifiers::none());
        let now = chrono::Utc::now().timestamp_millis();
        sidebar.change(|app, _| {
            app.pending_moves.lock().unwrap().insert(panes[1], now - 1);
            app.collect_moves();
        });
        sidebar.above(panes[0], panes[1]);
        // Only a window refresh. No mouse move, exit or focus change.
        sidebar.cx.update(|window, cx| {
            cx.set_global(super::MouseOutside);
            window.refresh();
        });
        sidebar.settle();
        sidebar.above(panes[1], panes[0]);
        sidebar.cx.update(|window, cx| {
            cx.remove_global::<super::MouseOutside>();
            window.refresh();
        });
        sidebar.settle();
        sidebar.cx.simulate_mouse_move(at, None, Modifiers::none());
        sidebar.change(|app, _| {
            app.pending_moves.lock().unwrap().insert(panes[2], now);
            app.collect_moves();
        });
        sidebar.above(panes[1], panes[2]);
        sidebar.leave();
        sidebar.above(panes[2], panes[1]);
    });
}

#[test]
fn releasing_a_hold_includes_the_last_move_before_the_next_tick() {
    with_app(|cx, main, _| {
        let mut sidebar = Sidebar::new(cx, main);
        let (_, panes) = sidebar.project("release", 2);
        sidebar.settle();
        let at = sidebar.row(panes[0]).unwrap().center();
        sidebar.cx.simulate_mouse_move(at, None, Modifiers::none());
        main.update(&mut sidebar.cx, |app, _, _| app.note_user_start(panes[1]));
        sidebar.above(panes[0], panes[1]);
        sidebar.leave();
        sidebar.above(panes[1], panes[0]);
    });
}

#[test]
fn hiding_the_sidebar_releases_the_pointer_hold() {
    with_app(|cx, main, _| {
        let mut sidebar = Sidebar::new(cx, main);
        let (_, panes) = sidebar.project("fullscreen", 2);
        sidebar.settle();
        let at = sidebar.row(panes[0]).unwrap().center();
        sidebar.cx.simulate_mouse_move(at, None, Modifiers::none());
        main.update(&mut sidebar.cx, |app, window, cx| {
            app.toggle_fullscreen(window, cx)
        });
        sidebar.cx.run_until_parked();
        assert!(sidebar.cx.debug_bounds("sidebar").is_none());
        sidebar
            .cx
            .simulate_mouse_move(point(px(500.), px(200.)), None, Modifiers::none());
        main.update(&mut sidebar.cx, |app, window, cx| {
            app.note_user_start(panes[1]);
            app.collect_moves();
            app.toggle_fullscreen(window, cx);
        });
        sidebar.settle();
        sidebar.above(panes[1], panes[0]);
    });
}

#[test]
fn dropping_a_row_outside_the_sidebar_releases_the_order() {
    with_app(|cx, main, _| {
        let mut sidebar = Sidebar::new(cx, main);
        let (_, panes) = sidebar.project("outside", 2);
        sidebar.settle();
        let view = sidebar.view();
        sidebar.drag_row_to(panes[0], point(view.right() + px(80.), view.center().y));
        sidebar.start(panes[1]);
        sidebar.above(panes[1], panes[0]);
    });
}

#[test]
fn a_session_drop_cannot_swap_tabs_behind_the_sorted_rows() {
    with_app(|cx, main, _| {
        let mut sidebar = Sidebar::new(cx, main);
        let (pid, panes) = sidebar.project("drag", 3);
        sidebar.settle();
        let to = sidebar.row(panes[2]).unwrap().center();
        sidebar.drag_row_to(panes[0], to);
        main.update(&mut sidebar.cx, |app, _, _| {
            assert_eq!(app.workspace.project(pid).unwrap().instances(), panes)
        });
        // Pinning really does move a tab. With all three tied, its row follows.
        sidebar.leave();
        main.update(&mut sidebar.cx, |app, _, cx| app.toggle_pin(panes[2], cx));
        sidebar.settle();
        sidebar.above(panes[2], panes[0]);
    });
}

#[test]
fn a_menu_holds_the_rows_even_after_the_pointer_leaves() {
    with_app(|cx, main, _| {
        std::mem::forget(cx.clone()); // The component library retains the last menu.
        let mut sidebar = Sidebar::new(cx, main);
        let (_, panes) = sidebar.project("menu", 2);
        sidebar.settle();
        let at = sidebar.row(panes[0]).unwrap().center();
        let right = MouseButton::Right;
        sidebar.cx.simulate_mouse_down(at, right, Modifiers::none());
        sidebar.cx.simulate_mouse_up(at, right, Modifiers::none());
        sidebar.cx.run_until_parked();
        sidebar.leave();
        sidebar.start(panes[1]);
        sidebar.above(panes[0], panes[1]);
        sidebar.cx.simulate_keystrokes("escape");
        sidebar.cx.run_until_parked();
        sidebar.above(panes[1], panes[0]);
    });
}

#[cfg(windows)]
fn running<const N: usize>(
    sidebar: &mut Sidebar<'_>,
    pid: Uuid,
    ids: [Uuid; N],
) -> [std::sync::Arc<muxel_terminal::TerminalSession>; N] {
    use gpui::AppContext;
    use muxel_terminal::{CommandSpec, TerminalLaunch, TerminalView};
    use std::time::{Duration, Instant};
    let sessions = sidebar.main.update(&mut sidebar.cx, |app, window, cx| {
        app.workspace.active_project = Some(pid);
        ids.map(|id| {
            app.workspace.instance_mut(id).unwrap().program = Some("codex".into());
            let spec = CommandSpec::program(
                "cmd.exe",
                ["/D", "/Q", "/K", "title ready"].map(String::from).to_vec(),
            )
            .with_status_program(Some("codex".into()));
            let launch = TerminalLaunch::spawn(spec, (80, 24)).unwrap();
            let view = cx.new(|cx| TerminalView::new(launch, id, Instant::now(), window, cx));
            let session = view.read(cx).session().clone();
            // A resize makes ConPTY repaint cmd over the injected agent screen.
            session.hold_size(Uuid::new_v4(), 80, 24);
            app.terminals.insert(id, view);
            session
        })
    });
    let deadline = Instant::now() + Duration::from_secs(15);
    while sessions.iter().any(|s| s.title().is_none()) {
        assert!(Instant::now() < deadline);
        // A pane without the keyboard reads its output on GPUI's clock.
        sidebar
            .cx
            .executor()
            .advance_clock(Duration::from_millis(250));
        sidebar.cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    sessions
}

#[cfg(windows)]
#[test]
fn reading_scrollback_keeps_the_question_above_a_newer_move() {
    with_app(|cx, main, _| {
        let mut sidebar = Sidebar::new(cx, main);
        let (pid, panes) = sidebar.project("scroll", 2);
        let [newer, asks] = [panes[0], panes[1]];
        let sessions = running(&mut sidebar, pid, [newer, asks]);
        main.update(&mut sidebar.cx, |app, _, _| {
            app.note_user_start(newer);
            app.collect_moves();
        });
        sidebar.settle();
        sidebar.above(newer, asks);
        let session = &sessions[1];
        std::thread::sleep(std::time::Duration::from_millis(60));
        session.mark_turn_submitted();
        session.process_probe_output("line\r\n".repeat(100).as_bytes());
        session.process_probe_output(
            "\x1b[2J\x1b[H\x1b]7501;state=working\x07› Review\r\n• Publish?\r\n\r\n›\r\n  ? for shortcuts\x1b]7501;state=done\x07".as_bytes(),
        );
        session.clear_bell();
        sidebar.cx.run_until_parked();
        assert!(session.recent_text(24).contains("• Publish?"));
        main.update(&mut sidebar.cx, |app, window, cx| app.tick(window, cx));
        sidebar.settle();
        sidebar.above(asks, newer);
        session.set_display_offset(10);
        main.update(&mut sidebar.cx, |app, window, cx| app.tick(window, cx));
        sidebar.settle();
        assert!(session.grid_metrics().1 > 0);
        assert!(session.recent_text(24).contains("• Publish?"));
        sidebar.above(asks, newer);
        for session in sessions {
            session.kill();
        }
    });
}

#[cfg(windows)]
#[test]
fn questions_queue_inside_their_own_family_and_shortcuts_follow_the_rows() {
    use std::time::Duration;
    with_app(|cx, main, _| {
        let mut sidebar = Sidebar::new(cx, main);
        let (pid, panes) = sidebar.project("agents", 7);
        let [parent, other, worker, older_tab, first_ask, second, stopped]: [Uuid; 7] =
            panes.try_into().unwrap();
        let ids = [parent, other, worker, older_tab, first_ask, second];
        let sessions = running(&mut sidebar, pid, ids);
        main.update(&mut sidebar.cx, |app, _, _| {
            app.workspace
                .instance_mut(stopped)
                .unwrap()
                .activity
                .completed_at = Some(9999);
            for id in ids {
                let pane = app.workspace.instance_mut(id).unwrap();
                pane.opened_by = [worker, second].contains(&id).then_some(parent);
                pane.last_move_at = Some(if id == other {
                    300
                } else if id == parent {
                    200
                } else if id == worker {
                    900
                } else {
                    100
                });
            }
        });
        let ask = |sidebar: &mut Sidebar<'_>, index: usize| {
            std::thread::sleep(Duration::from_millis(60));
            sessions[index].process_probe_output(b"\x1b]7501;state=blocked:kind=permission\x07");
            sessions[index].clear_bell();
            sidebar.cx.run_until_parked();
            main.update(&mut sidebar.cx, |app, window, cx| app.tick(window, cx));
            sidebar.settle();
        };
        // The newest question is earlier in the tab strip.
        ask(&mut sidebar, 4);
        ask(&mut sidebar, 3);
        ask(&mut sidebar, 5);
        main.update(&mut sidebar.cx, |app, window, cx| {
            app.focus_instance(other, window, cx)
        });
        sidebar.settle();
        let top = sidebar.cx.debug_bounds("sidebar-worker-count-1").is_some();
        let order = [first_ask, older_tab, other, parent, second, worker, stopped]
            .map(|id| sidebar.row(id).unwrap().top());
        let next = main.update(&mut sidebar.cx, |app, window, cx| {
            app.focus_sibling(1, window, cx);
            app.active_instance
        });
        let attention = main.update(&mut sidebar.cx, |app, window, cx| {
            app.focus_instance(worker, window, cx);
            app.focus_attention(window, cx);
            app.active_instance
        });
        let after_answer = main.update(&mut sidebar.cx, |app, window, cx| {
            app.terminals[&first_ask]
                .read(cx)
                .decision_card()
                .unwrap()
                .mark_answered();
            app.focus_instance(worker, window, cx);
            app.focus_attention(window, cx);
            app.active_instance
        });
        for session in &sessions {
            session.kill();
        }
        assert!(order.windows(2).all(|pair| pair[0] < pair[1]), "{order:?}");
        assert!(top, "parent counts the worker waiting for me");
        assert_eq!(next, Some(parent));
        assert_eq!(attention, Some(first_ask));
        assert_eq!(after_answer, Some(older_tab));
    });
}
