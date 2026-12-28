//! Text that comes while a confirmation or the Quit question shows. The question keeps every
//! key from the pane behind it, but an input method, the emoji panel and the system's voice
//! typing give their text without one. The question takes that too, and drops it.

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
        },
    )
    .absolute()
    .size_0()
}

/// Takes text, and holds none.
struct NoText;

impl NoText {
    /// The word somebody was in the middle of as the question came up ended here, so what is
    /// behind the question has to end it too. A text box holds what was typed of it already,
    /// and keeps that. Until told, it would put the next letter in its place. A terminal
    /// only shows it, and stops.
    fn end_word(window: &mut Window, cx: &mut App) {
        if let Some(field) = text_box_with_keyboard(window, cx) {
            field.update(cx, |field, cx| field.unmark_text(window, cx));
        }
        let app = cx
            .try_global::<MuxelHandle>()
            .and_then(|app| app.0.upgrade());
        let terminal = app.and_then(|app| app.read(cx).terminal_with_keyboard(window, cx));
        if let Some(terminal) = terminal {
            terminal.update(cx, |terminal, cx| terminal.clear_ime_preedit(cx));
        }
    }
}

impl MuxelApp {
    /// The terminal that has the keyboard in `window`, also a popped-out one.
    fn terminal_with_keyboard(&self, window: &Window, cx: &App) -> Option<Entity<TerminalView>> {
        let popped_out = self.popouts.values().filter_map(PopOut::terminal_view);
        let mut terminals = self.terminals.values().chain(popped_out);
        terminals
            .find(|terminal| terminal.read(cx).focus_handle(cx).is_focused(window))
            .cloned()
    }
}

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
        window: &mut Window,
        cx: &mut App,
    ) {
        Self::end_word(window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<std::ops::Range<usize>>,
        text: &str,
        _selected_range: Option<std::ops::Range<usize>>,
        window: &mut Window,
        cx: &mut App,
    ) {
        // Without text it was given up. With some it goes on.
        if text.is_empty() {
            Self::end_word(window, cx);
        }
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut App) {
        Self::end_word(window, cx);
    }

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

    /// Windows turns the input method off for this, which first ends the word.
    fn accepts_text_input(&mut self, _window: &mut Window, _cx: &mut App) -> bool {
        false
    }
}
