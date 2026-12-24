//! Git at work on a worktree, off the UI thread: the commit, the merge and the removal
//! that **Commit & close** and the like ask for, any of which a hook or a big folder can
//! make slow. Until it's done the worktree's row says what is happening, and nothing
//! else in muxel touches that worktree.
use super::{MuxelApp, NotifKind};
use crate::git_hooks::{STOPPING, Stop};
use crate::i18n::{t, tf};
use crate::integrations::{Place, WorktreeLeft, is_inside};
use gpui::prelude::*;
use gpui::{AnyElement, App, Context, SharedString, div};
use gpui_component::ActiveTheme as _;
use muxel_core::{ClaudeSessionRequest, Instance, InstanceKind, Worktree};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub(super) enum Doing {
    Commit,
    /// Into this branch of the project.
    MergeInto(String),
    Remove,
}

pub(super) struct WorktreeWork {
    doing: Doing,
    project: Uuid,
    /// The worktree's own. Another workspace can be open by now.
    name: String,
    path: PathBuf,
    /// Its last pane closed meanwhile, which has to be looked at once this is done.
    pub(super) look_again: bool,
    pub(super) stop: Stop,
}

impl WorktreeWork {
    /// For the worktree's row.
    pub(super) fn tag(&self) -> SharedString {
        if self.stop.stopping() {
            return t("stopping…");
        }
        match self.doing {
            Doing::Commit => t("committing…"),
            Doing::MergeInto(_) => t("merging…"),
            Doing::Remove => t("removing…"),
        }
    }

    /// For the row's menu, which offers it while a hook runs that can be ended.
    pub(super) fn stop_item(&self) -> (Stop, SharedString) {
        let label = match self.doing {
            Doing::Commit => t("Stop committing"),
            _ => t("Stop merging"),
        };
        (self.stop.clone(), label)
    }

    fn sentence(&self) -> String {
        let name = ("name", self.name.as_str());
        match &self.doing {
            Doing::Commit => tf("Committing {name}", &[name]),
            Doing::MergeInto(target) => {
                tf("Merging {name} into {target}", &[name, ("target", target)])
            }
            Doing::Remove => tf("Removing {name}", &[name]),
        }
    }

    /// For something that can't go ahead meanwhile.
    fn busy_note(&self) -> String {
        tf(
            "{doing}. Try again once that's done.",
            &[("doing", &self.sentence())],
        )
    }

    /// Whether muxel has to see it through. A merge that fails is muxel's to abort, and a
    /// worktree that went is muxel's to forget. A commit loses nothing when it is cut
    /// off, and its worktree stays.
    fn needs_muxel(&self) -> bool {
        !matches!(self.doing, Doing::Commit)
    }
}

/// What a removal left of a worktree's folder, and its branch with whether that is gone,
/// or `None` when the branch stays by design.
pub(super) type Removed = (Result<(), WorktreeLeft>, Option<(String, bool)>);

/// A terminal that works in a worktree's folder without belonging to the worktree, such as
/// an agent from `ctl new --cwd`. Closing it leaves the worktree alone, and the folder
/// stays while it is there.
pub(super) struct Other {
    pub(super) iid: Uuid,
    /// For the feed.
    why: String,
}

/// What the feed says of `pane` when it is `inside` the folder of `worktree`, or when
/// muxel can't tell.
fn why_kept(pane: &str, worktree: &str, inside: &std::io::Result<bool>) -> Option<String> {
    let names = [("pane", pane), ("name", worktree)];
    match inside {
        Ok(false) => None,
        Ok(true) => Some(tf("{pane} is working in {name}.", &names)),
        Err(error) => Some(tf(
            "muxel can't tell whether {pane} is working in {name}: {error}",
            &[names[0], names[1], ("error", &error.to_string())],
        )),
    }
}

/// Why worktree `w` stays for a Claude that isn't running: one of `asleep` would wake in
/// its folder. Finds each conversation as waking does.
fn kept_for_sleepers(
    asleep: Vec<(String, ClaudeSessionRequest)>,
    home: &Path,
    w: &Worktree,
) -> Option<String> {
    let (panes, conversations): (Vec<_>, Vec<_>) = asleep.into_iter().unzip();
    let mut kept = None;
    muxel_core::discover_claude_sessions(home, &conversations, |index, found| {
        let wakes_in = found.and_then(|found| match found {
            Some(found) => muxel_core::claude_session_cwd(&found.path),
            None => Ok(None),
        });
        let inside = wakes_in.and_then(|dir| match dir {
            Some(dir) => is_inside(&dir, &w.path),
            None => Ok(false),
        });
        if kept.is_none() {
            kept = why_kept(&panes[index], &w.name, &inside);
        }
    });
    kept
}

impl MuxelApp {
    /// Run `work` on worktree `wid` off the UI thread, then `then` with what it returned,
    /// even if another workspace is open by then. Nothing starts once muxel is quitting.
    /// Its [`Stop`] is for git's hooks, and once it was asked for the worktree stays.
    pub(super) fn work_on_worktree<T: Send + 'static>(
        &mut self,
        wid: Uuid,
        doing: Doing,
        work: impl FnOnce(&Stop) -> T + Send + 'static,
        then: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(w) = self.workspace.worktree(wid).filter(|_| !self.confirm_quit) else {
            return;
        };
        let stop = Stop::default();
        let started = WorktreeWork {
            doing,
            project: w.project_id,
            name: w.name.clone(),
            path: w.path.clone(),
            look_again: false,
            stop: stop.clone(),
        };
        self.worktree_work.insert(wid, started);
        cx.notify();
        let work = cx.background_executor().spawn(async move { work(&stop) });
        cx.spawn(async move |this, cx| {
            let done = work.await;
            let _ = this.update(cx, |this, cx| {
                let was = this.worktree_work.remove(&wid);
                // It can have changed what the sidebar and the Changes panel show.
                this.worktree_changes_stale = true;
                this.request_changes(cx);
                if let Some(was) = was.filter(|was| was.look_again) {
                    if was.stop.asked() {
                        this.keep_stopped_worktree(was.project, wid, cx);
                    } else {
                        this.dispose_worktree_if_orphaned(wid, cx);
                    }
                }
                then(this, done, cx);
                // What a removal held up, unless another one has begun.
                this.pump_diffs(cx);
                if this.quit_waits_for_git && !this.git_needs_muxel() {
                    this.quit_now(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Remove worktree `wid` with `remove`, which gets it and its project's folder. An
    /// error from that is why it is kept. It also is, and listed, when another workspace
    /// is open by now, a pane is open in it or works in its folder, or muxel is quitting.
    pub(super) fn remove_worktree_with(
        &mut self,
        wid: Uuid,
        remove: impl FnOnce(&Worktree, &Path) -> anyhow::Result<Removed> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(w) = self.workspace.worktree(wid).cloned() else {
            return;
        };
        let Some(project) = self.workspace.project(w.project_id) else {
            return;
        };
        if !self.workspace.instances_using(wid).is_empty() {
            return;
        }
        let (root, path) = (project.root_path.clone(), w.path.clone());
        self.keep_worktree(wid, cx);
        if self.kept_for_others(wid, cx) {
            return;
        }
        let (asleep, home) = (self.sleeping_conversations(cx), super::home_dir());
        self.work_on_worktree(
            wid,
            Doing::Remove,
            move |_| {
                if let Some(why) = home.and_then(|home| kept_for_sleepers(asleep, &home, &w)) {
                    anyhow::bail!(why);
                }
                remove(&w, &root)
            },
            move |this, removed, cx| match removed {
                Ok(removed) => this.finish_worktree_removal(wid, &path, removed, cx),
                Err(why) => this.worktree_work_failed(t("Worktree kept"), why.to_string()),
            },
            cx,
        );
    }

    /// The folder on this machine that `pane` works in, if it is a terminal: the one it
    /// was started in, or will be when it wakes.
    pub(super) fn terminal_dir<'a>(&'a self, pane: &'a Instance, cx: &'a App) -> Option<&'a Path> {
        let project = self.workspace.project(pane.project_id);
        // A path on a host can be another folder on this machine.
        let project = project.filter(|project| !project.is_remote())?;
        if pane.kind != InstanceKind::Terminal {
            return None;
        }
        let view = self.terminal_view(pane.id);
        let started = view.and_then(|view| view.read(cx).session().cwd());
        let dir = started.or_else(|| pane.working_directory());
        Some(dir.unwrap_or(&project.root_path))
    }

    /// The [others](Other) in the folder of worktree `wid`.
    pub(super) fn others_in(&self, wid: Uuid, cx: &App) -> Vec<Other> {
        self.others_among(&mut HashMap::new(), wid, cx)
    }

    /// [`Self::others_in`] for several worktrees in one go. Most panes share a folder, and
    /// looking on the disk takes time, so `places` keeps where each one is.
    pub(super) fn others_among(
        &self,
        places: &mut HashMap<PathBuf, Place>,
        wid: Uuid,
        cx: &App,
    ) -> Vec<Other> {
        let Some(w) = self.workspace.worktree(wid) else {
            return Vec::new();
        };
        if self.local_root(w.project_id).is_err() {
            return Vec::new();
        }
        let folder = Place::of(&w.path);
        let panes = self.workspace.instances.iter();
        panes
            .filter(|pane| pane.worktree_id != Some(wid))
            .filter_map(|pane| {
                let dir = self.terminal_dir(pane, cx)?;
                let place = places
                    .entry(dir.to_path_buf())
                    .or_insert_with(|| Place::of(dir));
                let why = why_kept(pane.display_name(), &w.name, &place.is_in(&folder))?;
                Some(Other { iid: pane.id, why })
            })
            .collect()
    }

    /// Whether worktree `wid` has to stay because [others](Other) work in its folder. The
    /// feed then says who.
    pub(super) fn kept_for_others(&mut self, wid: Uuid, cx: &mut Context<Self>) -> bool {
        let Some(other) = self.others_in(wid, cx).into_iter().next() else {
            return false;
        };
        self.worktree_work_failed(t("Worktree kept"), other.why);
        cx.notify();
        true
    }

    /// [`Self::kept_for_others`] for a worktree whose last own pane has gone, which ends
    /// the answer that was given for it. When all the others are closing as well, there is
    /// nothing to say yet: it's looked at again once they have, or one is brought back.
    pub(super) fn left_to_others(&mut self, wid: Uuid, cx: &mut Context<Self>) -> bool {
        let waited = self.waits_for_others.remove(&wid);
        let Some(w) = self.workspace.worktree(wid) else {
            return false;
        };
        let pid = w.project_id;
        if w.detached && !waited
            || !self.workspace.instances_using(wid).is_empty()
            || self.pending_worktree_dispose.iter().any(|d| d.wid == wid)
        {
            return false;
        }
        let others = self.others_in(wid, cx);
        if others.is_empty() {
            // As if its own last pane had only gone now.
            if let Some(w) = self.workspace.worktree_mut(wid) {
                w.detached = false;
            }
            return false;
        }
        let mut others = others.into_iter();
        let going = |iid| self.is_closing(iid) || self.closing_together.contains(&iid);
        if let Some(other) = others.find(|other| !going(other.iid)) {
            self.take_deferred_worktree_dispose(pid, wid);
            self.worktree_work_failed(t("Worktree kept"), other.why);
        } else {
            self.waits_for_others.insert(wid);
        }
        self.keep_worktree(wid, cx);
        true
    }

    /// Look again at each worktree that waited for others to close.
    pub(super) fn others_left(&mut self, cx: &mut Context<Self>) {
        for wid in self.waits_for_others.clone() {
            self.dispose_worktree_if_orphaned(wid, cx);
        }
    }

    /// The local Claude panes with a conversation that aren't running, by name. Each wakes
    /// in the folder its conversation was last in, which only its transcript says. That can
    /// take a while to find and read, so not on the UI thread.
    fn sleeping_conversations(&self, cx: &App) -> Vec<(String, ClaudeSessionRequest)> {
        let panes = self.workspace.instances.iter();
        panes
            .filter(|pane| super::is_claude_program(pane.program.as_deref()))
            .filter(|pane| self.terminal_view(pane.id).is_none())
            .filter_map(|pane| {
                let conversation = ClaudeSessionRequest {
                    id: pane.session_id.clone()?,
                    path: pane.session_path.clone(),
                    cwd: Some(self.terminal_dir(pane, cx)?.to_path_buf()),
                };
                Some((pane.display_name().into(), conversation))
            })
            .collect()
    }

    /// Why nothing can start in `dir` now, if git is at work on the worktree it is in.
    pub(super) fn git_busy_at(&self, dir: &Path) -> Option<String> {
        let mut work = self.worktree_work.values();
        let work = work.find(|work| {
            let project = self.workspace.project(work.project);
            !project.is_some_and(|project| project.is_remote())
                && is_inside(dir, &work.path).unwrap_or(true)
        })?;
        Some(work.busy_note())
    }

    /// End the hook that keeps git busy on worktree `wid`. Git then fails like for a hook
    /// that refused. If it goes on all the same, the row says so again after a while.
    pub(super) fn stop_work_on_worktree(&mut self, wid: Uuid, cx: &mut Context<Self>) {
        let Some(work) = self.worktree_work.get(&wid) else {
            return;
        };
        work.stop.ask();
        cx.notify();
        let waited = cx.background_executor().timer(STOPPING);
        cx.spawn(async move |this, cx| {
            waited.await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    /// Keep worktree `wid`, whose last pane closed before git was stopped. That goes for
    /// one that was to be removed after that, too.
    fn keep_stopped_worktree(&mut self, pid: Uuid, wid: Uuid, cx: &mut Context<Self>) {
        if self.workspace.worktree(wid).is_some() && self.workspace.instances_using(wid).is_empty()
        {
            self.take_deferred_worktree_dispose(pid, wid);
            self.keep_worktree(wid, cx);
        }
    }

    /// Say in the feed what git refused.
    pub(super) fn worktree_work_failed(&mut self, title: impl Into<String>, why: String) {
        log::warn!("the worktree is left as it is: {why}");
        self.stay_open_to_say();
        self.add_event(NotifKind::Error, title, why);
    }

    /// A Quit that waited is off, as nobody would get to read what comes now.
    pub(super) fn stay_open_to_say(&mut self) {
        if self.quit_waits_for_git {
            self.cancel_quit_dialog();
        }
    }

    /// Whether git is at work on worktree `wid`, so that something a person chose can't
    /// go ahead. The feed then says what it is doing.
    pub(super) fn worktree_busy(&mut self, wid: Uuid, cx: &mut Context<Self>) -> bool {
        let Some(work) = self.worktree_work.get(&wid) else {
            return false;
        };
        let detail = work.busy_note();
        self.add_event(NotifKind::Error, t("Worktree busy"), detail);
        cx.notify();
        true
    }

    /// Why something that needs git to be done, in `project` or everywhere, can't go
    /// ahead.
    pub(super) fn git_busy_in(&self, project: Option<Uuid>) -> Option<String> {
        let mut work = self.worktree_work.values();
        let work = work.find(|work| project.is_none_or(|pid| pid == work.project))?;
        Some(work.busy_note())
    }

    /// Whether quitting now could leave something half done.
    pub(super) fn git_needs_muxel(&self) -> bool {
        self.worktree_work.values().any(WorktreeWork::needs_muxel)
    }

    /// Whether git is removing a worktree that this workspace still lists.
    pub(super) fn removing_a_worktree(&self) -> bool {
        let mut work = self.worktree_work.values();
        work.any(|work| matches!(work.doing, Doing::Remove))
    }

    /// [`Self::removing_a_worktree`], with the folder on this machine.
    pub(super) fn removing_a_folder_here(&self) -> bool {
        let mut work = self.worktree_work.values();
        work.any(|work| {
            matches!(work.doing, Doing::Remove) && self.local_root(work.project).is_ok()
        })
    }

    /// What git is still doing, for the Quit question, and what quitting does about it.
    pub(super) fn render_git_rows(&self, cx: &App) -> Vec<AnyElement> {
        if self.worktree_work.is_empty() {
            return Vec::new();
        }
        let about = if self.git_needs_muxel() {
            t(
                "muxel waits for that before it quits, or a merge could be left half done in the project.",
            )
        } else {
            t("muxel doesn't wait for that. The worktree stays in the sidebar.")
        };
        let about = div().text_color(cx.theme().muted_foreground).child(about);
        let doing = self.worktree_work.values().map(|work| {
            let row = div().debug_selector(|| "quit-git".into());
            row.child(work.sentence())
        });
        let rows = doing.chain([about]);
        rows.map(|row| row.text_sm().into_any_element()).collect()
    }
}
