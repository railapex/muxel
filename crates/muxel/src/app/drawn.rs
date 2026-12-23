//! What the windows show that can change with nothing asking for a frame.
//!
//! A window is redrawn when something tells it to. A minute going by tells
//! nobody, and neither does a feed entry added where there is no handle to ask
//! with. So what draws such a thing says here how to read it again, and the tick
//! asks for a frame once any of it reads differently than it was drawn. Only a
//! window's last frame counts: what it no longer shows asks for nothing.

use super::MuxelApp;
use gpui::{App, WindowId};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
};

/// Whether something drawn reads differently now, in unix milliseconds.
type Changed = Box<dyn Fn(&MuxelApp, i64, &App) -> bool>;

#[derive(Default)]
pub(super) struct Drawn {
    windows: RefCell<HashMap<WindowId, Vec<Changed>>>,
    /// The window whose frame is being drawn.
    drawing: Cell<Option<WindowId>>,
}

impl Drawn {
    /// `window` starts a frame, and nothing is drawn in it yet.
    pub(super) fn start_frame(&self, window: WindowId) {
        self.drawing.set(Some(window));
        self.windows.borrow_mut().insert(window, Vec::new());
    }

    /// This frame draws `drawn`, and `read` gives it as it is at a later time.
    /// `read` runs between frames, so it draws nothing and calls nothing here.
    pub(super) fn watch<T: PartialEq + 'static>(
        &self,
        drawn: T,
        read: impl Fn(&MuxelApp, i64, &App) -> T + 'static,
    ) {
        let mut windows = self.windows.borrow_mut();
        if let Some(shown) = self.drawing.get().and_then(|id| windows.get_mut(&id)) {
            shown.push(Box::new(move |app, now, cx| read(app, now, cx) != drawn));
        }
    }

    /// What `read` gives at `now`, in unix seconds, to draw in this frame.
    pub(super) fn at<T: Clone + PartialEq + 'static>(
        &self,
        now: i64,
        read: impl Fn(i64) -> T + 'static,
    ) -> T {
        let drawn = read(now);
        self.watch(drawn.clone(), move |_, now, _| read(now.div_euclid(1000)));
        drawn
    }

    /// Whether a window shows something that reads differently at `now`. Each
    /// frame is reported once: a window that can't draw, such as a minimized one,
    /// would otherwise have the others redrawn every second.
    pub(super) fn out_of_date(&self, app: &MuxelApp, now: i64, cx: &App) -> bool {
        let mut any = false;
        self.windows.borrow_mut().retain(|_, shown| {
            let changed = shown.iter().any(|changed| changed(app, now, cx));
            any |= changed;
            !changed
        });
        any
    }
}
