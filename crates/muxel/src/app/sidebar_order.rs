//! The status tick samples decisions. App changes supply layout, launches and
//! last moves. Drawing and keyboard navigation share the last published rows.
use super::{Instance, MuxelApp, PopupMenu, Project, SidebarProject};
use gpui::{
    App, Bounds, Context, DismissEvent, DispatchPhase, Entity, FileDropEvent, MouseExitEvent,
    MouseMoveEvent, Pixels, WeakEntity, Window, WindowId,
};
use muxel_core::sidebar::{Entry, ordered};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use uuid::Uuid;

#[cfg(test)]
mod exit_tests;

#[derive(Default)]
pub(super) struct SidebarOrder {
    projects: HashMap<Uuid, Order>,
    index: HashMap<Uuid, Slot>,
    changed: HashSet<Uuid>,
    membership: (usize, usize, usize),
    pub(super) holding: bool,
    pointer: Option<WindowId>,
    menu: Option<WeakEntity<PopupMenu>>,
}

#[derive(Default)]
struct Slot {
    ix: usize,
    entry: Option<Entry>,
}

impl SidebarOrder {
    pub(super) fn project_changed(&mut self, pid: Uuid) {
        self.changed.insert(pid);
    }

    pub(super) fn moved(&mut self, pane: &Instance) {
        if let Some(entry) = self.index.get(&pane.id).and_then(|slot| slot.entry) {
            self.record(pane.project_id, entry.after_move(pane));
        }
    }

    fn record(&mut self, pid: Uuid, entry: Entry) -> bool {
        let Some(slot) = self.index.get_mut(&entry.id) else {
            self.project_changed(pid);
            return true;
        };
        if slot.entry == Some(entry) {
            return false;
        }
        let previous = slot.entry.replace(entry);
        if previous.is_some_and(|old| entry.advances(old))
            && self
                .projects
                .get(&pid)
                .is_some_and(|group| group.first_running.contains(&entry.id))
        {
            return false;
        }
        self.project_changed(pid);
        true
    }

    pub(super) fn pending(&self) -> bool {
        !self.changed.is_empty()
    }

    // Instance positions survive title, activity, focus and layout changes.
    fn reindex(&mut self, panes: &[Instance]) {
        for (ix, pane) in panes.iter().enumerate() {
            self.index.entry(pane.id).or_default().ix = ix;
        }
        self.index
            .retain(|id, slot| panes.get(slot.ix).is_some_and(|p| p.id == *id));
    }

    pub(super) fn position(&self, panes: &[Instance], id: Uuid) -> Option<usize> {
        let ix = self.index.get(&id)?.ix;
        (panes.get(ix)?.id == id).then_some(ix)
    }
}

#[derive(Default)]
struct Order {
    inputs: Vec<Entry>,
    next: Vec<Entry>,
    first_running: HashSet<Uuid>,
    shown: SidebarProject,
    held: bool,
}

impl Order {
    fn update(&mut self, worktrees: Vec<Uuid>, hold: bool) -> bool {
        let controls_changed = self.shown.worktrees != worktrees;
        if controls_changed {
            self.shown.worktrees = worktrees;
        }
        if self.inputs == self.next && (!self.held || hold) {
            return controls_changed;
        }
        std::mem::swap(&mut self.inputs, &mut self.next);
        self.first_running.clear();
        let mut rows = ordered(&self.inputs, |id| {
            self.first_running.insert(id);
        });
        self.held = hold && !self.shown.panes.is_empty();
        if self.held {
            // Remove closed panes and append newcomers, keeping every surviving
            // target where it was. Publish the new ranks on release.
            let before: HashMap<_, _> = self
                .shown
                .panes
                .iter()
                .enumerate()
                .map(|(i, row)| (row.id, i))
                .collect();
            rows.sort_by_key(|row| before.get(&row.id).copied().unwrap_or(usize::MAX));
        }
        if self.shown.panes.as_ref() == &rows {
            return controls_changed;
        }
        self.shown.panes = Rc::new(rows);
        true
    }
}

impl MuxelApp {
    /// The old decision cannot survive a replacement, even if no new view arrives.
    pub(super) fn reset_sidebar_terminal(&mut self, id: Uuid) {
        self.reports.remove(&id);
        if let Some(slot) = self.sidebar_order.index.get_mut(&id) {
            slot.entry = None;
            if let Some(pid) = self.sidebar_instance(id).map(|pane| pane.project_id) {
                self.sidebar_order.project_changed(pid);
            }
        }
    }

    /// Check the retained offsets in the tick's existing live-ID walk.
    pub(super) fn live_instances(&mut self) -> HashSet<Uuid> {
        let panes = &self.workspace.instances;
        let mut moved = self.sidebar_order.index.len() != panes.len();
        let live = panes
            .iter()
            .enumerate()
            .map(|(ix, pane)| {
                moved |= self
                    .sidebar_order
                    .index
                    .get(&pane.id)
                    .is_none_or(|slot| slot.ix != ix);
                pane.id
            })
            .collect();
        if moved {
            self.sidebar_order.reindex(panes);
        }
        live
    }

    /// The tick has just recorded activity. Dock and reports between ticks
    /// read the live decision for the named pane alone.
    pub(super) fn record_sidebar(&mut self, id: Uuid, now: i64, cx: &App, recorded: bool) -> bool {
        if !recorded
            && self
                .sidebar_order
                .position(&self.workspace.instances, id)
                .is_none()
        {
            self.sidebar_order.reindex(&self.workspace.instances);
        }
        let Some(pane) = self.sidebar_instance(id) else {
            return false;
        };
        let Some(view) = self.terminals.get(&id) else {
            return false;
        };
        let pid = pane.project_id;
        let view = view.read(cx);
        let decision = self.resolved_attention(pane, now, cx, recorded);
        let shown = decision.as_ref().is_some_and(|d| d.reported.is_some());
        let waiting = decision.filter(|d| d.your_move()).map(|d| d.since);
        let entry = Entry::new(pane, !view.exited(), waiting);
        let expired = !shown
            && self
                .reports
                .get(&id)
                .is_some_and(|r| !r.current(pane, view));
        let changed = if expired {
            self.reports.remove(&id).is_some_and(|r| r.shown)
        } else {
            self.reports
                .get_mut(&id)
                .is_some_and(|r| super::set_changed(&mut r.shown, shown))
        };
        self.sidebar_order.record(pid, entry) || changed
    }

    /// Additions and removals change membership. Edits in place (docking,
    /// launching, ranking) name the project. Other notifications touch no tabs.
    pub(super) fn refresh_sidebar(&mut self, cx: &App) -> bool {
        let hold = self.sidebar_order.pointer.is_some()
            || self.rename.is_some()
            || self
                .sidebar_order
                .menu
                .as_ref()
                .and_then(WeakEntity::upgrade)
                .is_some()
            || cx.has_active_drag()
            || !self.open_tab_menus.is_empty()
            || self.place_menu.is_some()
            || self.project_color_picker.is_some()
            || self.runners_menu.is_some()
            || self.loops_menu.is_some()
            || self.workflow_template_menu.is_some()
            || self.snippets_menu.is_some();
        let released = self.sidebar_order.holding && !hold;
        if released {
            self.collect_moves();
        }
        self.sidebar_order.holding = hold;
        let panes = &self.workspace.instances;
        let membership = (
            self.workspace.projects.len(),
            panes.len(),
            self.workspace.worktrees.len(),
        );
        let layout = super::set_changed(&mut self.sidebar_order.membership, membership);
        if !layout && !released && !self.sidebar_order.pending() {
            return false;
        }
        let mut reindexed = self.sidebar_order.index.len() != panes.len();
        if reindexed {
            self.sidebar_order.reindex(panes);
        }
        let mut changed = false;
        let mut projects = std::mem::take(&mut self.sidebar_order.projects);
        for p in &self.workspace.projects {
            let group = projects.entry(p.id).or_default();
            let update =
                layout || self.sidebar_order.changed.contains(&p.id) || released && group.held;
            if !update {
                continue;
            }
            group.next.clear();
            let mut worktrees = Vec::new();
            let mut seen = HashSet::new();
            if let Some(layout) = &p.layout {
                layout.visit_leaves(&mut |leaf| {
                    for id in &leaf.tabs {
                        if !reindexed && self.sidebar_order.position(panes, *id).is_none() {
                            // A shared layout can replace panes without changing the count.
                            self.sidebar_order.reindex(panes);
                            reindexed = true;
                        }
                        let Some(slot) = self.sidebar_order.index.get_mut(id) else {
                            continue;
                        };
                        let pane = &panes[slot.ix];
                        let running = self.terminal_launching.contains_key(id)
                            || self.terminals.get(id).is_some_and(|v| !v.read(cx).exited());
                        let entry =
                            Entry::new(pane, running, slot.entry.and_then(Entry::waiting_since));
                        slot.entry = Some(entry);
                        group.next.push(entry);
                        if let Some(wid) = pane.worktree_id
                            && seen.insert(wid)
                        {
                            worktrees.push(wid);
                        }
                    }
                });
            }
            for w in &self.workspace.worktrees {
                if w.project_id == p.id && w.detached && seen.insert(w.id) {
                    worktrees.push(w.id);
                }
            }
            group.shown.id = p.id;
            changed |= group.update(worktrees, hold);
        }
        self.sidebar_order.changed.clear();
        if projects.len() != self.workspace.projects.len() {
            let live: HashSet<_> = self.workspace.projects.iter().map(|p| p.id).collect();
            projects.retain(|id, _| live.contains(id));
        }
        if reindexed {
            self.reports
                .retain(|id, _| self.sidebar_order.index.contains_key(id));
        }
        self.sidebar_order.projects = projects;
        // Rows can return to their natural height even if none moved.
        changed || released
    }

    pub(super) fn sidebar_instance(&self, id: Uuid) -> Option<&Instance> {
        self.sidebar_order
            .position(&self.workspace.instances, id)
            .map(|ix| &self.workspace.instances[ix])
            .or_else(|| self.workspace.instance(id))
    }

    pub(super) fn indexed_instance_mut(&mut self, id: Uuid) -> Option<&mut Instance> {
        match self.sidebar_order.position(&self.workspace.instances, id) {
            Some(ix) => self.workspace.instances.get_mut(ix),
            None => self.workspace.instance_mut(id),
        }
    }

    pub(super) fn sidebar_project(&self, id: Uuid) -> SidebarProject {
        self.sidebar_order
            .projects
            .get(&id)
            .map(|g| g.shown.clone())
            .unwrap_or_else(|| SidebarProject {
                id,
                ..Default::default()
            })
    }

    pub(super) fn sidebar_ids(&self, project: &Project) -> Vec<Uuid> {
        match self.sidebar_order.projects.get(&project.id) {
            Some(group) => group.shown.panes.iter().map(|row| row.id).collect(),
            None => project.instances(),
        }
    }

    // GPUI replays hover from old coordinates on every draw. Only a real
    // window move can take the hold, including while a row is being dragged.
    pub(super) fn watch_sidebar_pointer(
        app: Entity<Self>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        _cx: &mut App,
    ) {
        let id = window.window_handle().window_id();
        // Windows refreshes the window on leave without sending MouseExited.
        #[cfg(windows)]
        if app.read(_cx).sidebar_order.pointer == Some(id) {
            #[cfg(test)]
            let outside = _cx.has_global::<super::sidebar_rows_tests::MouseOutside>();
            #[cfg(not(test))]
            let outside = !window.is_window_hovered();
            if outside {
                let app = app.clone();
                _cx.defer(move |cx| app.update(cx, |app, cx| app.sidebar_pointer(id, false, cx)));
            }
        }
        let set = move |inside: bool, cx: &mut App| {
            if (app.read(cx).sidebar_order.pointer == Some(id)) != inside {
                app.update(cx, |app, cx| app.sidebar_pointer(id, inside, cx));
            }
        };
        let exit = set.clone();
        let file_exit = set.clone();
        window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
            if phase == DispatchPhase::Capture {
                set(bounds.contains(&ev.position), cx);
            }
        });
        window.on_mouse_event(move |_: &MouseExitEvent, phase, _, cx| {
            if phase == DispatchPhase::Capture {
                exit(false, cx);
            }
        });
        window.on_mouse_event(move |ev: &FileDropEvent, phase, _, cx| {
            if phase == DispatchPhase::Capture && matches!(ev, FileDropEvent::Exited) {
                file_exit(false, cx);
            }
        });
    }

    pub(super) fn sidebar_pointer(
        &mut self,
        window: WindowId,
        inside: bool,
        cx: &mut Context<Self>,
    ) {
        if inside {
            self.sidebar_order.pointer = Some(window);
            self.sidebar_order.holding = true;
        } else if self.sidebar_order.pointer == Some(window) {
            self.sidebar_order.pointer = None;
            if self.refresh_sidebar(cx) {
                cx.notify();
            }
        }
    }

    pub(super) fn hold_for_menu(app: &Entity<Self>, cx: &mut Context<PopupMenu>) {
        let menu = cx.weak_entity();
        app.update(cx, |app, _| {
            app.sidebar_order.menu = Some(menu);
            app.sidebar_order.holding = true;
        });
        let app = app.downgrade();
        cx.subscribe_self(move |_, _: &DismissEvent, cx| {
            let menu = cx.weak_entity();
            let _ = app.update(cx, |app, cx| {
                if app.sidebar_order.menu.as_ref() == Some(&menu) {
                    app.sidebar_order.menu = None;
                    if app.refresh_sidebar(cx) {
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }
}
