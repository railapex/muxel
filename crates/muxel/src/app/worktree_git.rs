//! A Git operation owns the whole repository until the window receives its result.
use super::{MuxelApp, NotifKind, WorktreeDispose, WorktreeDisposeAction};
use crate::i18n::{t, tf};
use crate::integrations::{self, RepoLoc, WorktreeState};
use gpui::{Context, SharedString};
use muxel_core::Worktree;
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Step {
    Commit,
    Merge,
    MergeInto,
    Project,
    Remove,
    Legacy,
}

pub(super) enum Removal {
    Automatic,
    Committed,
    Merged(String),
    Discard,
    Delete,
}

pub(super) struct Job {
    id: Uuid,
    project: Uuid,
    name: String,
    path: PathBuf,
    branch: Option<String>,
    step: Step,
}

impl Job {
    pub(super) fn new(w: &Worktree, step: Step) -> Self {
        Self {
            id: w.id,
            project: w.project_id,
            name: w.name.clone(),
            path: w.path.clone(),
            branch: Some(w.branch.clone()),
            step,
        }
    }

    /// Recheck the identity we reserved before doing anything to the files.
    fn ready(&self, app: &MuxelApp, loc: &RepoLoc) -> bool {
        let Some(project) = app.workspace.project(self.project) else {
            return false;
        };
        let same_repo = match (loc, &project.remote) {
            (RepoLoc::Local(root), None) => root == &project.root_path,
            (RepoLoc::Remote(remote), Some(r)) => {
                r.host_id == remote.host.id && r.remote_root == remote.remote_path
            }
            _ => false,
        };
        if !same_repo {
            return false;
        }
        let Some(branch) = &self.branch else {
            return !project.close_pending_in(&self.path)
                && !app
                    .workspace
                    .instances
                    .iter()
                    .any(|i| i.worktree_path.as_ref() == Some(&self.path))
                && !app.workspace.worktrees.iter().any(|w| w.path == self.path);
        };
        let Some(w) = app.workspace.worktree(self.id) else {
            return false;
        };
        w.project_id == self.project
            && w.path == self.path
            && &w.branch == branch
            && (self.step == Step::MergeInto
                || (app.workspace.instances_using(self.id).is_empty()
                    && app
                        .workspace
                        .joined_worktrees
                        .get(&self.id)
                        .is_none_or(std::collections::HashSet::is_empty)
                    && !app.worktree_close_pending(self.id)))
    }

    pub(super) fn removing_in(&self, folder: &std::path::Path) -> bool {
        matches!(self.step, Step::Remove | Step::Legacy) && folder.starts_with(&self.path)
    }

    pub(super) fn label(&self) -> SharedString {
        match self.step {
            Step::Commit => t("Committing…"),
            Step::Merge | Step::MergeInto => t("Merging…"),
            Step::Project => t("Running Git…"),
            Step::Remove | Step::Legacy => t("Removing…"),
        }
    }

    pub(super) fn description(&self) -> String {
        format!("{} — {}", self.name, self.label())
    }

    pub(super) fn busy_note(&self) -> String {
        tf(
            "{operation} Wait for Git to finish and try again.",
            &[("operation", &self.description())],
        )
    }
}

impl MuxelApp {
    /// Decide in the window, before closing panes or handing work to a worker.
    /// A checkout and a merge both change HEAD, even in different projects.
    pub(super) fn git_busy_in(&mut self, project: Option<Uuid>, cx: &mut Context<Self>) -> bool {
        let busy = self.worktrees_going.values().find(|job| {
            project.is_none_or(|pid| {
                if pid == job.project {
                    return true;
                }
                let Some(a) = self.workspace.project(pid) else {
                    return false;
                };
                let Some(b) = self.workspace.project(job.project) else {
                    return false;
                };
                match (&a.remote, &b.remote) {
                    (None, None) => {
                        integrations::repository_dir(&a.root_path)
                            == integrations::repository_dir(&b.root_path)
                    }
                    (Some(a), Some(b)) => a.host_id == b.host_id && a.remote_root == b.remote_root,
                    _ => false,
                }
            })
        });
        let Some(job) = busy else { return false };
        self.add_event(NotifKind::Error, t("Worktree busy"), job.busy_note());
        cx.notify();
        true
    }

    pub(super) fn begin_project_git(&mut self, pid: Uuid, cx: &mut Context<Self>) -> bool {
        if self.git_busy_in(Some(pid), cx) || self.confirm_quit || self.restart_in_progress() {
            return false;
        }
        let Some(p) = self.workspace.project(pid) else {
            return false;
        };
        self.worktrees_going.insert(
            pid,
            Job {
                id: pid,
                project: pid,
                name: p.name.clone(),
                path: p.root_path.clone(),
                branch: None,
                step: Step::Project,
            },
        );
        cx.notify();
        true
    }

    pub(super) fn answer_state(
        &mut self,
        w: &Worktree,
        root: &std::path::Path,
        cx: &mut Context<Self>,
    ) -> Option<WorktreeState> {
        match WorktreeState::read(root, &w.path, &w.branch) {
            Ok(state) => Some(state),
            Err(e) => {
                self.add_event(NotifKind::Error, t("Worktree kept"), e.to_string());
                if self.workspace.instances_using(w.id).is_empty() {
                    self.keep_worktree(w.id, cx);
                }
                cx.notify();
                None
            }
        }
    }

    pub(super) fn run_worktree_git<T: Send + 'static>(
        &mut self,
        job: Job,
        loc: RepoLoc,
        work: impl FnOnce(&RepoLoc) -> anyhow::Result<T> + Send + 'static,
        finish: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let wid = job.id;
        if self.confirm_quit
            || self.restart_in_progress()
            || self.git_busy_in(Some(job.project), cx)
        {
            return;
        }
        if job.step == Step::Remove && self.keep_worktree_for_pending_close(wid, cx) {
            return;
        }
        let workspace = self.current_workspace;
        let step = job.step;
        let folder = job.path.clone();
        let registered = (step != Step::Legacy).then_some(wid);
        let removing = matches!(step, Step::Remove | Step::Legacy);
        if step != Step::MergeInto {
            self.workspace.joined_worktrees.remove(&wid);
        }
        self.worktrees_going.insert(wid, job);
        cx.notify();
        let done = self.when_done();
        cx.spawn(async move |this, cx| {
            // A pane can have opened or moved while a hook ran.
            let users = if step != Step::MergeInto && matches!(loc, RepoLoc::Local(_)) {
                Self::check_worktree_users(&this, &folder, cx).await
            } else {
                Ok(())
            };
            let ready = this.update(cx, |app, _| {
                workspace == app.current_workspace
                    && app
                        .worktrees_going
                        .get(&wid)
                        .is_some_and(|job| job.ready(app, &loc))
            });
            let result = if users.is_ok() && matches!(ready, Ok(true)) {
                Some(
                    cx.background_executor()
                        .spawn(async move { work(&loc) })
                        .await,
                )
            } else {
                None
            };
            done.say(&this, cx, |app, cx| {
                app.worktrees_going.remove(&wid);
                cx.notify();
                if workspace != app.current_workspace {
                    return;
                }
                if let Some(result) = result {
                    match result {
                        Ok(result) => finish(app, result, cx),
                        Err(error) => {
                            app.add_event(NotifKind::Error, t("Worktree kept"), error.to_string());
                            if let Some(wid) = registered {
                                app.keep_worktree(wid, cx);
                            }
                        }
                    }
                } else if let Err(pane) = users {
                    app.keep_for_user(registered, pane, cx);
                } else {
                    app.add_event(
                        NotifKind::Error,
                        t("Worktree kept"),
                        t("The project or its open panes changed."),
                    );
                    if let Some(wid) = registered
                        && app.workspace.instances_using(wid).is_empty()
                    {
                        app.keep_worktree(wid, cx);
                    }
                }
                if removing {
                    app.resume_worktree_diffs(&folder, cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn remove_legacy_worktree(
        &mut self,
        project: Uuid,
        root: PathBuf,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let Ok(state) = WorktreeState::read(&root, &path, "") else {
            return;
        };
        let job = Job {
            id: Uuid::new_v4(),
            project,
            name: path.display().to_string(),
            path: path.clone(),
            branch: None,
            step: Step::Legacy,
        };
        self.run_worktree_git(
            job,
            RepoLoc::Local(root.clone()),
            move |_| {
                let landed = integrations::unlanded_work(&root, &path, None, None)
                    .is_ok_and(|work| work.is_none() && !work.submodules);
                state.check(&root, &path, "")?;
                let left = landed.then(|| integrations::remove_clean_worktree(&root, &path));
                Ok((path, left))
            },
            |app, (path, left), _| {
                if let Some(left) = left {
                    app.report_worktree_removal(&path, left, None, None);
                } else {
                    log::warn!(
                        "kept legacy worktree {}: work not confirmed landed",
                        path.display()
                    );
                }
            },
            cx,
        );
    }

    pub(super) fn execute_worktree_dispose(
        &mut self,
        d: WorktreeDispose,
        action: WorktreeDisposeAction,
        state: Option<WorktreeState>,
        cx: &mut Context<Self>,
    ) {
        let wid = d.wid;
        if !self.workspace.instances_using(wid).is_empty()
            || self.keep_worktree_for_pending_close(wid, cx)
        {
            return;
        }
        let Some(w) = self.workspace.worktree(wid).cloned() else {
            return;
        };
        if w.project_id != d.project_id
            || w.path != d.path
            || w.branch != d.branch
            || self.local_root(w.project_id).ok().as_ref() != Some(&d.root)
        {
            self.add_event(
                NotifKind::Error,
                t("Worktree kept"),
                t("The worktree changed while the question was open."),
            );
            return self.keep_worktree(wid, cx);
        }
        let Some(mut state) = state else {
            return self.keep_worktree(wid, cx);
        };
        if self.git_busy_in(Some(w.project_id), cx) {
            return self.keep_worktree(wid, cx);
        }
        let (step, message) = match action {
            WorktreeDisposeAction::Keep => return self.keep_worktree(wid, cx),
            WorktreeDisposeAction::Discard => {
                return self.remove_worktree_files(
                    w,
                    RepoLoc::Local(d.root),
                    Removal::Discard,
                    Some(state),
                    cx,
                );
            }
            WorktreeDisposeAction::Commit(message) => (Step::Commit, message),
            WorktreeDisposeAction::Merge(message) => (Step::Merge, message),
        };
        let target = (step == Step::Merge).then(|| d.base_label.clone());
        self.run_worktree_git(
            Job::new(&w, step),
            RepoLoc::Local(d.root.clone()),
            move |loc| {
                let mut committed = false;
                let result = (|| -> anyhow::Result<()> {
                    let merge = step == Step::Merge;
                    let here = RepoLoc::Local(d.path.clone());
                    if merge {
                        check_target(loc, &d.base_label)?;
                        if d.path.try_exists()?
                            && integrations::checked_out_branch(&here).as_ref() != Some(&d.branch)
                        {
                            anyhow::bail!(
                                "{}",
                                tf(
                                    "{name} isn't on its branch {branch}, so nothing was merged.",
                                    &[("name", &d.name), ("branch", &d.branch)]
                                )
                            );
                        }
                    }
                    if !merge
                        || (d.path.try_exists()? && integrations::uncommitted_files(&here)? > 0)
                    {
                        Self::commit_disposed_worktree(&d, &message, &state)?;
                        committed = true;
                        state = state.after_commit(&d.root, &d.path, &d.branch)?;
                    }
                    if merge {
                        state.check(&d.root, &d.path, &d.branch)?;
                        check_target(loc, &d.base_label)?;
                        integrations::merge_branch(loc, &d.branch)?;
                    }
                    Ok(())
                })();
                Ok((result, committed.then_some(message), d.root, state))
            },
            move |app, (result, used, root, state), cx| {
                if used.is_some_and(|message| app.commit_draft(wid, cx) == message) {
                    app.forget_commit_draft(wid);
                }
                if let Err(error) = result {
                    app.add_event(NotifKind::Error, t("Worktree kept"), error.to_string());
                    return app.keep_worktree(wid, cx);
                }
                if app
                    .workspace
                    .joined_worktrees
                    .get(&wid)
                    .is_some_and(|panes| !panes.is_empty())
                {
                    app.add_event(
                        NotifKind::Error,
                        t("Worktree kept"),
                        t("A pane opened while Git was running."),
                    );
                    return app.keep_worktree(wid, cx);
                }
                let why = target.map_or(Removal::Committed, Removal::Merged);
                app.remove_worktree_files(w, RepoLoc::Local(root), why, Some(state), cx);
            },
            cx,
        );
    }

    /// All registered removals use the same pane check. Only an explicit
    /// Discard or Delete authorizes force, and only for the files answered for.
    pub(super) fn remove_worktree_files(
        &mut self,
        w: Worktree,
        loc: RepoLoc,
        why: Removal,
        state: Option<WorktreeState>,
        cx: &mut Context<Self>,
    ) {
        let panel = matches!(why, Removal::Delete);
        self.run_worktree_git(
            Job::new(&w, Step::Remove),
            loc,
            move |loc| {
                let (left, branch) = if matches!(why, Removal::Discard | Removal::Delete) {
                    let (left, gone) =
                        integrations::delete_worktree(loc, &w.path, &w.branch, state.as_ref());
                    (left, Some(gone))
                } else {
                    let (RepoLoc::Local(root), Some(state)) = (loc, state) else {
                        anyhow::bail!("missing local checkout");
                    };
                    match &why {
                        Removal::Merged(target) => {
                            let left =
                                integrations::left_behind(loc, &w.path, &w.branch, target);
                            if let Some(detail) = Self::worktree_left_note(&w.name, target, left) {
                                anyhow::bail!(detail);
                            }
                        }
                        Removal::Automatic => {
                            let work = integrations::unlanded_work(
                                root, &w.path, Some(&w.branch), w.base.as_deref(),
                            )?;
                            if work.submodules {
                                anyhow::bail!(super::worktree_submodules_note(&w.name));
                            }
                            if !work.is_none() {
                                let target = integrations::checked_out_branch(loc);
                                anyhow::bail!(super::worktree_work_note(
                                    &w.name, target.as_deref().unwrap_or("base"),
                                    work.files, work.commits,
                                ));
                            }
                        }
                        _ => {}
                    }
                    state.check(root, &w.path, &w.branch)?;
                    let left = integrations::remove_clean_worktree(root, &w.path);
                    let branch = (!matches!(why, Removal::Committed)).then(|| {
                        Ok(!integrations::removal_refused(&left)
                            && state.branch_unchanged(loc, &w.branch)
                            && match why {
                                Removal::Merged(target) => {
                                    integrations::delete_landed_branch(root, &w.branch, &target)
                                }
                                _ => integrations::delete_branch(root, &w.branch),
                            })
                    });
                    (left, branch)
                };
                let held_in = if matches!(&branch, Some(Ok(false)))
                    && !integrations::removal_refused(&left)
                    && matches!(loc, RepoLoc::Local(_))
                {
                    integrations::checked_out_in(loc, &w.branch).ok().flatten()
                } else {
                    None
                };
                Ok((w, left, branch, held_in))
            },
            move |app, (w, left, branch, held_in), cx| {
                if let Err(left) = &left
                    && app.handle_ssh_error(&left.error, None, super::SshRetry::None, cx)
                {
                    return;
                }
                let branch = branch.and_then(|gone| match gone {
                    Ok(gone) => {
                        if panel && left.is_ok() && gone {
                            let title = tf("Deleted worktree {name}", &[("name", &w.name)]);
                            app.add_event(NotifKind::Success, title, "");
                        }
                        Some((w.branch.as_str(), gone))
                    }
                    Err(why) => {
                        let detail = tf(
                            "muxel could not tell whether git deleted the branch {branch} of {name}: {error}",
                            &[
                                ("branch", &w.branch),
                                ("name", &w.name),
                                ("error", &format!("{why:#}")),
                            ],
                        );
                        app.add_event(NotifKind::Error, t("Worktree branch not confirmed"), detail);
                        None
                    }
                });
                app.finish_worktree_removal(w.id, &w.path, left, branch, held_in, cx);
            },
            cx,
        );
    }
}

fn check_target(root: &RepoLoc, asked: &str) -> anyhow::Result<()> {
    let Some(target) = integrations::checked_out_branch(root) else {
        anyhow::bail!(
            "{}",
            t("The project has no branch checked out, so nothing was merged.")
        );
    };
    anyhow::ensure!(
        target == asked,
        "{}",
        tf(
            "The project is on {target} now, not {asked}, so nothing was merged.",
            &[("target", &target), ("asked", asked)]
        )
    );
    Ok(())
}
