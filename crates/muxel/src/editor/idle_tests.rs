//! An editor without the keyboard leaves the window still. gpui-component blinks a caret by
//! notifying its field twice a second, and each of those redraws the whole window, so a
//! blink nobody stops costs two redraws a second for as long as the editor is on screen.

use super::{EditorConfig, EditorView, MAX_EDITOR_BYTES, Position, read_disk_change};
use gpui::{
    AppContext, Context, Entity, FocusHandle, Focusable, InteractiveElement, IntoElement,
    Modifiers, ParentElement, Render, Styled, TestAppContext, VisualTestContext, Window, div,
    point, px, size,
};
use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

/// An editor under a pane that takes the keyboard on a click, as an agent's terminal does.
struct Panes {
    agent: FocusHandle,
    editor: Entity<EditorView>,
    drawn: Rc<Cell<usize>>,
}

impl Render for Panes {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.drawn.set(self.drawn.get() + 1);
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .h(px(40.0))
                    .w_full()
                    .track_focus(&self.agent),
            )
            .child(div().flex_1().min_h_0().child(self.editor.clone()))
    }
}

/// Fields drop in order, and `_app` checks for leaked entities when it drops.
struct Fixture {
    editor: Entity<EditorView>,
    agent: FocusHandle,
    drawn: Rc<Cell<usize>>,
    root: Option<PathBuf>,
    cx: VisualTestContext,
    _app: TestAppContext,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(root) = &self.root {
            let _ = std::fs::remove_dir_all(root);
        }
    }
}

impl Fixture {
    /// The agent's pane has the keyboard, in the window the user is on.
    fn new(make: impl FnOnce(&mut Window, &mut Context<EditorView>) -> EditorView) -> Self {
        let mut app = TestAppContext::single();
        app.update(gpui_component::init);
        let drawn = Rc::new(Cell::new(0));
        let mut panes = None;
        let window = app.add_window(|window, cx| {
            let editor = cx.new(|cx| make(window, cx));
            let agent = cx.focus_handle();
            panes = Some((editor.clone(), agent.clone()));
            let drawn = drawn.clone();
            let view = cx.new(|_| Panes {
                agent,
                editor,
                drawn,
            });
            gpui_component::Root::new(view, window, cx)
        });
        let (editor, agent) = panes.unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), &app);
        cx.simulate_resize(size(px(800.0), px(600.0)));
        cx.update(|window, _| window.activate_window());
        let mut fx = Self {
            editor,
            agent,
            drawn,
            root: None,
            cx,
            _app: app,
        };
        fx.leave();
        fx
    }

    fn file(name: &str, text: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "muxel-editor-idle-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join(name);
        std::fs::write(&path, text).unwrap();
        let mut fx = Self::new(|window, cx| {
            EditorView::open(Some(path), EditorConfig::default(), window, cx)
        });
        fx.root = Some(root);
        fx
    }

    fn update<R>(
        &mut self,
        change: impl FnOnce(&mut EditorView, &mut Window, &mut Context<EditorView>) -> R,
    ) -> R {
        let editor = self.editor.clone();
        let result = self
            .cx
            .update(|window, cx| editor.update(cx, |editor, cx| change(editor, window, cx)));
        self.cx.run_until_parked();
        result
    }

    fn wait(&mut self, time: Duration) {
        self.cx.executor().advance_clock(time);
        self.cx.run_until_parked();
    }

    fn click_editor(&mut self) {
        self.cx
            .simulate_click(point(px(400.0), px(300.0)), Modifiers::none());
        self.wait(Duration::from_secs(1));
        assert!(!self.focused(&self.agent.clone()), "the click did nothing");
    }

    /// Click the agent's pane.
    fn leave(&mut self) {
        self.cx
            .simulate_click(point(px(400.0), px(20.0)), Modifiers::none());
        self.wait(Duration::from_secs(1));
        assert!(self.focused(&self.agent.clone()));
    }

    fn focus(&mut self, handle: &FocusHandle) {
        self.cx.update(|window, cx| window.focus(handle, cx));
        self.wait(Duration::from_secs(1));
    }

    fn focused(&mut self, handle: &FocusHandle) -> bool {
        self.cx.update(|window, _| handle.is_focused(window))
    }

    /// The agent writes the file and the poll finds it. The poll compares modified time
    /// and length, and a quick rewrite can keep the time, so `text` has another length.
    fn rewrite(&mut self, text: &str) {
        let (path, stamp) =
            self.update(|editor, _, _| (editor.path().unwrap().to_path_buf(), editor.disk_stamp()));
        std::fs::write(&path, text).unwrap();
        let change =
            read_disk_change(&path, stamp, MAX_EDITOR_BYTES).expect("the poll saw no change");
        self.update(|editor, window, cx| editor.apply_disk_change(change, window, cx));
        assert_eq!(self.text(), text);
    }

    fn text(&mut self) -> String {
        self.update(|editor, _, cx| editor.text(cx))
    }

    fn cursor(&mut self) -> Position {
        self.update(|editor, _, cx| editor.cursor(cx))
    }

    /// How often the window draws in ten seconds with nobody at the keyboard.
    fn idle_draws(&mut self) -> usize {
        // Whatever the last change still owes has a second to finish.
        self.wait(Duration::from_secs(1));
        let before = self.drawn.get();
        for _ in 0..100 {
            self.wait(Duration::from_millis(100));
        }
        self.drawn.get() - before
    }

    fn assert_still(&mut self, when: &str) {
        assert_eq!(self.idle_draws(), 0, "draws in ten idle seconds, {when}");
    }

    fn assert_blinks(&mut self, when: &str) {
        let draws = self.idle_draws();
        assert!((18..=21).contains(&draws), "{draws} draws, {when}");
    }
}

#[test]
fn a_file_rewritten_while_you_work_elsewhere_leaves_the_window_still() {
    for name in ["notes.txt", "notes.md"] {
        for clicked in [false, true] {
            let mut fx = Fixture::file(name, "one\ntwo\n");
            if clicked {
                fx.click_editor();
                fx.leave();
            }
            fx.assert_still(&format!("{name} before the rewrite, clicked: {clicked}"));
            fx.rewrite("one\ntwo\nthree\n");
            fx.assert_still(&format!("{name} rewritten, clicked: {clicked}"));
        }
    }
}

#[test]
fn a_file_rewritten_while_the_window_is_in_the_back_leaves_it_still() {
    let mut fx = Fixture::file("notes.txt", "one\nsecond line\n");
    fx.update(|editor, window, cx| editor.goto_position(1, 5, window, cx));
    fx.assert_blinks("with the caret in the file");
    fx.cx.deactivate_window();
    fx.assert_still("in the back");
    fx.rewrite("one more\nsecond line\n");
    fx.assert_still("rewritten in the back");

    fx.cx.update(|window, _| window.activate_window());
    fx.assert_blinks("back in front");
    assert_eq!(fx.cursor(), Position::new(1, 5));
}

#[test]
fn a_diff_that_refreshes_after_a_click_into_it_leaves_the_window_still() {
    let mut fx = Fixture::new(|window, cx| {
        let text = "+one\n".to_string();
        EditorView::diff("project".into(), text, EditorConfig::default(), window, cx)
    });
    fx.click_editor();
    fx.leave();
    let text = "+one\n+two\n";
    fx.update(|editor, window, cx| editor.set_diff_content(text.into(), window, cx));
    fx.assert_still("after the refresh");

    fx.click_editor();
    fx.cx.simulate_keystrokes("ctrl-z");
    assert_eq!(fx.text(), text, "Undo brought back the diff before");
}

#[test]
fn a_file_that_arrives_from_its_host_after_a_click_elsewhere_leaves_the_window_still() {
    let mut fx = Fixture::new(|window, cx| {
        let path = Some("notes.txt".into());
        EditorView::open_remote(path, EditorConfig::default(), window, cx)
    });
    fx.click_editor();
    fx.leave();
    fx.update(|editor, window, cx| editor.set_content("one\ntwo\n".into(), window, cx));
    fx.assert_still("after the file came");
    assert_eq!(fx.cursor(), Position::new(0, 0));
}

/// As when its project moves to another window: the editor is made anew there.
#[test]
fn an_editor_made_with_its_cursor_leaves_the_window_still() {
    let mut fx = Fixture::new(|window, cx| {
        EditorView::build(
            None,
            "one\nsecond line\n".into(),
            "text".into(),
            Some(Position::new(1, 5)),
            false,
            EditorConfig::default(),
            window,
            cx,
        )
    });
    fx.assert_still("untouched");
    assert_eq!(fx.cursor(), Position::new(1, 5));
}

#[test]
fn a_rewritten_file_you_come_back_to_has_its_cursor_and_none_of_the_old_text() {
    let mut fx = Fixture::file("notes.txt", "one\nsecond line\n");
    fx.update(|editor, window, cx| editor.goto_position(1, 5, window, cx));
    fx.leave();
    fx.rewrite("é, one more\nsecond line\n");
    assert_eq!(fx.cursor(), Position::new(1, 5));

    let field = fx.update(|editor, _, cx| editor.focus_handle(cx));
    fx.focus(&field);
    assert_eq!(fx.cursor(), Position::new(1, 5));
    fx.assert_blinks("with the caret back in the file");
    fx.cx.simulate_keystrokes("ctrl-z");
    assert_eq!(fx.text(), "é, one more\nsecond line\n");

    // With the caret in it, a rewrite leaves the caret blinking until the next click away.
    let text = "é, one more\nsecond line\nthird\n";
    fx.rewrite(text);
    assert_eq!(fx.cursor(), Position::new(1, 5));
    fx.assert_blinks("rewritten around the caret");
    fx.cx.simulate_keystrokes("ctrl-z");
    assert_eq!(fx.text(), text);
    fx.cx.simulate_input("x");
    assert_eq!(fx.text(), "é, one more\nseconxd line\nthird\n");
    fx.cx.simulate_keystrokes("ctrl-z");
    assert_eq!(fx.text(), text);
    fx.leave();
    fx.assert_still("after the click away");
}

/// Enter in the find bar goes to a match of the text as it is now.
#[test]
fn the_find_bar_follows_a_file_rewritten_while_you_work_elsewhere() {
    let lines = |needle: usize| {
        (0..200)
            .map(|line| {
                let word = if line == needle { "needle" } else { "line" };
                format!("{word} {line}\n")
            })
            .collect::<String>()
    };
    let mut fx = Fixture::file("notes.txt", &lines(1));
    fx.click_editor();
    fx.cx.simulate_keystrokes("ctrl-f");
    fx.cx.simulate_input("needle");
    let find = fx.cx.update(|window, cx| window.focused(cx)).unwrap();
    assert!(fx.update(|editor, window, cx| editor.find_bar_focused(window, cx)));
    fx.leave();

    fx.rewrite(&(lines(150) + "more\n"));
    fx.focus(&find);
    fx.cx.simulate_keystrokes("enter");
    fx.wait(Duration::from_secs(1));
    let input = fx.update(|editor, _, _| editor.input_for_test());
    let scrolled = input.read_with(&fx.cx, |input, _| input.scroll_offset().y);
    assert!(scrolled < px(-1000.0), "scrolled to {scrolled:?}");
}
