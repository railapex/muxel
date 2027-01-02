//! Close resources now. Undo and the Closed shelf need only their addresses.
use super::*;
use std::borrow::Cow;

pub(super) type Closed = HashMap<Uuid, Reopen>;
pub(super) type Reopen = Vec<Tab>;

pub(super) struct Tab {
    pub id: Uuid,
    target: Target,
    siblings: Arc<[Uuid]>,
}

pub(super) enum Target {
    File(PathBuf),
    Diff(PathBuf),
    Page(String, Option<String>),
}

impl MuxelApp {
    pub(super) fn opened_by_sessions(
        &self,
        named: HashSet<Uuid>,
    ) -> impl Iterator<Item = &Instance> {
        let sessions: HashMap<_, _> = self
            .workspace
            .instances
            .iter()
            .filter(|p| p.kind == InstanceKind::Terminal && named.contains(&p.id))
            .map(|p| (p.id, p.project_id))
            .collect();
        self.workspace.instances.iter().filter(move |p| {
            p.kind != InstanceKind::Terminal
                && !named.contains(&p.id)
                && p.opened_by.and_then(|id| sessions.get(&id)) == Some(&p.project_id)
                && !self.is_closing(p.id)
        })
    }

    fn protect_in_use(&self, kept: &mut HashSet<Uuid>, cx: &App) {
        kept.extend(self.pending_editor_redock.iter().map(|p| p.0));
        kept.extend(self.pending_editor_rebuild.iter().map(|p| p.0));
        kept.extend(self.pending_browser_redock.iter().map(|p| p.0));
        if let Some(front) = cx.active_window() {
            let popup = self.popouts.iter().find(|(_, p)| front == p.window.into());
            kept.extend(
                popup
                    .map(|(&id, _)| id)
                    .or_else(|| self.pane_to_type_in(front.window_id())),
            );
        }
    }

    fn reopen_target(
        &self,
        pane: &Instance,
        roots: &HashSet<Cow<'_, Path>>,
        cx: &App,
    ) -> Option<Target> {
        let id = pane.id;
        Some(match pane.kind {
            InstanceKind::Terminal => return None,
            InstanceKind::Editor => {
                let ed = self.close_editor(id)?.read(cx);
                let path = ed.path()?;
                if self.files_host(pane.project_id).is_some()
                    || self.web.shared_editors.contains(&id)
                    || !ed.can_reopen_from_disk(cx)
                    || (!roots.is_empty()
                        && integrations::worktree_path_key(path)
                            .ancestors()
                            .any(|dir| roots.contains(dir)))
                {
                    return None;
                }
                Target::File(path.to_owned())
            }
            InstanceKind::Diff => Target::Diff(pane.editor_path.clone()?),
            InstanceKind::Browser => {
                if pane.project_file.is_some() && self.files_host(pane.project_id).is_some() {
                    return None;
                }
                let url = pane.browser_url.clone();
                #[cfg(not(target_os = "linux"))]
                let url = if let Some(page) = self.browser_view(id) {
                    let page = page.read(cx);
                    if page.has_native_keyboard(cx) {
                        return None;
                    }
                    Some(page.current_url(cx))
                } else {
                    url
                };
                Target::Page(url?, pane.project_file.clone())
            }
        })
    }

    pub(super) fn close_opened(
        &mut self,
        ids: &[Uuid],
        kept: &[Uuid],
        cx: &mut Context<Self>,
    ) -> Closed {
        let mut closed = Closed::new();
        if self.asker().is_some() {
            return closed;
        }
        let mut kept: HashSet<_> = kept.iter().copied().collect();
        self.protect_in_use(&mut kept, cx);
        let mut leaving: HashSet<_> = ids.iter().copied().collect();
        let mut candidates = self
            .opened_by_sessions(leaving.clone())
            .filter(|p| !kept.contains(&p.id))
            .peekable();
        if candidates.peek().is_none() {
            return closed;
        }
        // A clean last-user worktree can be removed without a Discard question.
        let roots = self
            .workspace
            .instances
            .iter()
            .filter_map(|pane| {
                if !(leaving.contains(&pane.id) || self.is_closing(pane.id))
                    || self.files_host(pane.project_id).is_some()
                {
                    return None;
                }
                let Some(wid) = pane.worktree_id else {
                    return pane.worktree_path.as_deref();
                };
                if self
                    .deferred_worktree_dispose
                    .get(&pane.project_id)
                    .and_then(|answers| answers.get(&wid))
                    .is_some_and(|a| a.covers(pane.id) && !a.needs_its_close())
                {
                    return None;
                }
                self.workspace
                    .worktree(wid)
                    .map(|w| w.path.as_path())
                    .or(pane.worktree_path.as_deref())
            })
            .map(integrations::worktree_path_key)
            .collect();
        let mut projects = HashSet::new();
        let mut anchors = HashMap::<_, Vec<_>>::new();
        for p in candidates {
            let Some(target) = self.reopen_target(p, &roots, cx) else {
                continue;
            };
            leaving.insert(p.id);
            projects.insert(p.project_id);
            let anchor = match self.popouts.get(&p.id).map(|p| p.redock) {
                Some(RedockAnchor::Tab { sibling, .. }) => sibling,
                _ => p.id,
            };
            anchors.entry(anchor).or_default().push((p, target));
        }
        let mut remember = |(p, target): (&Instance, Target), siblings| {
            closed.entry(p.opened_by.unwrap()).or_default().push(Tab {
                id: p.id,
                target,
                siblings,
            });
        };
        // Visit each layout once. Even tabs with different openers share the
        // same alternatives when they came from the same group.
        let layouts = self
            .workspace
            .projects
            .iter()
            .filter(|p| projects.contains(&p.id))
            .filter_map(|p| p.layout.as_ref());
        for layout in layouts {
            layout.visit_leaves(&mut |leaf| {
                let matches = leaf.tabs.iter().filter_map(|id| anchors.remove(id));
                let mut siblings = None;
                for tab in matches.flatten() {
                    let kept = siblings.get_or_insert_with(|| {
                        leaf.tabs
                            .iter()
                            .copied()
                            .filter(|id| !leaving.contains(id))
                            .collect::<Arc<[_]>>()
                    });
                    remember(tab, kept.clone());
                }
            });
        }
        // Pop-outs can outlive their original group.
        for tab in anchors.into_values().flatten() {
            remember(tab, Arc::default());
        }
        for tab in closed.values().flatten() {
            #[cfg(not(target_os = "linux"))]
            if let Some(page) = self.browser_view(tab.id) {
                page.read(cx).keep_other_page_focused(cx);
            }
            self.close_before_save(tab.id, "close", true, cx);
        }
        closed
    }

    pub(super) fn reopen_resources(
        &self,
        owner: Uuid,
        pid: Uuid,
        list: Reopen,
        cx: &mut Context<Self>,
    ) {
        if list.is_empty() {
            return;
        }
        let workspace = self.current_workspace;
        let app = cx.weak_entity();
        cx.defer(move |cx| {
            Self::in_project_or_main(&app, Some(pid), cx, |app, window, cx| {
                if app.current_workspace != workspace || app.has_gone(owner) {
                    return;
                }
                for tab in list {
                    let siblings = Some(tab.siblings.as_ref());
                    let result =
                        app.open_background_tab(pid, tab.target, Some(owner), siblings, window, cx);
                    if let Err(name) = result {
                        app.add_event(NotifKind::Error, t("Could not reopen"), name);
                    }
                }
                app.project_panes_changed(cx);
                app.persist();
                cx.notify();
            });
        });
    }
}
