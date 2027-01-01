//! The status tick samples decisions. App changes supply layout, launches and
//! last moves. Drawing and keyboard navigation share the last published rows.
use super::{Instance, MuxelApp, PopupMenu, Project, SidebarProject};
use gpui::{App, Context, DismissEvent, Entity, WeakEntity, WindowId};
use muxel_core::sidebar::{Entry, ordered};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use uuid::Uuid;

#[derive(Default)]
pub(super) struct SidebarOrder {
    projects: HashMap<Uuid, Order>,
    index: HashMap<Uuid, usize>,
    waiting: HashMap<Uuid, i64>,
    pointer: Option<WindowId>,
    menu: Option<WeakEntity<PopupMenu>>,
}

#[derive(Default)]
struct Order {
    inputs: Vec<Entry>,
    next: Vec<Entry>,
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
        let mut rows = ordered(&self.inputs);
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
    pub(super) fn sample_sidebar(&mut self, now: i64, cx: &App) -> bool {
        let mut changed = false;
        let mut waiting = std::mem::take(&mut self.sidebar_order.waiting);
        waiting.clear();
        for pane in &self.workspace.instances {
            if !self.terminals.contains_key(&pane.id) {
                continue;
            }
            let decision = self.pane_attention(pane, now, cx);
            let shown = decision.as_ref().is_some_and(|d| d.reported.is_some());
            if let Some(ask) = decision.filter(|d| d.your_move()) {
                waiting.insert(pane.id, ask.since);
            }
            if let Some(report) = self.reports.get_mut(&pane.id) {
                changed |= report.shown != shown;
                report.shown = shown;
            }
        }
        self.sidebar_order.waiting = waiting;
        // The resolver already checked every visible report. Keep a hidden one
        // only while the same turn is still running or a card takes priority.
        if !self.reports.is_empty() {
            let mut reports = std::mem::take(&mut self.reports);
            reports.retain(|id, report| {
                (report.shown && self.terminals.contains_key(id))
                    || self.terminal_view(*id).is_some_and(|view| {
                        self.sidebar_instance(*id)
                            .is_some_and(|inst| report.current(inst, view.read(cx)))
                    })
            });
            self.reports = reports;
        }
        self.refresh_sidebar(cx) || changed
    }

    /// Called after an app change, including changes in a secondary window.
    /// Check the inputs in one walk. A title, resize or focus change does no sort.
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
        let mut by_id = std::mem::take(&mut self.sidebar_order.index);
        by_id.clear();
        by_id.extend(
            self.workspace
                .instances
                .iter()
                .enumerate()
                .map(|(ix, i)| (i.id, ix)),
        );
        let mut changed = false;
        let mut projects = std::mem::take(&mut self.sidebar_order.projects);
        for p in &self.workspace.projects {
            let group = projects.entry(p.id).or_default();
            group.next.clear();
            let mut worktrees = Vec::new();
            let mut seen = HashSet::new();
            if let Some(layout) = &p.layout {
                layout.visit_leaves(&mut |leaf| {
                    for id in &leaf.tabs {
                        let Some(&ix) = by_id.get(id) else {
                            continue;
                        };
                        let pane = &self.workspace.instances[ix];
                        let running = self.terminal_launching.contains_key(id)
                            || self.terminals.get(id).is_some_and(|v| !v.read(cx).exited());
                        group.next.push(Entry::new(
                            pane,
                            running,
                            self.sidebar_order.waiting.get(id).copied(),
                        ));
                        if let Some(wid) = pane.worktree_id
                            && seen.insert(wid)
                        {
                            worktrees.push(wid);
                        }
                    }
                });
            }
            if self
                .workspace
                .worktrees
                .iter()
                .any(|w| w.project_id == p.id && w.detached)
            {
                worktrees.extend(self.kept_without_panes(p));
            }
            group.shown.id = p.id;
            changed |= group.update(worktrees, hold);
        }
        if projects.len() != self.workspace.projects.len() {
            let live: HashSet<_> = self.workspace.projects.iter().map(|p| p.id).collect();
            projects.retain(|id, _| live.contains(id));
        }
        self.sidebar_order.projects = projects;
        self.sidebar_order.index = by_id;
        changed
    }

    pub(super) fn sidebar_instance(&self, id: Uuid) -> Option<&Instance> {
        self.sidebar_order
            .index
            .get(&id)
            .and_then(|ix| self.workspace.instances.get(*ix))
            .filter(|pane| pane.id == id)
            .or_else(|| self.workspace.instance(id))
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

    pub(super) fn sidebar_waiting(&self, id: Uuid) -> bool {
        self.sidebar_order.waiting.contains_key(&id)
    }

    pub(super) fn sidebar_pointer(
        &mut self,
        window: WindowId,
        inside: bool,
        cx: &mut Context<Self>,
    ) {
        if inside {
            self.sidebar_order.pointer = Some(window);
        } else if self.sidebar_order.pointer == Some(window) {
            self.sidebar_order.pointer = None;
            if self.refresh_sidebar(cx) {
                cx.notify();
            }
        }
    }

    pub(super) fn hold_for_menu(app: &Entity<Self>, cx: &mut Context<PopupMenu>) {
        let menu = cx.weak_entity();
        app.update(cx, |app, _| app.sidebar_order.menu = Some(menu));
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
