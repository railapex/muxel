//! An address bar nobody is typing in leaves the window still. gpui-component
//! blinks a caret by notifying its box twice a second, and each of those redraws
//! the whole window, so a blink that outlives focus costs two redraws a second
//! for as long as the page is on screen.

use super::popout_lifecycle_tests::with_visual_app;
use super::{Instance, MuxelApp, OpenFocus, PaneNode, PlacementMode, Project, ResourceOrigin};
use crate::browser::BrowserView;
use gpui::{AppContext, Entity, Focusable, Pixels, Task, VisualTestContext, px, size};
use gpui_component::input::{InputState, MoveToEnd};
use muxel_core::SplitDirection;
use muxel_terminal::{CommandSpec, TerminalLaunch, TerminalView};
use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};
use uuid::Uuid;

struct Fixture {
    app: Entity<MuxelApp>,
    pid: Uuid,
    /// Holds the focus to begin with, in the window the user is on.
    terminal: Uuid,
}

fn with_terminal(run: impl FnOnce(&mut VisualTestContext, &Fixture)) {
    with_visual_app(|app, cx| {
        cx.simulate_resize(size(px(1400.0), px(800.0)));
        let fx = cx.update(|window, cx| {
            // GPUI's TestWindow starts inactive.
            window.activate_window();
            app.update(cx, |state, cx| {
                // Only the address bar may redraw the window while a test counts.
                state._status_timer = Task::ready(());
                state._loop_timer = Task::ready(());
                state._update_timer = Task::ready(());
                state.file_watch = Some(None);
                state.show_terms = false;
                state.show_workspace_selector = false;
                state.use_tmux = false;
                state.use_worktree = false;
                state.current_workspace = Some(Uuid::new_v4());
                state.main_window = Some(window.window_handle());
                let root = muxel_store::data_dir().unwrap().join("project");
                std::fs::create_dir_all(&root).unwrap();
                let pid = state.workspace.add_project(Project::new("cursors", root));
                state.workspace.active_project = Some(pid);
                let mut instance = Instance::shell(pid);
                instance.program = Some("cmd.exe".into());
                instance.args = ["/d", "/q", "/c", "more"].map(String::from).into();
                let terminal = instance.id;
                let spec = CommandSpec::program("cmd.exe", instance.args.clone())
                    .with_markers(vec!["never shown".into()], Vec::new());
                let launch = TerminalLaunch::spawn(spec, (80, 24)).expect("spawn an idle command");
                let view =
                    cx.new(|cx| TerminalView::new(launch, terminal, Instant::now(), window, cx));
                state.workspace.add_instance(instance);
                state.terminals.insert(terminal, view);
                state.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(terminal));
                state.focus_instance(terminal, window, cx);
                cx.notify();
                Fixture {
                    app: app.clone(),
                    pid,
                    terminal,
                }
            })
        });
        // The PTY's first bytes arrive on a real thread.
        for _ in 0..30 {
            std::thread::sleep(Duration::from_millis(10));
            wait(cx, Duration::from_millis(50));
        }
        run(cx, &fx);
    });
}

fn wait(cx: &mut VisualTestContext, time: Duration) {
    cx.executor().advance_clock(time);
    cx.run_until_parked();
}

impl Fixture {
    /// A page drawn beside the terminal, which keeps focus.
    fn page(&self, cx: &mut VisualTestContext, url: &str) -> Entity<BrowserView> {
        let (iid, page) = cx.update(|window, cx| {
            self.app.update(cx, |app, cx| {
                let iid = app
                    .open_browser_in_project(
                        self.pid,
                        url.into(),
                        ResourceOrigin::Pane(self.terminal),
                        Some(PlacementMode::Split(SplitDirection::Horizontal)),
                        OpenFocus::Background,
                        window,
                        cx,
                    )
                    .unwrap();
                (iid, app.browsers[&iid].clone())
            })
        });
        wait(cx, Duration::from_secs(1));
        self.assert_shown(cx, iid);
        page
    }

    fn assert_shown(&self, cx: &mut VisualTestContext, iid: Uuid) {
        cx.update(|_, cx| {
            let shown = self.app.read(cx).shown_layout_tabs();
            assert!(shown.contains(&iid) && shown.contains(&self.terminal));
        });
    }

    fn focus(&self, cx: &mut VisualTestContext, iid: Uuid) {
        cx.update(|window, cx| {
            self.app
                .update(cx, |app, cx| app.focus_instance(iid, window, cx))
        });
        cx.run_until_parked();
    }
}

fn is_focused(cx: &mut VisualTestContext, input: &Entity<InputState>) -> bool {
    cx.update(|window, cx| input.read(cx).focus_handle(cx).is_focused(window))
}

/// What ten seconds with nobody at the keyboard cost: how often `input`
/// notified, and how often the main window drew.
fn ten_idle_seconds(cx: &mut VisualTestContext, input: &Entity<InputState>) -> (usize, usize) {
    // Whatever the last change still owes has a second to finish.
    wait(cx, Duration::from_secs(1));
    let notified = Rc::new(Cell::new(0));
    let count = notified.clone();
    let _watch = cx.update(|_, cx| cx.observe(input, move |_, _| count.set(count.get() + 1)));
    let drawn = || super::MAIN_TEST_RENDERS.with(|count| count.get());
    let before = drawn();
    for _ in 0..100 {
        wait(cx, Duration::from_millis(100));
    }
    (notified.get(), drawn() - before)
}

fn assert_still(cx: &mut VisualTestContext, input: &Entity<InputState>) {
    let (notified, drawn) = ten_idle_seconds(cx, input);
    assert_eq!(
        (notified, drawn),
        (0, 0),
        "in ten idle seconds the box notified {notified} times and the window drew {drawn} times"
    );
}

fn assert_blinks(cx: &mut VisualTestContext, input: &Entity<InputState>) {
    let (notified, drawn) = ten_idle_seconds(cx, input);
    assert!(
        (18..=21).contains(&notified) && (18..=21).contains(&drawn),
        "blinked {notified} times over {drawn} frames"
    );
}

/// Wider than any address bar these tests draw.
fn long_address() -> String {
    format!("https://example.test/{}", "long-path/".repeat(60))
}

/// How far the address is scrolled. Zero shows its start.
fn scrolled(cx: &mut VisualTestContext, input: &Entity<InputState>) -> Pixels {
    input.read_with(cx, |input, _| input.scroll_offset().x)
}

fn click_address(cx: &mut VisualTestContext, page: &Entity<BrowserView>) {
    cx.update(|window, cx| page.update(cx, |page, cx| page.focus_address_for_test(window, cx)));
    cx.run_until_parked();
}

/// The webview reports `url`, as it does for a redirect or a link followed, and
/// the app's tick brings it to the address bar.
fn move_page(cx: &mut VisualTestContext, fx: &Fixture, page: &Entity<BrowserView>, url: &str) {
    page.update(cx, |page, _| page.commit_for_test(url));
    cx.update(|window, cx| fx.app.update(cx, |app, cx| app.tick(window, cx)));
    cx.run_until_parked();
    assert_eq!(
        page.read_with(cx, |page, cx| page.address_for_test(cx)),
        url
    );
}

#[test]
fn a_page_that_moves_leaves_its_address_bar_still() {
    with_terminal(|cx, fx| {
        let page = fx.page(cx, "https://example.test");
        let address = long_address();
        move_page(cx, fx, &page, &address);
        let input = page.read_with(cx, |page, _| page.address_input_for_test());
        assert_still(cx, &input);
        assert_eq!(scrolled(cx, &input), px(0.0));

        // A click still selects the whole address, with a caret that blinks.
        click_address(cx, &page);
        assert_eq!(
            input.read_with(cx, |input, _| input.selected_range()),
            0..address.len()
        );
        assert_blinks(cx, &input);
    });
}

#[test]
fn an_address_bar_the_user_left_is_still() {
    with_terminal(|cx, fx| {
        let page = fx.page(cx, &long_address());
        let input = page.read_with(cx, |page, _| page.address_input_for_test());
        click_address(cx, &page);
        assert!(is_focused(cx, &input));
        assert_blinks(cx, &input);
        cx.update(|window, cx| {
            let handle = input.read(cx).focus_handle(cx);
            handle.dispatch_action(&MoveToEnd, window, cx);
        });
        wait(cx, Duration::from_secs(1));
        assert!(scrolled(cx, &input) < px(0.0), "the address fits the bar");

        fx.focus(cx, fx.terminal);
        assert!(!is_focused(cx, &input));
        assert_still(cx, &input);
        assert_eq!(scrolled(cx, &input), px(0.0));
    });
}

/// Typing an address and pressing Enter: the bar was in use, and the page then
/// reports the address in full.
#[test]
fn an_address_typed_and_opened_leaves_its_bar_still() {
    with_terminal(|cx, fx| {
        let page = fx.page(cx, "https://example.test/");
        cx.update(|window, cx| {
            page.update(cx, |page, cx| {
                page.type_address_for_test("other.test", window, cx);
            });
        });
        wait(cx, Duration::from_secs(1));
        page.update(cx, |page, cx| page.navigate("https://other.test", cx));
        fx.focus(cx, fx.terminal);
        let address = long_address();
        move_page(cx, fx, &page, &address);
        let input = page.read_with(cx, |page, _| page.address_input_for_test());
        assert_still(cx, &input);
        assert_eq!(scrolled(cx, &input), px(0.0));

        click_address(cx, &page);
        assert_eq!(
            input.read_with(cx, |input, _| input.selected_range()),
            0..address.len()
        );
        assert_blinks(cx, &input);
    });
}
