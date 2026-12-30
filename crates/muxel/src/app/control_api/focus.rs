//! Show a requested pane without transferring the user's keyboard.

use super::*;

impl MuxelApp {
    pub(super) fn focus_window(&self, iid: Uuid) -> Option<AnyWindowHandle> {
        let instance = self.workspace.instance(iid)?;
        self.popouts
            .get(&iid)
            .map(|popout| popout.window.into())
            .or_else(|| self.window_showing(instance.project_id))
            .or(self.main_window)
    }

    pub(super) fn summon(
        &mut self,
        iid: Uuid,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> CtlResult<Value> {
        let pid = self
            .workspace
            .instance(iid)
            .ok_or_else(just_closed)?
            .project_id;
        let popped_out = self.popouts.contains_key(&iid);
        let holder = window
            .focused(cx)
            .and_then(|focus| self.pane_holding(&focus, window, cx))
            .or_else(|| self.project_pane(self.window_pid(window)));
        let reason = if popped_out {
            None
        } else if !self.shows_project(pid, window) {
            Some("other_project")
        } else {
            let layout = self
                .workspace
                .project(pid)
                .and_then(|p| p.layout.as_ref())
                .ok_or_else(just_closed)?;
            let group = layout.tab_group(iid).ok_or_else(just_closed)?;
            if (self.is_main_window(window) && self.main_view != hotbar::MainView::Panes)
                || self.maximized.is_some_and(|max| {
                    layout.leaf_containing(max).is_some() && !group.contains(&max)
                })
            {
                Some("hidden")
            } else if holder.is_some_and(|h| h != iid && group.contains(&h)) {
                Some("same_group")
            } else {
                // Leave last_focused_instance and the window's focus handle alone.
                self.workspace.show_tab(iid);
                None
            }
        };
        let marked =
            reason.is_some() || !window.is_window_active() || (!popped_out && holder != Some(iid));
        if marked {
            self.workspace
                .instance_mut(iid)
                .ok_or_else(just_closed)?
                .activity
                .summon(now_ms());
        }
        self.persist();
        cx.notify();
        let mut result = json!({
            "uuid": iid, "focused": false, "shown": reason.is_none(), "marked": marked,
        });
        if let Some(reason) = reason {
            result["reason"] = reason.into();
        }
        Ok(result)
    }
}
