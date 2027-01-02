use super::MuxelApp;
use crate::theme;
use gpui::{Modifiers, MouseExitEvent, TestAppContext, VisualTestContext, point, px};
use uuid::Uuid;

#[test]
fn a_redraw_after_mouse_exit_does_not_hold_the_sidebar_again() {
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
    visual.simulate_event(MouseExitEvent {
        position: at,
        ..Default::default()
    });
    visual.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
    visual.run_until_parked();
    assert!(!held(), "a draw reused the last position inside the list");
    visual.simulate_mouse_move(at, None, Modifiers::none());
    assert!(!held(), "the position has not changed");
    visual.simulate_mouse_move(at + point(px(0.), px(1.)), None, Modifiers::none());
    assert!(
        held(),
        "a real move within the same list must hold it again"
    );
    drop(visual);
    drop(cx);
    let _ = std::fs::remove_dir_all(root);
}
