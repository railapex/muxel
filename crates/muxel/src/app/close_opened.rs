//! Close resources now. Undo and the Closed shelf need only their addresses.
use super::*;
use crate::editor::read_text_file;

pub(super) type Checked = HashMap<Uuid, (PathBuf, String)>;
pub(super) type Closed = HashMap<Uuid, Vec<Resource>>;

/// Store addresses, never a buffer, a webview or a second held pane.
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Resource {
    pub id: Uuid,
    project: Uuid,
    group: Option<Uuid>,
    target: Target,
}

#[derive(serde::Serialize, serde::Deserialize)]
enum Target {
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

    /// Start the reads only when the client probe has returned. Never use
    /// a stamp alone or the editor's last saved copy as evidence.
    pub(super) fn check_opened_files(
        &self,
        ids: &[Uuid],
        cx: &App,
    ) -> Option<impl std::future::Future<Output = Checked> + use<>> {
        if self.web.is_used() || self.asker().is_some() {
            return None;
        }
        let files: HashSet<_> = self
            .opened_by_sessions(ids.iter().copied().collect())
            .filter(|p| p.kind == InstanceKind::Editor)
            .map(|p| p.id)
            .collect();
        if files.is_empty() {
            return None;
        }
        let jobs: Vec<_> = self
            .resource_poll_jobs(cx)
            .into_iter()
            .filter(|(iid, ..)| files.contains(iid))
            .collect();
        if jobs.is_empty() {
            return None;
        }
        // Even a clean worktree can disappear along with its last session.
        let roots: Vec<_> = ids
            .iter()
            .filter_map(|id| {
                let p = self.workspace.instance(*id)?;
                if self.files_host(p.project_id).is_some() {
                    return None;
                }
                let tree = p.worktree_id.and_then(|id| self.workspace.worktree(id));
                if let Some(w) = tree
                    && self
                        .deferred_worktree_dispose
                        .get(&w.project_id)
                        .and_then(|answers| answers.get(&w.id))
                        .is_some_and(|answer| answer.covers(*id) && !answer.needs_its_close())
                {
                    return None;
                }
                tree.map(|w| &w.path).or(p.worktree_path.as_ref()).cloned()
            })
            .collect();
        let executor = cx.background_executor().clone();
        Some(async move {
            executor
                .spawn(async move {
                    let Ok(real_roots) = roots
                        .iter()
                        .map(|p| p.canonicalize())
                        .collect::<Result<Vec<_>, _>>()
                    else {
                        return Checked::new();
                    };
                    jobs.into_iter()
                        .filter_map(|(id, path, _, limit)| {
                            let real = path.canonicalize().ok()?;
                            if !real.is_file()
                                || roots.iter().any(|root| path.starts_with(root))
                                || real_roots.iter().any(|root| real.starts_with(root))
                            {
                                return None;
                            }
                            let text = read_text_file(&path, limit).ok()??;
                            Some((id, (path, text)))
                        })
                        .collect()
                })
                .await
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

    fn reopen_target(&self, pane: &Instance, disk: &Checked, cx: &App) -> Option<Target> {
        let id = pane.id;
        Some(match pane.kind {
            InstanceKind::Terminal => return None,
            InstanceKind::Editor => {
                let (path, text) = disk.get(&id)?;
                let ed = self.close_editor(id)?.read(cx);
                if self.files_host(pane.project_id).is_some()
                    || ed.path() != Some(path.as_path())
                    || ed.is_dirty(cx)
                    || ed.lacks_text()
                    || ed.max_bytes().is_none()
                    || ed.text(cx) != *text
                {
                    return None;
                }
                Target::File(path.clone())
            }
            InstanceKind::Diff => Target::Diff(pane.editor_path.clone()?),
            InstanceKind::Browser => {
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
        disk: Checked,
        cx: &mut Context<Self>,
    ) -> Closed {
        let mut closed = Closed::new();
        // The web panel has a keyboard and drafts we cannot see.
        if self.web.is_used() || self.asker().is_some() {
            return closed;
        }
        let mut kept: HashSet<_> = kept.iter().copied().collect();
        self.protect_in_use(&mut kept, cx);
        let mut leaving = HashSet::new();
        for pane in self.opened_by_sessions(ids.iter().copied().collect()) {
            let id = pane.id;
            if kept.contains(&id) {
                continue;
            }
            let Some(target) = self.reopen_target(pane, &disk, cx) else {
                continue;
            };
            leaving.insert(id);
            closed
                .entry(pane.opened_by.unwrap())
                .or_default()
                .push(Resource {
                    id,
                    project: pane.project_id,
                    group: None,
                    target,
                });
        }
        // Choose a surviving sibling before any close changes the layout.
        // A vanished group falls back to the restored session's group.
        for pane in closed.values_mut().flatten() {
            let anchor = match self.popouts.get(&pane.id).map(|p| p.redock) {
                Some(RedockAnchor::Tab { sibling, .. }) => sibling,
                _ => pane.id,
            };
            pane.group = self
                .workspace
                .project(pane.project)
                .and_then(|p| p.layout.as_ref()?.tab_group(anchor))
                .and_then(|tabs| tabs.iter().find(|other| !leaving.contains(*other)).copied());
        }
        for pane in closed.values().flatten() {
            #[cfg(not(target_os = "linux"))]
            if let Some(page) = self.browser_view(pane.id) {
                page.read(cx).keep_other_page_focused(cx);
            }
            self.close_instance(pane.id, cx);
        }
        closed
    }

    pub(super) fn reopen_resources(
        &self,
        owner: Uuid,
        list: Vec<Resource>,
        cx: &mut Context<Self>,
    ) {
        if list.is_empty() {
            return;
        }
        let workspace = self.current_workspace;
        let app = cx.weak_entity();
        cx.defer(move |cx| {
            let pid = list[0].project;
            Self::in_project_or_main(&app, Some(pid), cx, |app, window, cx| {
                if app.current_workspace != workspace || app.has_gone(owner) {
                    return;
                }
                for pane in list {
                    if let Err(name) = app.reopen_resource(owner, pane, window, cx) {
                        app.add_event(NotifKind::Error, t("Could not reopen"), name);
                    }
                }
                app.project_panes_changed(cx);
                app.persist();
                cx.notify();
            });
        });
    }

    fn reopen_resource(
        &mut self,
        owner: Uuid,
        pane: Resource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let pid = pane.project;
        let mut new = match pane.target {
            Target::File(path) => {
                if self.find_open_editor(pid, &path, cx).is_some() {
                    return Ok(());
                }
                if self.files_host(pid).is_some() || !path.is_file() {
                    return Err(path.display().to_string());
                }
                Instance::editor(pid, Some(path))
            }
            Target::Diff(dir) => {
                let host = self.files_host(pid);
                if host.is_none() && !dir.is_dir() {
                    return Err(dir.display().to_string());
                }
                if self.editor_views().any(|(i, v)| {
                    v.read(cx).diff_dir() == Some(dir.as_path()) && self.shows_files_of(i, host)
                }) {
                    return Ok(());
                }
                Instance::diff(pid, dir)
            }
            Target::Page(url, file) => {
                if !self.embeds_pages() {
                    return Err(url);
                }
                #[cfg(not(target_os = "linux"))]
                if self.browser_showing(pid, &url, cx).is_some() {
                    return Ok(());
                }
                let mut page = Instance::browser(pid, url.clone());
                page.project_file = file;
                page.title = crate::browser::tab_label(&url);
                page
            }
        };
        let id = new.id;
        let Some(project) = self.workspace.project_mut(pid) else {
            return Err(new.title);
        };
        let tab = pane
            .group
            .filter(|&id| {
                project
                    .layout
                    .as_ref()
                    .is_some_and(|l| l.tab_group(id).is_some())
            })
            .unwrap_or(owner);
        if !muxel_core::control::place_new_pane(&mut project.layout, Some(tab), id, None, true) {
            return Err(new.title);
        }
        new.record_opener(Some(owner), chrono::Utc::now().timestamp_millis());
        if new.kind == InstanceKind::Browser {
            self.waiting_pages.insert(id);
        }
        self.record_opened_instance(new);
        self.spawn_project_pane(id, window, cx);
        Ok(())
    }
}
