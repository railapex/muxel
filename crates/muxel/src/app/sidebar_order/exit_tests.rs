use super::MuxelApp;
use crate::theme;
use gpui::{
    ExternalPaths, FileDropEvent, Modifiers, MouseExitEvent, TestAppContext, VisualTestContext,
    WindowVisibility,
};
use uuid::Uuid;

fn check_exit(leave: impl FnOnce(&mut VisualTestContext, MouseExitEvent)) {
    // Use the app directly. A gpui-component Root needs a native NSView on macOS.
    let root = std::env::temp_dir().join(format!("muxel-sidebar-exit-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let _storage = muxel_store::test_support::set_root(root.clone());
    let mut cx = TestAppContext::single();
    cx.update(|cx| {
        gpui_component::init(cx);
        theme::register_bundled_themes(cx);
        cx.set_global(theme::UiScale(1.0));
        cx.set_global(theme::UiFontSize(14.0));
        theme::apply_initial_theme("", cx);
    });
    let main = cx.add_window(|window, cx| {
        let mut app = MuxelApp::new(window, cx);
        app.show_terms = false;
        app.show_workspace_selector = false;
        app.current_workspace = Some(Uuid::new_v4());
        app.sidebar_collapsed = false;
        app.focus_handle.focus(window, cx);
        app
    });
    let mut visual = VisualTestContext::from_window(main.into(), &cx);
    let held = || {
        main.read_with(&cx, |app, _| app.sidebar_order.holding)
            .unwrap()
    };
    visual.run_until_parked();
    let at = visual.debug_bounds("sidebar").unwrap().center();
    visual.simulate_mouse_move(at, None, Modifiers::none());
    assert!(held());
    leave(
        &mut visual,
        MouseExitEvent {
            position: at,
            ..Default::default()
        },
    );
    assert!(!held(), "release must not depend on another draw");
    if visual.update(|window, _| !window.is_visible()) {
        visual.simulate_visibility_change(WindowVisibility::Visible);
    }
    visual.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("sidebar").unwrap().contains(&at));
    assert!(!held(), "a draw reused the last position inside the list");
    visual.simulate_mouse_move(at, None, Modifiers::none());
    assert!(held(), "a real move can return to the same position");
    drop(visual);
    drop(cx);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_redraw_after_mouse_exit_does_not_hold_the_sidebar_again() {
    check_exit(|visual, exit| visual.simulate_event(exit));
}

#[test]
fn hiding_the_window_releases_the_sidebar_before_another_frame() {
    check_exit(|visual, _| visual.simulate_visibility_change(WindowVisibility::Hidden));
}

#[test]
fn dragging_a_file_out_of_the_window_releases_the_sidebar() {
    check_exit(|visual, exit| {
        let position = exit.position;
        visual.simulate_event(exit);
        visual.simulate_event(FileDropEvent::Entered {
            position,
            paths: ExternalPaths(vec!["notes.txt".into()].into()),
        });
        assert!(visual.update(|_, cx| cx.has_active_drag()));
        visual.simulate_event(FileDropEvent::Exited);
    });
}

#[test]
fn showing_the_sidebar_after_an_exit_waits_for_a_real_move() {
    use super::super::ToggleSidebar;
    check_exit(|visual, exit| {
        visual.dispatch_action(ToggleSidebar);
        assert!(visual.debug_bounds("sidebar").is_none());
        visual.simulate_event(exit);
        visual.dispatch_action(ToggleSidebar);
    });
}
