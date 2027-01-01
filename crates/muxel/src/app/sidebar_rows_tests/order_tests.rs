//! Exercise the drawn rows and the shortcuts, including while sorting is held.
use super::{Modifiers, MouseButton, Sidebar, Uuid, point, px, with_app};

impl Sidebar<'_> {
    fn above(&mut self, first: Uuid, second: Uuid) {
        assert!(self.row(first).unwrap().top() < self.row(second).unwrap().top());
    }

    fn leave(&mut self) {
        let view = self.view();
        self.cx.simulate_mouse_move(
            point(view.right() + px(30.), view.center().y),
            None,
            Modifiers::none(),
        );
        self.cx.run_until_parked();
    }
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
            app.workspace.instance_mut(a).unwrap().last_move_at = Some(100);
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
fn a_session_drop_cannot_swap_tabs_behind_the_sorted_rows() {
    with_app(|cx, main, _| {
        let mut sidebar = Sidebar::new(cx, main);
        let (pid, panes) = sidebar.project("drag", 3);
        sidebar.settle();
        let from = sidebar.row(panes[0]).unwrap().center();
        let to = sidebar.row(panes[2]).unwrap().center();
        let left = MouseButton::Left;
        let none = Modifiers::none();
        sidebar.cx.simulate_mouse_down(from, left, none);
        sidebar
            .cx
            .simulate_mouse_move(point(from.x + px(12.), from.y), left, none);
        sidebar.cx.simulate_mouse_move(to, left, none);
        sidebar.cx.simulate_mouse_up(to, left, none);
        main.update(&mut sidebar.cx, |app, _, _| {
            assert_eq!(app.workspace.project(pid).unwrap().instances(), panes)
        });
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
        sidebar
            .cx
            .simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
        sidebar
            .cx
            .simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
        sidebar.cx.run_until_parked();
        sidebar.leave();
        sidebar.change(|app, _| {
            app.workspace
                .instance_mut(panes[1])
                .unwrap()
                .activity
                .completed_at = Some(900)
        });
        sidebar.above(panes[0], panes[1]);
        sidebar.cx.simulate_keystrokes("escape");
        sidebar.cx.run_until_parked();
        sidebar.above(panes[1], panes[0]);
    });
}

#[cfg(windows)]
#[test]
fn questions_queue_inside_their_own_family_and_shortcuts_follow_the_rows() {
    use gpui::AppContext;
    use muxel_terminal::{CommandSpec, TerminalLaunch, TerminalView};
    use std::time::{Duration, Instant};
    with_app(|cx, main, _| {
        let mut sidebar = Sidebar::new(cx, main);
        let (pid, panes) = sidebar.project("agents", 7);
        let [parent, other, worker, older_tab, first_ask, second, stopped]: [Uuid; 7] =
            panes.try_into().unwrap();
        let sessions = main.update(&mut sidebar.cx, |app, window, cx| {
            app.workspace.active_project = Some(pid);
            app.workspace
                .instance_mut(stopped)
                .unwrap()
                .activity
                .completed_at = Some(9999);
            [parent, other, worker, older_tab, first_ask, second].map(|id| {
                let pane = app.workspace.instance_mut(id).unwrap();
                pane.program = Some("codex".into());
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
                let spec = CommandSpec::program(
                    "cmd.exe",
                    ["/D", "/Q", "/K", "title ready"].map(String::from).to_vec(),
                )
                .with_status_program(Some("codex".into()));
                let launch = TerminalLaunch::spawn(spec, (80, 24)).unwrap();
                let view = cx.new(|cx| TerminalView::new(launch, id, Instant::now(), window, cx));
                let session = view.read(cx).session().clone();
                app.terminals.insert(id, view);
                session
            })
        });
        let deadline = Instant::now() + Duration::from_secs(15);
        while sessions.iter().any(|s| s.title().is_none()) {
            assert!(Instant::now() < deadline);
            sidebar.cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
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
        for session in &sessions {
            session.kill();
        }
        assert!(order.windows(2).all(|pair| pair[0] < pair[1]), "{order:?}");
        assert!(top, "parent counts the worker waiting for me");
        assert_eq!(next, Some(parent));
        assert_eq!(attention, Some(first_ask));
    });
}
