//! Arrange edits only the docked tree. Both trees live in the title-bar
//! notice until Undo is used, the project layout changes, or the timer ends.

use super::*;
use muxel_core::{ArrangeTab, arrange_project_layout};

const UNDO_TIME: Duration = Duration::from_secs(30);

pub(super) struct ArrangeNotice {
    owner: WindowId,
    expires: Instant,
    pub(super) message: SharedString,
    pub(super) undo: Option<ArrangeUndo>,
}

pub(super) struct ArrangeUndo {
    before: PaneNode,
    after: PaneNode,
    active: Option<Uuid>,
    remembered: Option<Uuid>,
    held: Option<Uuid>,
    keys: Option<FocusHandle>,
    browser_address: bool,
    maximized: Option<Uuid>,
    after_maximized: Option<Uuid>,
}

// Choosing a front tab does not move it. A divider drag, a tab reorder,
// or a move to another group does, even when every tab is still present.
fn same_placement(a: &PaneNode, b: &PaneNode) -> bool {
    match (a, b) {
        (PaneNode::Leaf(a), PaneNode::Leaf(b)) => {
            a.pane_id == b.pane_id && a.tabs == b.tabs && a.split_from == b.split_from
        }
        (
            PaneNode::Split {
                direction,
                sizes,
                children,
            },
            PaneNode::Split {
                direction: other_direction,
                sizes: other_sizes,
                children: others,
            },
        ) => {
            direction == other_direction
                && sizes == other_sizes
                && children.len() == others.len()
                && children
                    .iter()
                    .zip(others)
                    .all(|(a, b)| same_placement(a, b))
        }
        _ => false,
    }
}

impl MuxelApp {
    /// The visible project that accepts Arrange and Undo in this window.
    /// Docked Settings covers the main project even while its inputs rebind.
    pub(super) fn arrangeable_project_for(&self, window: &Window) -> Option<Uuid> {
        if self.is_main_window(window) && self.show_settings && !self.settings.settings_floating {
            return None;
        }
        let pid = self.shown_project_for(window)?;
        (!self.workspace.project(pid)?.is_empty()).then_some(pid)
    }

    pub(super) fn arrange_project(
        &mut self,
        pid: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.arrangeable_project_for(window) != Some(pid) {
            return;
        }
        self.check_arrange_notices(Some(cx.background_executor().now()));
        let owner = window.window_handle().window_id();
        let Some(project) = self.workspace.project(pid) else {
            return;
        };
        let docked: HashSet<_> = project.instances().into_iter().collect();
        let keys = window.focused(cx);
        let held = keys
            .as_ref()
            .and_then(|keys| self.pane_holding(keys, window, cx))
            .filter(|id| docked.contains(id));
        let browser_address = held
            .and_then(|id| self.browsers.get(&id))
            .is_some_and(|view| view.read(cx).address_focused(window, cx));
        let replacement = project.layout.as_ref().and_then(|tree| {
            let kinds = self
                .workspace
                .instances
                .iter()
                .filter(|i| i.project_id == pid && docked.contains(&i.id))
                .map(|i| {
                    (
                        i.id,
                        match i.kind {
                            InstanceKind::Terminal => ArrangeTab::Session,
                            InstanceKind::Editor | InstanceKind::Diff | InstanceKind::Browser => {
                                ArrangeTab::Page
                            }
                        },
                    )
                })
                .collect();
            let focused = [held, self.active_instance, project.last_focused_instance]
                .into_iter()
                .flatten()
                .find(|id| docked.contains(id));
            // Use geometry only for the rendered placement in this window and viewport.
            // Maximized layouts hide some of the panes, so use saved proportions there.
            let grids = self.pane_grids.borrow();
            let positions = grids
                .drawn_layout(pid, window)
                .filter(|layout| {
                    !self.maximized.is_some_and(|id| docked.contains(&id))
                        && same_placement(&layout.tree, tree)
                })
                .map(|layout| layout.positions.borrow());
            arrange_project_layout(tree, focused, &kinds, positions.as_deref())
        });
        let Some(after) = replacement else {
            // A second invocation leaves the original Undo and deadline intact.
            if let Some(notice) = self.arrange_notices.get_mut(&pid)
                && notice.owner == owner
                && notice.undo.is_some()
            {
                notice.message = t("Already arranged");
            } else {
                self.show_arrange_notice(pid, owner, t("Already arranged"), None, cx);
            }
            cx.notify();
            return;
        };
        let project = self
            .workspace
            .project_mut(pid)
            .expect("arranged project's tree");
        let before = project
            .layout
            .replace(after.clone())
            .expect("arranged tree");
        let maximized = self.maximized.filter(|id| docked.contains(id));
        let active = self.active_instance.filter(|id| docked.contains(id));
        let undo = match self
            .arrange_notices
            .get_mut(&pid)
            .and_then(|n| n.undo.take())
        {
            Some(mut first) => {
                // Reclassification can change the result while the first Undo
                // is live. Keep everything that restores the user's layout.
                first.after = after;
                first.after_maximized = maximized;
                first
            }
            None => ArrangeUndo {
                active,
                remembered: project.last_focused_instance,
                held,
                keys,
                browser_address,
                before,
                after,
                maximized,
                after_maximized: maximized,
            },
        };
        // A different window can own the app-wide active ID. Its front tab
        // must stay put; the arranged tree already selects this window's tab.
        if (self.active_instance.is_none() || active.is_some())
            && let Some(held) = held
        {
            self.active_instance = Some(held);
        }
        self.show_arrange_notice(pid, owner, t("Project arranged"), Some(undo), cx);
        self.finish_arrange(cx);
    }

    /// The new front tabs determine which native browser views are visible.
    fn finish_arrange(&mut self, cx: &mut Context<Self>) {
        self.persist();
        self.sync_browser_visibility(cx);
        cx.notify();
    }

    fn show_arrange_notice(
        &mut self,
        pid: Uuid,
        owner: WindowId,
        message: SharedString,
        undo: Option<ArrangeUndo>,
        cx: &mut Context<Self>,
    ) {
        let duration = if undo.is_some() {
            UNDO_TIME
        } else {
            Duration::from_secs(4)
        };
        let expires = cx.background_executor().now() + duration;
        let timer = cx.background_executor().timer(duration);
        self.arrange_notices.insert(
            pid,
            ArrangeNotice {
                owner,
                expires,
                message,
                undo,
            },
        );
        cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |this, cx| {
                if this
                    .arrange_notices
                    .get(&pid)
                    .is_some_and(|n| n.expires == expires)
                {
                    this.arrange_notices.remove(&pid);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Persistence catches edits even between frames (including close then
    /// reopen). Rendering also catches transient changes, such as maximizing.
    /// Check again on click in case a previous frame still offers the button.
    pub(super) fn check_arrange_notices(&mut self, now: Option<Instant>) {
        self.arrange_notices.retain(|pid, notice| {
            let Some(project) = self.workspace.project(*pid) else {
                return false;
            };
            // A project changing windows rebuilds its window-bound inputs.
            // Its original focus belongs to the old window.
            let owner = self
                .secondary_windows
                .iter()
                .find(|s| s.pid == *pid)
                .map(|s| s.window_id)
                .or_else(|| self.main_window.map(|w| w.window_id()));
            if now.is_some_and(|now| now >= notice.expires)
                || self.opening_project_windows.contains(pid)
                || owner.is_some_and(|window| window != notice.owner)
            {
                return false;
            }
            let Some(undo) = &notice.undo else {
                return true;
            };
            let tree = project.layout.as_ref();
            let maximized = self
                .maximized
                .filter(|id| tree.is_some_and(|t| t.leaf_containing(*id).is_some()));
            let same_maximized = maximized == undo.after_maximized
                || maximized
                    .zip(undo.after_maximized)
                    .is_some_and(|(now, old)| {
                        undo.after
                            .tab_group(old)
                            .is_some_and(|group| group.contains(&now))
                    });
            if same_maximized && tree.is_some_and(|tree| same_placement(tree, &undo.after)) {
                return true;
            }
            let current: HashSet<_> = project.instances().into_iter().collect();
            let arranged: HashSet<_> = undo.after.collect_instances().into_iter().collect();
            notice.message = if current == arranged {
                t("Layout changed. Undo unavailable.")
            } else {
                t("Tabs changed. Undo unavailable.")
            };
            notice.undo = None;
            true
        });
    }

    pub(super) fn undo_arrange(&mut self, pid: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        self.check_arrange_notices(Some(cx.background_executor().now()));
        if self.arrangeable_project_for(window) != Some(pid) {
            return;
        }
        let Some(notice) = self.arrange_notices.get_mut(&pid) else {
            return;
        };
        if notice.owner != window.window_handle().window_id() {
            return;
        }
        let Some(undo) = notice.undo.take() else {
            cx.notify();
            return;
        };
        self.arrange_notices.remove(&pid);
        let project = self
            .workspace
            .project_mut(pid)
            .expect("checked Undo project");
        let saved_active = undo
            .active
            .or(undo.held)
            .or(undo
                .remembered
                .filter(|id| undo.before.leaf_containing(*id).is_some()))
            .or_else(|| undo.before.first_instance());
        let visible = undo.before.shown_tabs(saved_active, undo.maximized);
        if self
            .active_instance
            .is_none_or(|id| undo.after.leaf_containing(id).is_some())
        {
            self.active_instance = saved_active;
        }
        if let Some(maximized) = undo.maximized {
            self.maximized = Some(maximized);
        }
        project.layout = Some(undo.before);
        project.last_focused_instance = undo.remembered;
        let root = self.workspace_window_focus(window);
        let chrome = undo.keys.as_ref().filter(|saved| {
            // The filter can still be in the previous frame when its panel
            // has just closed. The old handle is no longer a place to type.
            let filter_closed = *saved == &self.file_browser_input.read(cx).focus_handle(cx)
                && !self.show_file_browser;
            undo.held.is_none() && !filter_closed && root.contains(saved, window)
        });
        if let Some(keys) = chrome {
            window.focus(keys, cx);
        } else if let Some(iid) = undo.held.or_else(|| {
            saved_active
                .filter(|id| visible.contains(id))
                .or_else(|| visible.first().copied())
        }) {
            // The address may not appear in the previous frame's focus tree.
            // Resolve it directly from the restored pane's current view.
            let address = undo
                .browser_address
                .then(|| self.browsers.get(&iid)?.read(cx).address_focus_handle(cx))
                .flatten();
            let child = undo.keys.filter(|saved| {
                undo.held.is_some() && self.pane_holding(saved, window, cx) == Some(iid)
            });
            // The startup cue occupies this pane in place of its terminal.
            // Keep the keyboard on the visible workspace until it can draw.
            let loading = self.terminal_is_loading(iid, cx)
                && self
                    .terminals
                    .get(&iid)
                    .is_some_and(|view| !view.read(cx).has_visible_content());
            let input = if loading {
                Some(root.clone())
            } else {
                address.or(child)
            };
            self.focus_instance_input(iid, input, window, cx);
        } else {
            window.focus(root, cx);
        }
        self.finish_arrange(cx);
    }

    /// The toast occupies title-bar space, outside the webview and pane grid.
    pub(super) fn render_arrange_notice(
        &self,
        pid: Uuid,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let notice = self.arrange_notices.get(&pid)?;
        if notice.owner != window.window_handle().window_id()
            || self.arrangeable_project_for(window) != Some(pid)
        {
            return None;
        }
        Some(
            div()
                .id("arrange-notice")
                .role(Role::Group)
                .accessibility_id("muxel.arrange-notice")
                .aria_label(notice.message.clone())
                .flex()
                .items_center()
                .min_w_0()
                .gap_1()
                .px_2()
                .py_0p5()
                .border_1()
                .border_color(cx.theme().border)
                .rounded(cx.theme().radius)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .min_w_0()
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .text_xs()
                        .child(notice.message.clone()),
                )
                .children(notice.undo.is_some().then(|| {
                    div().debug_selector(|| "undo-arrange".into()).child(
                        Button::new("undo-arrange")
                            .accessibility_id("muxel.undo-arrange")
                            .xsmall()
                            .ghost()
                            .label(t("Undo"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.undo_arrange(pid, window, cx)
                            })),
                    )
                }))
                .into_any_element(),
        )
    }
}
