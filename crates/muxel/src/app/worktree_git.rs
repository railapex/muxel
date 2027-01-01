//! Reserve a worktree while Git is running, including time spent waiting
//! for other work on the same repository and checking where panes resume.
use super::{MuxelApp, NotifKind, WorktreeDispose, WorktreeDisposeAction};
use crate::i18n::{t, tf};
use crate::integrations::{self, RepoLoc};
use futures::lock::OwnedMutexGuard;
use gpui::{Context, SharedString};
use muxel_core::Worktree;
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Step {
    Commit,
    Merge,
    MergeInto,
    Check,
    Remove,
    Legacy,
}

pub(super) struct Job {
    id: Uuid,
    project: Uuid,
    name: String,
    path: PathBuf,
    branch: Option<String>,
    step: Step,
    /// Keep the same repository turn through a commit or merge, the final
    /// pane check and removal. A second checkout waits for all three.
    turn: Option<OwnedMutexGuard<()>>,
    pub(super) last_pane_closed: bool,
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
            turn: None,
            last_pane_closed: false,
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
            && (matches!(self.step, Step::MergeInto | Step::Check)
                || (app.workspace.instances_using(self.id).is_empty()
                    && !app.worktree_close_pending(self.id)))
    }

    pub(super) fn removing_in(&self, folder: &std::path::Path) -> bool {
        matches!(self.step, Step::Remove | Step::Legacy) && folder.starts_with(&self.path)
    }

    pub(super) fn label(&self) -> SharedString {
        match self.step {
            Step::Commit => t("Committing…"),
            Step::Merge | Step::MergeInto => t("Merging…"),
            Step::Check => t("Checking…"),
            Step::Remove | Step::Legacy => t("Removing…"),
        }
    }

    pub(super) fn description(&self) -> String {
        format!("{} — {}", self.name, self.label())
    }
}

impl MuxelApp {
    /// A project can't be moved or forgotten halfway through a hook.
    pub(super) fn git_busy_in(&mut self, project: Option<Uuid>, cx: &mut Context<Self>) -> bool {
        let busy = self
            .worktrees_going
            .values()
            .find(|job| project.is_none_or(|p| p == job.project))
            .map(Job::description);
        busy.is_some_and(|detail| {
            self.add_event(NotifKind::Error, t("Worktree busy"), detail);
            cx.notify();
            true
        })
    }

    pub(super) fn run_worktree_git<T: Send + 'static>(
        &mut self,
        mut job: Job,
        loc: RepoLoc,
        work: impl FnOnce(&RepoLoc) -> T + Send + 'static,
        finish: impl FnOnce(&mut Self, T, OwnedMutexGuard<()>, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let wid = job.id;
        if self.confirm_quit || self.restart_in_progress() || self.worktree_going(wid, cx) {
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
        let turn = job.turn.take();
        self.worktrees_going.insert(wid, job);
        cx.notify();
        let done = self.when_done();
        let wait = cx.background_executor().spawn(async move {
            let turn = match turn {
                Some(turn) => turn,
                None => integrations::worktree_turn(&loc).await,
            };
            (turn, loc)
        });
        cx.spawn(async move |this, cx| {
            let (turn, loc) = wait.await;
            // A pane can have opened or moved while another worktree's hook ran.
            let users = if removing && matches!(loc, RepoLoc::Local(_)) {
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
                let job = app.worktrees_going.remove(&wid);
                cx.notify();
                if workspace != app.current_workspace {
                    return;
                }
                if let Some(result) = result {
                    finish(app, result, turn, cx);
                    // The last pane can close during a panel merge. Keep its files
                    // for the merge's removal question, or for a later review.
                    if job.is_some_and(|j| j.last_pane_closed)
                        && matches!(step, Step::MergeInto | Step::Check)
                        && !app.worktrees_going.contains_key(&wid)
                        && app.workspace.instances_using(wid).is_empty()
                        && !app.finish_deferred_worktree_dispose(wid, cx)
                    {
                        app.keep_worktree(wid, cx);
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
        let job = Job {
            id: Uuid::new_v4(),
            project,
            name: path.display().to_string(),
            path: path.clone(),
            branch: None,
            step: Step::Legacy,
            turn: None,
            last_pane_closed: false,
        };
        self.run_worktree_git(
            job,
            RepoLoc::Local(root.clone()),
            move |_| {
                let landed = integrations::unlanded_work(&root, &path, None, None)
                    .is_ok_and(|work| work.is_none() && !work.submodules);
                let left = landed.then(|| integrations::remove_clean_worktree(&root, &path));
                (path, left)
            },
            |app, (path, left), _, _| {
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
        cx: &mut Context<Self>,
    ) {
        let wid = d.wid;
        if self.worktree_going(wid, cx)
            || !self.workspace.instances_using(wid).is_empty()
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
        let (step, message) = match action {
            WorktreeDisposeAction::Keep => return self.keep_worktree(wid, cx),
            WorktreeDisposeAction::Discard => {
                return self.discard_worktree_and_branch(w, d.root, cx);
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
                let result = if step == Step::Merge {
                    merge_and_close(loc, &d, &message, &mut committed)
                } else {
                    let result = Self::commit_disposed_worktree(&d, &message);
                    committed = result.is_ok();
                    result
                };
                (result, committed.then_some(message), d.root)
            },
            move |app, (result, used, root), turn, cx| {
                // A commit can succeed even if the merge fails. Never clear a newer draft.
                if used.is_some_and(|message| app.commit_draft(wid, cx) == message) {
                    app.forget_commit_draft(wid);
                }
                if let Err(error) = result {
                    log::warn!("worktree disposal failed, keeping it: {error}");
                    app.add_event(NotifKind::Error, t("Worktree kept"), error.to_string());
                    return app.keep_worktree(wid, cx);
                }
                app.remove_after_worktree_commit(w, root, target, turn, cx);
            },
            cx,
        );
    }

    /// Recheck after the hook and the pane scan. A commit alone leaves its
    /// branch, and Git must be free to refuse a dirty or locked folder.
    pub(super) fn remove_after_worktree_commit(
        &mut self,
        w: Worktree,
        root: PathBuf,
        target: Option<String>,
        turn: OwnedMutexGuard<()>,
        cx: &mut Context<Self>,
    ) {
        let wid = w.id;
        self.run_worktree_git(
            Job {
                turn: Some(turn),
                ..Job::new(&w, Step::Remove)
            },
            RepoLoc::Local(root.clone()),
            move |loc| {
                if let Some(target) = &target {
                    let left = integrations::left_behind(loc, &w.path, &w.branch, target);
                    if let Some(detail) = Self::worktree_left_note(&w.name, target, left) {
                        return Err(detail);
                    }
                }
                let left = integrations::remove_clean_worktree(&root, &w.path);
                let branch = target.map(|target| {
                    let gone = !integrations::removal_refused(&left)
                        && integrations::delete_landed_branch(&root, &w.branch, &target);
                    (w.branch, gone)
                });
                let held_in = branch
                    .as_ref()
                    .and_then(|(branch, gone)| held_in(loc, &left, branch, *gone));
                Ok((w.path, left, branch, held_in))
            },
            move |app, result, _, cx| match result {
                Err(detail) => {
                    app.add_event(NotifKind::Error, t("Worktree kept"), detail);
                    app.keep_worktree(wid, cx);
                }
                Ok((path, left, branch, held_in)) => {
                    app.finish_worktree_removal(
                        wid,
                        &path,
                        left,
                        branch.as_ref().map(|(b, gone)| (b.as_str(), *gone)),
                        held_in,
                        cx,
                    );
                }
            },
            cx,
        );
    }
}

pub(super) fn held_in(
    loc: &RepoLoc,
    left: &Result<(), integrations::WorktreeLeft>,
    branch: &str,
    gone: bool,
) -> Option<String> {
    if gone || integrations::removal_refused(left) || matches!(loc, RepoLoc::Remote(_)) {
        return None;
    }
    integrations::checked_out_in(loc, branch).ok()?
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

fn merge_and_close(
    root: &RepoLoc,
    d: &WorktreeDispose,
    message: &str,
    committed: &mut bool,
) -> anyhow::Result<()> {
    check_target(root, &d.base_label)?;
    // With its folder deleted by hand, only its branch is left.
    if d.path.try_exists()? {
        let worktree = RepoLoc::Local(d.path.clone());
        anyhow::ensure!(
            integrations::checked_out_branch(&worktree).as_ref() == Some(&d.branch),
            "{}",
            tf(
                "{name} isn't on its branch {branch}, so nothing was merged.",
                &[("name", &d.name), ("branch", &d.branch)]
            )
        );
        if integrations::uncommitted_files(&worktree)? > 0 {
            MuxelApp::commit_disposed_worktree(d, message)?;
            *committed = true;
        }
    }
    // A hook can take time, or itself switch the project to another branch.
    check_target(root, &d.base_label)?;
    integrations::merge_branch(root, &d.branch)?;
    Ok(())
}
