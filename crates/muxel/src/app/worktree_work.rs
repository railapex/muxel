//! Git at work on a worktree, off the UI thread: the commit, the merge and the removal
//! that **Commit & close** and the like ask for, any of which a hook or a big folder can
//! make slow. Until it's done the worktree's row says what is happening, and nothing
//! else in muxel touches that worktree.
use super::{MuxelApp, NotifKind};
use crate::i18n::{t, tf};
use crate::integrations::WorktreeLeft;
use gpui::prelude::*;
use gpui::{AnyElement, App, Context, SharedString, div};
use gpui_component::ActiveTheme as _;
use muxel_core::{Instance, Project, Worktree};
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
    /// Its last pane closed meanwhile, which has to be looked at once this is done.
    pub(super) look_again: bool,
}

impl WorktreeWork {
    /// For the worktree's row.
    pub(super) fn tag(&self) -> SharedString {
        match self.doing {
            Doing::Commit => t("committing…"),
            Doing::MergeInto(_) => t("merging…"),
            Doing::Remove => t("removing…"),
        }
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

    /// Whether muxel has to see it through. A merge that fails is muxel's to undo, and a
    /// worktree that went is muxel's to forget. A commit loses nothing when it is cut
    /// off, and its worktree stays.
    fn needs_muxel(&self) -> bool {
        !matches!(self.doing, Doing::Commit)
    }
}

/// What a removal left of a worktree's folder, and its branch with whether that is gone,
/// or `None` when the branch stays by design.
pub(super) type Removed = (Result<(), WorktreeLeft>, Option<(String, bool)>);

impl MuxelApp {
    /// Run `work` on worktree `wid` off the UI thread, then `then` with what it returned,
    /// even if another workspace is open by then. Nothing starts once muxel is quitting.
    pub(super) fn work_on_worktree<T: Send + 'static>(
        &mut self,
        wid: Uuid,
        doing: Doing,
        work: impl FnOnce() -> T + Send + 'static,
        then: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(w) = self.workspace.worktree(wid).filter(|_| !self.confirm_quit) else {
            return;
        };
        let started = WorktreeWork {
            doing,
            project: w.project_id,
            name: w.name.clone(),
            look_again: false,
        };
        self.worktree_work.insert(wid, started);
        cx.notify();
        let work = cx.background_executor().spawn(async move { work() });
        cx.spawn(async move |this, cx| {
            let done = work.await;
            let _ = this.update(cx, |this, cx| {
                let was = this.worktree_work.remove(&wid);
                // It can have changed what the sidebar and the Changes panel show.
                this.worktree_changes_stale = true;
                this.request_changes(cx);
                if was.is_some_and(|work| work.look_again) {
                    this.dispose_worktree_if_orphaned(wid, cx);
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

    /// Remove worktree `wid` with `remove`, which gets it and `root`, the folder of its
    /// repository when the work on it began. Its project can have another by now. An error
    /// from `remove` is why it is kept. It also is, and listed, when another workspace is
    /// open by now, a pane is open in it, or muxel is quitting.
    pub(super) fn remove_worktree_with(
        &mut self,
        wid: Uuid,
        root: PathBuf,
        remove: impl FnOnce(&Worktree, &Path) -> anyhow::Result<Removed> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(w) = self.workspace.worktree(wid).cloned() else {
            return;
        };
        if !self.workspace.instances_using(wid).is_empty() {
            return;
        }
        let path = w.path.clone();
        self.keep_worktree(wid, cx);
        self.work_on_worktree(
            wid,
            Doing::Remove,
            move || remove(&w, &root),
            move |this, removed, cx| match removed {
                Ok(removed) => this.finish_worktree_removal(wid, &path, removed, cx),
                Err(why) => this.worktree_work_failed(t("Worktree kept"), why.to_string()),
            },
            cx,
        );
    }

    /// Put the new pane `instance` into its project's layout with `place`, and list it.
    /// Returns whether it's there. Every new terminal has to come through here: muxel looks
    /// for panes in a worktree only once, before git starts on it, so none may open there
    /// until git is done. The feed then says so. One that is closing or asleep needs no
    /// such check, as it counts as open.
    pub(super) fn add_pane(
        &mut self,
        instance: Instance,
        place: impl FnOnce(&mut Project) -> bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let wid = instance.worktree_id;
        if wid.is_some_and(|wid| self.worktree_busy(wid, cx)) {
            return false;
        }
        let project = self.workspace.project_mut(instance.project_id);
        if !project.is_some_and(place) {
            return false;
        }
        self.workspace.add_instance(instance);
        if let Some(w) = wid.and_then(|wid| self.workspace.worktree_mut(wid)) {
            w.detached = false;
        }
        true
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
