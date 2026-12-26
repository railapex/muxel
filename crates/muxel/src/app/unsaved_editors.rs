//! Editors with unsaved text stay open here, whatever layout another computer has saved.

use super::{MuxelApp, NotifKind};
use crate::i18n::{t, tf};
use gpui::App;
use muxel_core::{PaneNode, keep_pane};
use uuid::Uuid;

impl MuxelApp {
    /// Whether pane `iid` stays when another computer's layout is taken over and doesn't
    /// have it: an editor with unsaved text, or one that stayed for that before.
    pub(super) fn stays_open_here(&self, iid: Uuid, cx: &App) -> bool {
        let pane = self.workspace.instance(iid);
        pane.is_some_and(|pane| pane.only_here)
            || self
                .editors
                .get(&iid)
                .is_some_and(|editor| editor.read(cx).is_dirty(cx))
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
            if shared.contains(&iid) || !self.stays_open_here(iid, cx) {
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
