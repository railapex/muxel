//! The dialogs that take the keyboard from the pane behind them: a due reminder, the
//! list of closing terminals, the question about a worktree's changes and the shortcut
//! list. All are in the main window.
//!
//! What you type is for what you see in front, so it must not end up in an agent. The
//! dialog has the keyboard for that, and a pane can't have it meanwhile. Nothing
//! else changes: a shortcut runs as without the dialog, and a text field or a button
//! that has the keyboard keeps it. A confirm and the Quit question have their own rule,
//! see [`MuxelApp::dialog_keystroke`].

use super::*;

/// One of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FrontDialog {
    Reminder,
    ClosingTerminals,
    /// The question about this worktree.
    Worktree(Uuid),
    ShortcutList,
}

/// What had the main window's keyboard before the dialog took it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BehindDialog {
    /// This pane, or a box in it. Or it was just about to.
    Pane(Uuid),
    Nothing,
}

/// Who has the main window's keyboard while one of them is in front.
pub(super) struct FrontKeyboard {
    /// The one in front, itself.
    pub focus: FocusHandle,
    /// The one last drawn in front.
    shown: Option<FrontDialog>,
    pub behind: Option<BehindDialog>,
    /// Whether the last thing you did there can have answered it.
    pub answered: bool,
}

impl FrontKeyboard {
    pub(super) fn new(focus: FocusHandle) -> Self {
        Self {
            focus,
            shown: None,
            behind: None,
            answered: false,
        }
    }
}

impl MuxelApp {
    /// The one in front, in the order the main window draws them.
    pub(super) fn front_dialog(&self) -> Option<FrontDialog> {
        // The terms and the workspace selector are drawn instead.
        if self.show_terms || self.show_workspace_selector {
            return None;
        }
        let closing = self.show_close_list && !self.close_groups.is_empty();
        let worktree = self.pending_worktree_dispose.front();
        None.or(self.reminders.popup.then_some(FrontDialog::Reminder))
            .or(closing.then_some(FrontDialog::ClosingTerminals))
            .or(worktree.map(|question| FrontDialog::Worktree(question.wid)))
            .or(self.show_keys.then_some(FrontDialog::ShortcutList))
    }

    /// Whether another dialog with a text field is drawn over `dialog`.
    fn front_is_covered(&self, dialog: FrontDialog) -> bool {
        let message = self.auto_message_popup.is_some() && self.auto_message_window_pid().is_none();
        let run = self.show_run_dialog && self.run_dialog_content().is_some();
        match dialog {
            FrontDialog::Reminder => false,
            FrontDialog::ClosingTerminals => message,
            FrontDialog::Worktree(_) | FrontDialog::ShortcutList => {
                message || run || self.library_dialog.is_some()
            }
        }
    }

    /// `element`, drawn for `dialog`. While that is the one in front, the keyboard is in it.
    /// Escape closes it.
    pub(super) fn in_front(
        &self,
        dialog: FrontDialog,
        element: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.front_dialog() != Some(dialog) {
            return element;
        }
        // Around its backdrop, which takes every press: on that, one beside the dialog would
        // put the keyboard there.
        div()
            .absolute()
            .inset_0()
            .track_focus(&self.front.focus)
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                // Its own handler can have closed it by now.
                if event.keystroke.key == "escape" && this.front_dialog() == Some(dialog) {
                    this.close_front_dialog(dialog, cx);
                }
            }))
            .child(element)
            .into_any_element()
    }

    /// As a click beside it does.
    fn close_front_dialog(&mut self, dialog: FrontDialog, cx: &mut Context<Self>) {
        match dialog {
            FrontDialog::Reminder => self.close_reminder_popup(cx),
            FrontDialog::ClosingTerminals => self.show_close_list = false,
            FrontDialog::Worktree(_) => self.dispose_worktree_keep(cx),
            FrontDialog::ShortcutList => self.show_keys = false,
        }
        cx.notify();
    }

    /// As the main window is drawn: the dialog in front borrows the keyboard of a pane, or
    /// has it if it's on nothing. Once none is there any more, that pane has it again, or the
    /// one you picked meanwhile. No other one gets it in its place.
    pub(super) fn keep_keyboard_in_front(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let here = window.window_handle().window_id();
        // By the last frame, so also if that dialog is gone.
        let inside = self.front.focus.contains_focused(window, cx);
        let on_none = self.front.focus.is_focused(window);
        let Some(dialog) = self.front_dialog() else {
            self.front.shown = None;
            let answered = std::mem::take(&mut self.front.answered);
            let behind = self.front.behind.take();
            // A button there can go by itself, just before the Enter for it. That must
            // not end up in an agent: see `keyboard_lost`.
            let done = on_none || (inside && answered);
            if let Some(behind) = behind.filter(|_| done) {
                match behind {
                    // Then Tab must not go on to the toolbar, nor the next Enter press a
                    // button there.
                    BehindDialog::Pane(iid) if self.has_gone(iid) => self.note_cut_off(here),
                    BehindDialog::Pane(_) => {
                        self.keyboard_waits.insert(here);
                    }
                    BehindDialog::Nothing => {}
                }
                window.focus(&self.focus_handle, cx);
            }
            return;
        };
        if self.dialog_shown_in(window, cx) || self.front_is_covered(dialog) {
            return;
        }
        // Enter for one question isn't for a button of the next.
        if self.front.shown.replace(dialog) != Some(dialog)
            && inside
            && !self.in_commit_message(window, cx)
        {
            window.focus(&self.front.focus, cx);
        }
        let behind = if let Some(iid) = self.pane_with_keyboard(window, cx) {
            self.note_typing_in(iid, window, cx);
            BehindDialog::Pane(iid)
        } else if window
            .focused(cx)
            .is_none_or(|focus| focus == self.focus_handle)
        {
            let waits = self.keyboard_waits.contains(&here);
            let next = waits.then(|| self.pane_to_type_in(here)).flatten();
            let next = next.map(BehindDialog::Pane).or(self.front.behind);
            next.unwrap_or(BehindDialog::Nothing)
        } else {
            return;
        };
        self.front.behind = Some(behind);
        self.front.answered = false;
        window.focus(&self.front.focus, cx);
    }

    /// Whether the dialog has the keyboard of a terminal. What muxel leaves to a terminal,
    /// such as Ctrl+P or Ctrl+S, isn't a shortcut then either.
    pub(super) fn front_keeps_terminal_keys(&self, window: &Window, cx: &App) -> bool {
        let of_a_terminal = match self.front.behind {
            Some(BehindDialog::Pane(iid)) => self.terminals.contains_key(&iid),
            _ => false,
        };
        of_a_terminal
            && self.front.focus.contains_focused(window, cx)
            && !self.in_commit_message(window, cx)
    }

    fn in_commit_message(&self, window: &Window, cx: &App) -> bool {
        let message = self.dispose_commit_input.read(cx).focus_handle(cx);
        message.is_focused(window)
    }

    /// Handle a key-down event that is for the dialog in front, before anything else
    /// does. Return true to consume it.
    pub(super) fn front_keystroke(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(dialog) = self.front_dialog() else {
            return false;
        };
        // A row in Settings that waits for its new shortcut takes the next key.
        if !self.front.focus.contains_focused(window, cx) || self.settings_ui.kb_recording.is_some()
        {
            return false;
        }
        let held = keystroke.modifiers;
        let key = keystroke.key.as_str();
        let tab = key == "tab" && !(held.control || held.alt || held.platform || held.function);
        let answers = !held.modified()
            && match key {
                "escape" | "enter" => true,
                "space" => !self.in_commit_message(window, cx),
                _ => false,
            };
        // Any other key is part of what is being typed, and so is one of these until that stops.
        let own = tab || answers;
        if dialog == FrontDialog::Reminder && (!own || self.reminders.waits()) {
            let waits = self.reminder_popup_waits(answers && key == "escape", cx);
            if waits && own {
                return true;
            }
        }
        self.front.answered = answers;
        if tab {
            self.tab_in_front(held.shift, window, cx);
        }
        tab
    }

    /// Go on to the next button or field of the dialog in front, and from the last one to
    /// the first. Without any, the dialog itself keeps the keyboard.
    fn tab_in_front(&self, back: bool, window: &mut Window, cx: &mut App) {
        let mut first = None;
        loop {
            if back {
                window.focus_prev(cx);
            } else {
                window.focus_next(cx);
            }
            let Some(now) = window.focused(cx) else {
                break;
            };
            if self.front.focus.contains(&now, window) {
                return;
            }
            if first.as_ref() == Some(&now) {
                break;
            }
            first.get_or_insert(now);
        }
        window.focus(&self.front.focus, cx);
    }
}
