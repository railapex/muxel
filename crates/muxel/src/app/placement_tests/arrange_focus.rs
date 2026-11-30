use super::{
    MainWindow, MuxelApp, OpenFocus, PaneNode, ResourceOrigin, add_tab, arrange_from_palette,
    click_arrange_undo, live_terminal, pane, project, saved_arrange_layout, secondary_window,
    split, with_app_in_root,
};
use gpui::{Focusable, Modifiers, VisualTestContext, point};
use muxel_core::SplitDirection;

#[test]
fn clicking_arrange_undo_routes_terminal_tab_and_close_to_the_main_project() {
    with_app_in_root(|cx, main| {
        cx.update(|cx| crate::app::install_keybindings(&muxel_core::Settings::default(), cx));
        let pid = project(cx, main.clone(), "main");
        let other_pid = project(cx, main.clone(), "second");
        let secondary = secondary_window(cx, main.clone(), other_pid);
        let (iid, terminal) = main.update_app(cx, |app, window, cx| {
            let (iid, terminal) = live_terminal(app, pid, window, cx);
            app.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(iid));
            pane(app, pid, Some(iid));
            window.activate_window();
            app.focus_instance(iid, window, cx);
            (iid, terminal)
        });
        cx.run_until_parked();
        main.update_app(cx, arrange_from_palette);
        cx.run_until_parked();

        let app = main.app(cx).unwrap();
        let (other_iid, other_terminal, center) = secondary
            .update(cx, |_, window, cx| {
                app.update(cx, |app, cx| {
                    let left = pane(app, other_pid, None);
                    let (iid, terminal) = live_terminal(app, other_pid, window, cx);
                    let layout = &mut app.workspace.project_mut(other_pid).unwrap().layout;
                    assert!(add_tab(layout, left, iid));
                    window.activate_window();
                    cx.notify();
                    let viewport = window.viewport_size();
                    (
                        iid,
                        terminal,
                        point(viewport.width * 0.5, viewport.height * 0.5),
                    )
                })
            })
            .unwrap();
        cx.run_until_parked();
        let mut visual = VisualTestContext::from_window(secondary.into(), cx);
        visual.simulate_click(center, Modifiers::none());
        cx.run_until_parked();
        let second_layout = main.read_app(cx, |app, _| {
            assert_eq!(app.active_instance, Some(other_iid));
            assert_eq!(
                app.workspace
                    .project(other_pid)
                    .unwrap()
                    .last_focused_instance,
                Some(other_iid),
            );
            saved_arrange_layout(app, other_pid)
        });
        main.update_app(cx, |_, window, _| window.activate_window());
        cx.run_until_parked();
        click_arrange_undo(cx, main.clone());

        let primary = terminal.read_with(cx, |view, _| view.session().clone());
        let secondary = other_terminal.read_with(cx, |view, _| view.session().clone());
        let before = (primary.input_rev(), secondary.input_rev());
        cx.simulate_keystrokes(main.handle(), "tab");
        cx.run_until_parked();
        let tab_reached = (
            primary.input_rev() != before.0,
            secondary.input_rev() != before.1,
        );
        cx.dispatch_action(main.handle(), crate::app::ClosePane);
        cx.run_until_parked();
        main.read_app(cx, |app, _| {
            let close_confirm = app.confirm.as_ref().and_then(|confirm| confirm.action.pane_instance());
            let main_close_targeted =
                !app.workspace.project(pid).unwrap().instances().contains(&iid)
                    || close_confirm == Some(iid);
            let secondary_untouched = saved_arrange_layout(app, other_pid) == second_layout
                && app.workspace.project(other_pid).unwrap().last_focused_instance == Some(other_iid)
                && close_confirm != Some(other_iid);
            assert_eq!(
                (tab_reached, main_close_targeted, secondary_untouched),
                ((true, false), true, true),
                "Tab must type into main and Close Pane must leave the second project's front and layout intact",
            );
        });
    });
}

#[test]
fn clicking_arrange_undo_restores_a_browser_address_after_its_tab_is_hidden() {
    with_app_in_root(|cx, main| {
        let pid = project(cx, main.clone(), "repo");
        let (browser, other) = main.update_app(cx, |app, window, cx| {
            let session = pane(app, pid, None);
            let open_browser = |app: &mut MuxelApp,
                                url: &str,
                                window: &mut gpui::Window,
                                cx: &mut gpui::Context<MuxelApp>| {
                app.open_browser_in_project(
                    pid,
                    url.to_string(),
                    ResourceOrigin::Pane(session),
                    None,
                    OpenFocus::Focus,
                    window,
                    cx,
                )
                .unwrap()
            };
            let first = open_browser(app, "https://example.test/first", window, cx);
            let other = open_browser(app, "https://example.test/second", window, cx);
            let mut tree = Some(PaneNode::leaf(session));
            assert!(add_tab(&mut tree, session, first));
            assert!(split(&mut tree, session, SplitDirection::Horizontal, other));
            app.workspace.project_mut(pid).unwrap().layout = tree;
            app.focus_instance(first, window, cx);
            (app.browsers[&first].clone(), other)
        });
        cx.run_until_parked();
        main.update_app(cx, |app, window, cx| {
            browser.update(cx, |browser, cx| {
                browser.type_address_for_test("draft", window, cx)
            });
            arrange_from_palette(app, window, cx);
            app.focus_instance(other, window, cx);
        });
        cx.run_until_parked();
        click_arrange_undo(cx, main.clone());
        cx.simulate_keystrokes(main.handle(), "end x");
        cx.run_until_parked();
        assert_eq!(
            browser.read_with(cx, |view, cx| view.address_for_test(cx)),
            "draftx"
        );
    });
}

#[test]
fn clicking_arrange_undo_replaces_a_closed_file_filter_with_visible_terminal_input() {
    with_app_in_root(|cx, main| {
        cx.update(|cx| crate::app::install_keybindings(&muxel_core::Settings::default(), cx));
        let pid = project(cx, main.clone(), "repo");
        let terminal = main.update_app(cx, |app, window, cx| {
            let (iid, terminal) = live_terminal(app, pid, window, cx);
            app.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(iid));
            pane(app, pid, Some(iid));
            app.toggle_file_browser(pid, window, cx);
            app.focus_instance(iid, window, cx);
            terminal
        });
        cx.run_until_parked();
        main.update_app(cx, |app, window, cx| {
            window.focus(&app.file_browser_input.read(cx).focus_handle(cx), cx);
        });
        cx.simulate_keystrokes(main.handle(), "a");
        main.update_app(cx, |app, window, cx| {
            assert_eq!(app.file_browser_input.read(cx).value().as_str(), "a");
            arrange_from_palette(app, window, cx);
            app.toggle_file_browser(pid, window, cx);
        });
        cx.run_until_parked();
        click_arrange_undo(cx, main.clone());

        let session = terminal.read_with(cx, |view, _| view.session().clone());
        let input = session.input_rev();
        cx.simulate_keystrokes(main.handle(), "tab");
        cx.run_until_parked();
        assert_ne!(
            session.input_rev(),
            input,
            "Tab must reach the visible terminal"
        );
    });
}
