//! Text that comes while a confirmation or the Quit question shows. The question keeps every
//! key from the pane behind it, but an input method, the emoji panel and voice typing give
//! their text without one. The question takes that too, and drops it.

use super::*;

/// The backdrop of a confirmation or the Quit question.
pub(super) fn question_backdrop() -> Div {
    modal_backdrop().child(no_text_behind())
}

/// Such text goes to the text field or terminal the window drew last. This is drawn over
/// the pane. A field over the question comes later, and gets its own.
fn no_text_behind() -> impl IntoElement {
    canvas(
        |_, _, _| (),
        |_, _, window, cx| {
            let Some(focus) = window.focused(cx) else {
                return;
            };
            window.handle_input(&focus, NoText, cx);
            if let Some(app) = cx.try_global::<MuxelHandle>().map(|app| app.0.clone()) {
                window.defer(cx, move |window, cx| {
                    let _ = app.update(cx, |app, cx| app.drop_half_typed_word(window, cx));
                });
            }
        },
    )
    .absolute()
    .size_0()
}

impl MuxelApp {
    /// Nothing gets the rest of the word somebody is in the middle of in `window`'s terminal.
    fn drop_half_typed_word(&self, window: &Window, cx: &mut App) {
        let popped_out = self.popouts.values().filter_map(PopOut::terminal_view);
        let mut terminals = self.terminals.values().chain(popped_out);
        if let Some(view) = terminals.find(|v| v.read(cx).focus_handle(cx).is_focused(window)) {
            view.update(cx, |view, cx| view.clear_ime_preedit(cx));
        }
    }
}

/// Takes text, and holds none.
struct NoText;

impl InputHandler for NoText {
    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<UTF16Selection> {
        None
    }

    fn marked_text_range(
        &mut self,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<std::ops::Range<usize>> {
        None
    }

    fn text_for_range(
        &mut self,
        _range: std::ops::Range<usize>,
        _adjusted_range: &mut Option<std::ops::Range<usize>>,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<String> {
        None
    }

    fn replace_text_in_range(
        &mut self,
        _range: Option<std::ops::Range<usize>>,
        _text: &str,
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<std::ops::Range<usize>>,
        _text: &str,
        _selected_range: Option<std::ops::Range<usize>>,
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut App) {}

    fn bounds_for_range(
        &mut self,
        _range: std::ops::Range<usize>,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<Bounds<Pixels>> {
        None
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<usize> {
        None
    }

    /// Windows turns the input method off for this.
    fn accepts_text_input(&mut self, _window: &mut Window, _cx: &mut App) -> bool {
        false
    }
}
