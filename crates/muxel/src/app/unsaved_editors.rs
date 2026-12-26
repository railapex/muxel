//! Editors with unsaved text stay open here, whatever layout another computer has saved, and
//! a pane that comes back in it doesn't open a second time.

use super::{MuxelApp, NotifKind};
use crate::i18n::{t, tf};
use gpui::App;
use muxel_core::{PaneNode, keep_pane};
use uuid::Uuid;

impl MuxelApp {
    /// Whether pane `iid` stays when another computer's layout is taken over and doesn't
    /// have it: an editor with unsaved text, one that stayed for that before, or a pane that
    /// is in its own window.
    pub(super) fn stays_open_here(&self, iid: Uuid, cx: &App) -> bool {
        let pane = self.workspace.instance(iid);
        let editor = self.editors.get(&iid);
        let mut waiting = self.pending_editor_rebuild.iter();
        pane.is_some_and(|pane| pane.only_here)
            || editor.is_some_and(|editor| editor.read(cx).is_dirty(cx))
            || waiting.any(|(pane, editor)| *pane == iid && editor.dirty)
            || self.has_own_window(iid)
    }

    /// Whether pane `iid` is in its own window, or on its way back to the layout from there.
    pub(super) fn has_own_window(&self, iid: Uuid) -> bool {
        let mut editors = self.pending_editor_redock.iter();
        let mut pages = self.pending_browser_redock.iter();
        self.popouts.contains_key(&iid)
            || editors.any(|(pane, ..)| *pane == iid)
            || pages.any(|(pane, ..)| *pane == iid)
    }

    /// Whether pane `iid` has a view here that isn't in the layout: in its own window, or
    /// waiting for the main window to draw it.
    pub(super) fn view_is_elsewhere(&self, iid: Uuid) -> bool {
        let mut waiting = self.pending_editor_rebuild.iter();
        self.has_own_window(iid) || waiting.any(|(pane, _)| *pane == iid)
    }

    /// Project `pid` has another computer's layout now, in place of `before`. Put the
    /// panes back that [`Self::stays_open_here`]. The other computer doesn't get them back
    /// ([`muxel_core::Instance::only_here`]): closed there, they stay closed, and one that was popped
    /// out there doesn't also open in the layout.
    pub(super) fn keep_unsaved_editors(&mut self, pid: Uuid, before: Option<PaneNode>, cx: &App) {
        let (Some(project), Some(before)) = (self.workspace.project(pid), before) else {
            return;
        };
        let shared = project.instances();
        for iid in before.collect_instances() {
            if shared.contains(&iid) || self.has_own_window(iid) || !self.stays_open_here(iid, cx) {
                continue;
            }
            if let Some(project) = self.workspace.project_mut(pid) {
                keep_pane(&mut project.layout, &before, iid);
            }
            let Some(pane) = self.workspace.instance_mut(iid) else {
                continue;
            };
            if std::mem::replace(&mut pane.only_here, true) {
                continue;
            }
            let detail = tf(
                "“{name}” has unsaved text, so it stays open on this computer. The layout from another computer doesn't have it.",
                &[("name", pane.display_name())],
            );
            self.add_event(NotifKind::Error, t("Editor kept open"), detail);
        }
    }
}
