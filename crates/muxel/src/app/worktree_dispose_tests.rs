//! What becomes of a worktree once its last pane has closed: it goes by itself only
//! when git says nothing in it, or on its branch, would be lost.
use super::diff_panes::CHANGES_WORKTREES;
use super::diff_refresh_tests::{
    Fixture, Main, WorktreeOfA, dock_changes, with_app, worktree_of_a, worktree_on,
};
use super::merge_into_tests::set_up_submodule;
use super::recoverable_close::CloseAdmission;
use super::{
    ConfirmAction, GitDiffTab, GitSource, MuxelApp, UpdateState, WorktreeDispose,
    WorktreeDisposeAction, claude_test_home,
};
use crate::test_support::git_out;
use crate::update::RelaunchPlan;
use gpui::{Context, TestAppContext, VisualTestContext, Window};
use muxel_core::control::AgentState;
use muxel_core::recoverable_close::CloseEvidence;
use muxel_core::{AgentPreset, Instance, PaneNode, RemoteHost, RemoteRef};
use std::path::{Path, PathBuf};
use std::time::Duration;
use uuid::Uuid;

/// Whether the worktree's folder, its branch and its sidebar entry are there.
fn there(cx: &mut TestAppContext, main: &Main, fx: &Fixture, wt: &WorktreeOfA) -> [bool; 3] {
    [
        wt.path.exists(),
        !fx.a.git(&["branch", "--list", "muxel/wt"]).is_empty(),
        main.update(cx, |app, _, _| app.workspace.worktree(wt.wid).is_some()),
    ]
}

/// The files and commits that the question about the worktree says it would lose,
/// or `None` when nothing is asked.
fn asked(cx: &mut TestAppContext, main: &Main) -> Option<(usize, usize)> {
    main.update(cx, |app, _, _| {
        let question = app.pending_worktree_dispose.front()?;
        Some((question.changed, question.unmerged))
    })
}

fn last_notice(cx: &mut TestAppContext, main: &Main) -> String {
    main.update(cx, |app, _, _| {
        let last = app.notifications.last();
        last.map(|n| format!("{}: {}", n.title, n.subtitle))
            .unwrap_or_default()
    })
}

fn last_pane_closed(cx: &mut TestAppContext, main: &Main, wt: &WorktreeOfA) {
    main.update(cx, |app, _, cx| {
        app.dispose_worktree_if_orphaned(wt.wid, cx)
    });
    cx.run_until_parked();
}

fn review(cx: &mut TestAppContext, main: &Main, wt: &WorktreeOfA) {
    main.update(cx, |app, _, cx| app.review_worktree(wt.wid, cx));
    cx.run_until_parked();
}

/// Choose **Delete worktree** on its row in the Changes panel, and let muxel look in it.
fn ask_to_delete(cx: &mut TestAppContext, main: &Main, wt: &WorktreeOfA) {
    main.update(cx, |app, _, cx| app.ask_delete_worktree(wt.wid, cx));
    cx.run_until_parked();
}

/// [`ask_to_delete`], and confirm it. Returns what the question said.
fn delete(cx: &mut TestAppContext, main: &Main, wt: &WorktreeOfA) -> String {
    ask_to_delete(cx, main, wt);
    let question = main.update(cx, |app, window, cx| {
        let question = app.confirm.as_ref().expect("Delete asks first");
        let question = question.message.to_string();
        app.run_confirm(window, cx);
        question
    });
    cx.run_until_parked();
    question
}

/// Answer the question that is showing. Git does nothing of it before this returns.
fn give(cx: &mut TestAppContext, main: &Main, answer: WorktreeDisposeAction) {
    main.update(cx, |app, _, cx| {
        let question: WorktreeDispose = app.pending_worktree_dispose.pop_front().unwrap();
        app.execute_worktree_dispose(question, answer, cx);
    });
}

fn answer(cx: &mut TestAppContext, main: &Main, answer: WorktreeDisposeAction) {
    give(cx, main, answer);
    cx.run_until_parked();
}

/// Answer the question that is showing with **Commit & close**.
fn commit_and_close(cx: &mut TestAppContext, main: &Main) {
    answer(cx, main, WorktreeDisposeAction::Commit("saved".into()));
}

type Step = fn(&mut TestAppContext, &Main, &WorktreeOfA);
/// The two ways a worktree is looked at: its last pane closed, and **Review** in
/// the sidebar.
const LOOKS: [Step; 2] = [last_pane_closed, review];

#[test]
fn a_landed_worktree_goes_by_itself() {
    for look in LOOKS {
        with_app(|cx, main, fx| {
            let wt = worktree_of_a(cx, main, fx, Some("main"));
            fx.a.git(&["merge", "-q", "--ff-only", "muxel/wt"]);
            look(cx, main, &wt);
            assert_eq!(asked(cx, main), None);
            assert_eq!(there(cx, main, fx, &wt), [false; 3]);
        });
    }
}

/// The branch's own commit isn't among those of what the agent switched to, and
/// deleting the branch would leave it on none.
#[test]
fn a_worktree_that_left_its_branch_asks_about_the_branchs_commits() {
    for switch in [
        &["switch", "-q", "-c", "other", "main"][..],
        &["switch", "-q", "--detach", "main"],
    ] {
        for look in LOOKS {
            with_app(|cx, main, fx| {
                let wt = worktree_of_a(cx, main, fx, Some("main"));
                git_out(&wt.path, switch);
                look(cx, main, &wt);
                assert_eq!(asked(cx, main), Some((0, 1)), "{switch:?}");
                assert_eq!(there(cx, main, fx, &wt), [true; 3], "{switch:?}");
            });
        }
    }
}

#[test]
fn commits_on_no_branch_are_asked_about() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        fx.a.git(&["merge", "-q", "--ff-only", "muxel/wt"]);
        git_out(&wt.path, &["switch", "-q", "--detach"]);
        git_out(&wt.path, &["commit", "-q", "--allow-empty", "-m", "loose"]);
        last_pane_closed(cx, main, &wt);
        assert_eq!(asked(cx, main), Some((0, 1)));
    });
}

/// Someone deleted the folder. The commits are still on the branch.
#[test]
fn a_worktree_whose_folder_is_gone_asks_about_its_branch() {
    for look in LOOKS {
        with_app(|cx, main, fx| {
            let wt = worktree_of_a(cx, main, fx, Some("main"));
            std::fs::remove_dir_all(&wt.path).unwrap();
            look(cx, main, &wt);
            assert_eq!(asked(cx, main), Some((0, 1)));
            assert_eq!(there(cx, main, fx, &wt), [false, true, true]);
        });
    }
}

#[test]
fn a_worktree_with_its_folder_and_branch_gone_is_forgotten() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        std::fs::remove_dir_all(&wt.path).unwrap();
        fx.a.git(&["worktree", "prune"]);
        fx.a.git(&["branch", "-D", "muxel/wt"]);
        last_pane_closed(cx, main, &wt);
        assert_eq!(asked(cx, main), None);
        assert_eq!(there(cx, main, fx, &wt), [false; 3]);
    });
}

/// Git failing isn't git finding nothing.
#[test]
fn a_worktree_git_cannot_read_is_kept() {
    for look in LOOKS {
        with_app(|cx, main, fx| {
            let wt = worktree_of_a(cx, main, fx, Some("main"));
            let link = wt.path.join(".git");
            let was = std::fs::read(&link).unwrap();
            std::fs::write(&link, "gitdir: nowhere\n").unwrap();
            look(cx, main, &wt);
            let found = there(cx, main, fx, &wt);
            let notice = last_notice(cx, main);
            std::fs::write(&link, was).unwrap();
            assert_eq!(found, [true; 3]);
            assert!(notice.starts_with("Worktree kept: "), "{notice}");
            assert_eq!(asked(cx, main), None);
            let kept = main.update(cx, |app, _, _| {
                app.workspace.worktree(wt.wid).unwrap().detached
            });
            assert!(kept, "the sidebar lists it as kept");
        });
    }
}

#[test]
fn new_files_that_the_config_hides_are_asked_about() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        fx.a.git(&["merge", "-q", "--ff-only", "muxel/wt"]);
        fx.a.git(&["config", "status.showUntrackedFiles", "no"]);
        std::fs::write(wt.path.join("draft.txt"), "draft\n").unwrap();
        last_pane_closed(cx, main, &wt);
        assert_eq!(asked(cx, main), Some((1, 0)));
    });
}

/// The question that comes before a pane closes counts the same work.
#[test]
fn closing_the_last_pane_asks_about_a_branch_the_worktree_left() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        git_out(&wt.path, &["switch", "-q", "--detach", "main"]);
        let left = main.update(cx, |app, _, cx| {
            let mut pane = Instance::shell(fx.pid);
            pane.worktree_id = Some(wt.wid);
            let iid = pane.id;
            app.workspace.add_instance(pane);
            app.preflight_close_worktrees(vec![iid], cx)
        });
        assert_eq!(left, None, "the question owns the close");
        assert_eq!(asked(cx, main), Some((0, 1)));
    });
}

/// With no branch checked out, only the worktree itself would hold the commit.
#[test]
fn commit_and_close_on_no_branch_keeps_the_worktree_and_commits_nothing() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        git_out(&wt.path, &["switch", "-q", "--detach"]);
        std::fs::write(wt.path.join("draft.txt"), "draft\n").unwrap();
        let before = git_out(&wt.path, &["rev-parse", "HEAD"]);
        last_pane_closed(cx, main, &wt);
        commit_and_close(cx, main);
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
        assert_eq!(git_out(&wt.path, &["rev-parse", "HEAD"]), before);
        let status = git_out(&wt.path, &["status", "--porcelain"]);
        assert_eq!(status.trim(), "?? draft.txt");
        let notice = last_notice(cx, main);
        assert!(notice.contains("no branch checked out"), "{notice}");
    });
}

/// The commit goes to the branch that is checked out, and every branch stays.
#[test]
fn commit_and_close_leaves_the_commit_on_the_branch_that_is_checked_out() {
    for (switch, branch) in [
        (None, "muxel/wt"),
        (Some(&["switch", "-q", "-c", "other"][..]), "other"),
    ] {
        with_app(|cx, main, fx| {
            let wt = worktree_of_a(cx, main, fx, Some("main"));
            if let Some(switch) = switch {
                git_out(&wt.path, switch);
            }
            std::fs::write(wt.path.join("draft.txt"), "draft\n").unwrap();
            last_pane_closed(cx, main, &wt);
            assert_eq!(asked(cx, main), Some((1, 1)));
            commit_and_close(cx, main);
            assert_eq!(there(cx, main, fx, &wt), [false, true, false]);
            let subject = fx.a.git(&["log", "-1", "--format=%s", branch]);
            assert_eq!(subject.trim(), "saved");
        });
    }
}

/// Trying the worktree's work in the project, on no branch, doesn't land it: the
/// next switch there would leave it on none.
#[test]
fn work_the_project_has_checked_out_on_no_branch_is_asked_about() {
    for look in LOOKS {
        with_app(|cx, main, fx| {
            let wt = worktree_of_a(cx, main, fx, Some("main"));
            fx.a.git(&["checkout", "-q", "--detach", "muxel/wt"]);
            look(cx, main, &wt);
            assert_eq!(asked(cx, main), Some((0, 1)));
            main.update(cx, |app, _, _| app.pending_worktree_dispose.clear());

            // Another branch that has it holds it.
            fx.a.git(&["branch", "keep", "muxel/wt"]);
            main.update(cx, |app, _, _| {
                app.workspace.worktree_mut(wt.wid).unwrap().detached = false
            });
            look(cx, main, &wt);
            assert_eq!(asked(cx, main), None);
            assert_eq!(there(cx, main, fx, &wt), [false; 3]);
        });
    }
}

/// With the project on a commit that is on no branch, such as a tag's, what the
/// worktree started with isn't work of its own.
#[test]
fn a_worktree_made_from_a_commit_on_no_branch_goes_by_itself() {
    for held in [false, true] {
        for by_run in [false, true] {
            with_app(|cx, main, fx| {
                fx.a.git(&["switch", "-q", "--detach"]);
                fx.a.git(&["commit", "-q", "--allow-empty", "-m", "release"]);
                let commit = fx.a.git(&["rev-parse", "HEAD"]);
                // As the workspace records it, or did not in older ones.
                let base = (!held).then(|| commit.trim());
                if held {
                    fx.a.git(&["tag", "v1"]);
                }
                let wt = worktree_of_a(cx, main, fx, base);
                last_pane_closed(cx, main, &wt);
                assert_eq!(asked(cx, main), Some((0, 1)), "only its own commit");
                main.update(cx, |app, _, _| app.pending_worktree_dispose.clear());

                git_out(&wt.path, &["reset", "-q", "--hard", commit.trim()]);
                if by_run {
                    main.update(cx, |app, _, cx| app.discard_run_worktree(wt.wid, cx));
                } else {
                    last_pane_closed(cx, main, &wt);
                }
                assert_eq!(asked(cx, main), None);
                assert_eq!(there(cx, main, fx, &wt), [false; 3]);
            });
        }
    }
}

/// Git still knows the commit that a deleted folder had checked out, until muxel
/// has it forget the folder.
#[test]
fn commits_on_no_branch_are_asked_about_when_the_folder_is_gone() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        fx.a.git(&["merge", "-q", "--ff-only", "muxel/wt"]);
        git_out(&wt.path, &["switch", "-q", "--detach"]);
        git_out(&wt.path, &["commit", "-q", "--allow-empty", "-m", "loose"]);
        std::fs::remove_dir_all(&wt.path).unwrap();
        last_pane_closed(cx, main, &wt);
        assert_eq!(asked(cx, main), Some((0, 1)));

        // A merge takes only the branch, so it isn't forgotten then either.
        answer(cx, main, WorktreeDisposeAction::Merge("work".into()));
        assert_eq!(there(cx, main, fx, &wt), [false, true, true]);
        let notice = last_notice(cx, main);
        assert!(notice.contains("another branch checked out"), "{notice}");
    });
}

#[test]
fn merge_and_close_works_when_the_folder_is_gone() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        std::fs::remove_dir_all(&wt.path).unwrap();
        last_pane_closed(cx, main, &wt);
        answer(cx, main, WorktreeDisposeAction::Merge("work".into()));
        assert_eq!(there(cx, main, fx, &wt), [false; 3]);
        let subject = fx.a.git(&["log", "-1", "--format=%s", "main"]);
        assert_eq!(subject.trim(), "worktree work");
    });
}

/// What was committed inside a submodule is in the worktree and nowhere else.
#[test]
fn a_landed_worktree_with_a_submodule_is_kept() {
    for look in LOOKS {
        with_app(|cx, main, fx| {
            let wt = worktree_of_a(cx, main, fx, Some("main"));
            set_up_submodule(fx, &wt);
            fx.a.git(&["merge", "-q", "--ff-only", "muxel/wt"]);
            look(cx, main, &wt);
            assert_eq!(asked(cx, main), None);
            assert_eq!(there(cx, main, fx, &wt), [true; 3]);
            let notice = last_notice(cx, main);
            assert!(notice.contains("Discard worktree"), "{notice}");
        });
    }
}

#[test]
fn commit_and_close_keeps_a_worktree_with_a_submodule() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        set_up_submodule(fx, &wt);
        std::fs::write(wt.path.join("draft.txt"), "draft\n").unwrap();
        last_pane_closed(cx, main, &wt);
        commit_and_close(cx, main);
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
        let subject = fx.a.git(&["log", "-1", "--format=%s", "muxel/wt"]);
        assert_eq!(subject.trim(), "saved");
        let notice = last_notice(cx, main);
        assert!(notice.starts_with("Worktree not removed: "), "{notice}");
    });
}

/// A run that saw no change discards its worktree without asking. It looks only at
/// what is checked out, and the author can have left the run's branch.
#[test]
fn a_run_keeps_a_worktree_whose_branch_has_the_authors_commits() {
    for switch in [&["switch", "-q", "--detach", "main"][..], &[]] {
        with_app(|cx, main, fx| {
            let wt = worktree_of_a(cx, main, fx, Some("main"));
            if switch.is_empty() {
                fx.a.git(&["merge", "-q", "--ff-only", "muxel/wt"]);
            } else {
                git_out(&wt.path, switch);
            }
            let gone = main.update(cx, |app, _, cx| app.discard_run_worktree(wt.wid, cx));
            assert_eq!(gone, switch.is_empty());
            assert_eq!(there(cx, main, fx, &wt), [!gone; 3]);
            let notice = last_notice(cx, main);
            assert_eq!(notice.starts_with("Worktree kept: "), !gone, "{notice}");
        });
    }
}

/// `git status` shows none of it, as the author has gone back to the commit the project
/// names. What is only set up, or has been pushed, keeps nothing.
#[test]
fn a_run_keeps_a_worktree_with_work_in_a_submodule() {
    fn commit(dir: &Path) {
        git_out(dir, &["commit", "-q", "--allow-empty", "-m", "in there"]);
    }
    fn go_back(wt: &WorktreeOfA) {
        let args = ["submodule", "--quiet", "update", "--recursive"];
        git_out(&wt.path, &args);
    }
    type Ready = fn(&WorktreeOfA, &Path);
    let cases: [(&str, Ready, bool); 8] = [
        ("set up", |_, _| (), false),
        ("committed", |_, lib| commit(lib), true),
        (
            "pushed",
            |_, lib| {
                commit(lib);
                git_out(lib, &["push", "-q", "origin", "HEAD:refs/heads/fix"]);
            },
            false,
        ),
        (
            "stashed",
            |_, lib| {
                std::fs::write(lib.join("new.txt"), "new\n").unwrap();
                git_out(lib, &["stash", "-q", "--include-untracked"]);
            },
            true,
        ),
        (
            "without a log",
            |wt, lib| {
                git_out(lib, &["switch", "-q", "-c", "fix"]);
                commit(lib);
                go_back(wt);
                let git_dir = git_out(lib, &["rev-parse", "--absolute-git-dir"]);
                std::fs::remove_dir_all(Path::new(git_dir.trim()).join("logs")).unwrap();
            },
            true,
        ),
        (
            "in another worktree of it",
            |wt, lib| {
                let side = wt.repo.join("side");
                let shown = side.to_string_lossy();
                git_out(lib, &["worktree", "add", "-q", "-b", "fix", &shown]);
                commit(&side);
                git_out(lib, &["worktree", "remove", &shown]);
            },
            true,
        ),
        (
            "in one that is still open",
            |wt, lib| {
                let side = wt.repo.join("side");
                let shown = side.to_string_lossy();
                git_out(lib, &["worktree", "add", "-q", "--detach", &shown]);
                commit(&side);
            },
            true,
        ),
        (
            "in one inside",
            |_, lib| commit(&lib.join("libs").join("inner")),
            true,
        ),
    ];
    for (name, ready, kept) in cases {
        with_app(|cx, main, fx| {
            let allow = "protocol.file.allow=always";
            let inner = crate::test_support::TestRepo::init();
            inner.commit(&[("inner.txt", "inner\n")], "inner");
            let from = inner.path().to_string_lossy().replace('\\', "/");
            let add = ["submodule", "--quiet", "add", &from, "libs/inner"];
            fx.b.git(&[&["-c", allow], &add[..]].concat());
            fx.b.git(&["commit", "-q", "-m", "add inner"]);

            let wt = worktree_of_a(cx, main, fx, Some("main"));
            set_up_submodule(fx, &wt);
            let set_up = ["submodule", "--quiet", "update", "--init", "--recursive"];
            git_out(&wt.path, &[&["-c", allow], &set_up[..]].concat());
            fx.a.git(&["merge", "-q", "--ff-only", "muxel/wt"]);
            ready(&wt, &wt.path.join("lib"));
            go_back(&wt);
            let status = git_out(&wt.path, &["status", "--porcelain"]);
            assert_eq!(status.trim(), "", "{name}");

            let gone = main.update(cx, |app, _, cx| app.discard_run_worktree(wt.wid, cx));
            assert_eq!(gone, !kept, "{name}");
            assert_eq!(there(cx, main, fx, &wt), [kept; 3], "{name}");
            let notice = last_notice(cx, main);
            assert_eq!(notice.contains("has submodules"), kept, "{name}: {notice}");
        });
    }
}

/// Its repository is in the worktree and not where git puts those it sets up. So muxel
/// leaves it to git, also when another submodule has been set up beside it.
#[test]
fn a_run_keeps_a_worktree_with_a_submodule_cloned_by_hand() {
    for (cloned, beside) in [(false, false), (true, false), (true, true)] {
        with_app(|cx, main, fx| {
            let allow = "protocol.file.allow=always";
            let from = fx.b.path().to_string_lossy().replace('\\', "/");
            for at in ["lib", "other"] {
                fx.a.git(&["-c", allow, "submodule", "--quiet", "add", &from, at]);
            }
            fx.a.git(&["commit", "-q", "-m", "add both"]);

            let wt = landed(cx, main, fx);
            if cloned {
                git_out(&wt.path, &["submodule", "--quiet", "init", "lib"]);
                git_out(&wt.path, &["clone", "-q", &from, "lib"]);
                let lib = wt.path.join("lib");
                git_out(&lib, &["switch", "-q", "-c", "fix"]);
                git_out(&lib, &["commit", "-q", "--allow-empty", "-m", "in there"]);
                git_out(&wt.path, &["submodule", "--quiet", "update", "lib"]);
            }
            if beside {
                let set_up = ["submodule", "--quiet", "update", "--init", "other"];
                git_out(&wt.path, &[&["-c", allow], &set_up[..]].concat());
            }
            let status = git_out(&wt.path, &["status", "--porcelain"]);
            assert_eq!(status.trim(), "");

            let gone = main.update(cx, |app, _, cx| app.discard_run_worktree(wt.wid, cx));
            let notice = last_notice(cx, main);
            assert_eq!(gone, !cloned, "beside another: {beside}: {notice}");
            assert_eq!(there(cx, main, fx, &wt), [cloned; 3], "{notice}");
            assert_eq!(notice.starts_with("Worktree "), cloned, "{notice}");
        });
    }
}

#[test]
fn a_run_keeps_a_worktree_git_cannot_read() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        let link = wt.path.join(".git");
        let was = std::fs::read(&link).unwrap();
        std::fs::write(&link, "gitdir: nowhere\n").unwrap();
        let gone = main.update(cx, |app, _, cx| app.discard_run_worktree(wt.wid, cx));
        let found = there(cx, main, fx, &wt);
        std::fs::write(&link, was).unwrap();
        assert!(!gone);
        assert_eq!(found, [true; 3]);
    });
}

/// Git won't remove a locked one even when forced to.
#[test]
fn a_run_keeps_a_worktree_that_is_locked() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        fx.a.git(&["merge", "-q", "--ff-only", "muxel/wt"]);
        let path = wt.path.to_string_lossy().into_owned();
        fx.a.git(&["worktree", "lock", &path]);
        let gone = main.update(cx, |app, _, cx| app.discard_run_worktree(wt.wid, cx));
        let found = there(cx, main, fx, &wt);
        // Before a check can fail: the fixture couldn't clean up a locked one.
        fx.a.git(&["worktree", "unlock", &path]);
        assert!(!gone);
        assert_eq!(found, [true; 3]);
    });
}

/// The row lists the files of what is checked out there, and Delete goes by force.
#[test]
fn delete_says_what_only_the_worktree_has() {
    type Ready = fn(&Fixture, &WorktreeOfA);
    let cases: [(Ready, &str); 8] = [
        (|_, _| (), "Files not committed: 0. Commits: 1."),
        (
            |_, wt| std::fs::remove_dir_all(&wt.path).unwrap(),
            "Commits: 1. The folder of fixture isn't there",
        ),
        (
            |_, wt| {
                let other = wt.path.join("other");
                std::fs::create_dir(&other).unwrap();
                git_out(&other, &["init", "-q"]);
                git_out(&other, &["commit", "-q", "--allow-empty", "-m", "inside"]);
            },
            "Files not committed: 1. Commits: 1. fixture has submodules or other repositories",
        ),
        // The commit stays behind on the worktree's own branch.
        (
            |_, wt| {
                git_out(&wt.path, &["switch", "-q", "-c", "other", "main"]);
            },
            "Files not committed: 0. Commits: 1.",
        ),
        (
            |fx, wt| {
                fx.a.git(&["config", "status.showUntrackedFiles", "no"]);
                let drafts = wt.path.join("drafts");
                std::fs::create_dir(&drafts).unwrap();
                std::fs::write(drafts.join("one.txt"), "one\n").unwrap();
                std::fs::write(drafts.join("two.txt"), "two\n").unwrap();
            },
            "Files not committed: 2. Commits: 1.",
        ),
        (set_up_submodule, "Commits: 2. fixture has submodules"),
        (
            |fx, wt| {
                set_up_submodule(fx, wt);
                fx.a.git(&["merge", "-q", "--ff-only", "muxel/wt"]);
            },
            "has submodules",
        ),
        (
            |fx, _| {
                fx.a.git(&["merge", "-q", "--ff-only", "muxel/wt"]);
            },
            "This removes the worktree and its branch. No instance",
        ),
    ];
    for (ready, says) in cases {
        with_app(|cx, main, fx| {
            let wt = worktree_of_a(cx, main, fx, Some("main"));
            ready(fx, &wt);
            let question = delete(cx, main, &wt);
            assert!(question.contains(says), "not {says:?}: {question}");
            assert!(question.contains("Files git ignores"), "{question}");
            assert_eq!(there(cx, main, fx, &wt), [false; 3], "{says}");
        });
    }
}

/// Its commits can't be listed then, which isn't the same as having none.
#[test]
fn a_worktree_whose_base_is_gone_is_not_called_clean() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("gone"));
        std::fs::write(wt.path.join("draft.txt"), "draft\n").unwrap();
        main.update(cx, |app, _, cx| app.refresh_git_diff_worktrees(cx));
        cx.run_until_parked();
        let (listed, error) = main.update(cx, |app, _, _| {
            let changes = &app.git_diff_worktree_files[&wt.wid];
            (changes.file_count(), changes.error.clone())
        });
        assert_eq!(listed, 1, "what it can list stays");
        let error = error.expect("the row says why");
        assert!(error.contains("gone"), "{error}");
    });
}

/// Git removes no locked one, and nothing else in muxel shows that it's there.
#[test]
fn a_locked_worktree_stays_listed_after_delete() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        let path = wt.path.to_string_lossy().into_owned();
        fx.a.git(&["worktree", "lock", &path]);
        delete(cx, main, &wt);
        let found = there(cx, main, fx, &wt);
        let notice = last_notice(cx, main);
        // Before a check can fail: the fixture couldn't clean up a locked one.
        fx.a.git(&["worktree", "unlock", &path]);
        assert_eq!(found, [true; 3]);
        assert!(notice.starts_with("Worktree not removed: "), "{notice}");
    });
}

/// Git refuses this one too, but it's no use to anybody. The feed says where it is.
#[test]
fn delete_takes_a_worktree_git_cannot_read_off_the_list() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        let link = wt.path.join(".git");
        let was = std::fs::read(&link).unwrap();
        std::fs::write(&link, "gitdir: nowhere\n").unwrap();
        let question = delete(cx, main, &wt);
        let found = there(cx, main, fx, &wt);
        let notice = last_notice(cx, main);
        std::fs::write(&link, was).unwrap();
        assert!(question.contains("couldn't check"), "{question}");
        assert_eq!(found, [true, true, false]);
        assert!(notice.starts_with("Worktree not removed: "), "{notice}");
    });
}

/// With a folder there all the same, nobody can say whose it is.
#[test]
fn delete_finishes_one_that_git_has_dropped_already_if_its_folder_is_gone() {
    for folder in [false, true] {
        with_app(|cx, main, fx| {
            let wt = worktree_of_a(cx, main, fx, Some("main"));
            let path = wt.path.to_string_lossy().into_owned();
            fx.a.git(&["worktree", "remove", "--force", &path]);
            if folder {
                std::fs::create_dir_all(&wt.path).unwrap();
            }
            delete(cx, main, &wt);
            let found = there(cx, main, fx, &wt);
            let notice = last_notice(cx, main);
            if folder {
                // The fixture would ask git to remove it.
                std::fs::remove_dir_all(&wt.path).unwrap();
            }
            assert_eq!(found, [folder, folder, false], "{notice}");
            let kept = notice.starts_with("Worktree not removed: ");
            assert_eq!(kept, folder, "{notice}");
        });
    }
}

/// One on a drive that isn't connected, say. Git's prune drops it, with what is staged
/// there.
#[test]
fn deleting_a_worktree_leaves_one_whose_folder_is_away_listed() {
    let ways: [Step; 2] = [
        |cx, main, wt| {
            delete(cx, main, wt);
        },
        |cx, main, wt| {
            main.update(cx, |app, _, cx| app.discard_worktree(wt.wid, cx));
            cx.run_until_parked();
        },
    ];
    for way in ways {
        with_app(|cx, main, fx| {
            let away = crate::test_support::short_temp_path();
            let shown = away.to_string_lossy().into_owned();
            fx.a.git(&["worktree", "add", "-q", "--detach", &shown]);
            std::fs::remove_dir_all(&away).unwrap();
            let wt = worktree_of_a(cx, main, fx, Some("main"));
            way(cx, main, &wt);
            assert_eq!(there(cx, main, fx, &wt), [false; 3]);
            let listed = fx.a.git(&["worktree", "list"]);
            assert_eq!(listed.lines().count(), 2, "{listed}");
        });
    }
}

/// Its folder goes by force, with whatever an agent had written there by then.
#[test]
fn nothing_opens_in_a_worktree_while_git_deletes_it() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        ask_to_delete(cx, main, &wt);
        main.update(cx, |app, window, cx| {
            app.run_confirm(window, cx);
            app.spawn_into_worktree(wt.wid, window, cx);
            assert!(app.workspace.instances_using(wt.wid).is_empty());
        });
        let notice = last_notice(cx, main);
        assert!(notice.starts_with("Worktree busy: "), "{notice}");
        cx.run_until_parked();
        assert_eq!(there(cx, main, fx, &wt), [false; 3]);
    });
}

/// It comes once muxel has looked in the worktree, and that can take a while.
#[test]
fn the_question_before_delete_never_takes_the_place_of_another() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        main.update(cx, |app, _, cx| {
            app.ask_delete_worktree(wt.wid, cx);
            app.request_confirm("other", "", "", ConfirmAction::StashPop(fx.pid), cx);
        });
        cx.run_until_parked();
        let open = main.update(cx, |app, _, _| {
            app.confirm.as_ref().map(|open| open.title.to_string())
        });
        assert_eq!(open.as_deref(), Some("other"));
        let notice = last_notice(cx, main);
        assert!(notice.starts_with("fixture wasn't deleted: "), "{notice}");
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
    });
}

/// Nothing listens on that host, so nobody has removed anything there.
#[test]
fn a_worktree_on_a_host_stays_listed_when_the_host_does_not_answer() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        main.update(cx, |app, _, _| {
            let mut host = RemoteHost::new("fixture", "127.0.0.1");
            host.port = Some(1);
            app.workspace.project_mut(fx.pid).unwrap().remote = Some(RemoteRef {
                host_id: host.id,
                remote_root: "/srv/fixture".into(),
            });
            app.remotes.push(host);
        });
        let question = delete(cx, main, &wt);
        assert!(question.contains("on the project's host"), "{question}");
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
        let notice = last_notice(cx, main);
        let told = notice.starts_with("Worktree removal not confirmed: ");
        assert!(told, "{notice}");
    });
}

/// A worktree with a new file that isn't committed, once it has been asked about.
fn asked_about_a_draft(cx: &mut TestAppContext, main: &Main, fx: &Fixture) -> WorktreeOfA {
    let wt = worktree_of_a(cx, main, fx, Some("main"));
    std::fs::write(wt.path.join("draft.txt"), "draft\n").unwrap();
    last_pane_closed(cx, main, &wt);
    assert_eq!(asked(cx, main), Some((1, 1)));
    wt
}

fn commit() -> WorktreeDisposeAction {
    WorktreeDisposeAction::Commit("saved".into())
}

fn merge() -> WorktreeDisposeAction {
    WorktreeDisposeAction::Merge("saved".into())
}

/// The subject of the newest commit on `branch`.
fn newest(fx: &Fixture, branch: &str) -> String {
    fx.a.git(&["log", "-1", "--format=%s", branch])
}

/// Whether the main window shows the element marked `selector`, with git as far as it is.
pub(super) fn shows(cx: &TestAppContext, main: &Main, selector: &'static str) -> bool {
    let mut visual = VisualTestContext::from_window(main.window.into(), cx);
    visual.update(|window, cx| {
        let _ = window.draw(cx);
    });
    visual.debug_bounds(selector).is_some()
}

/// A hook can take as long as it likes, and the window is free meanwhile.
#[test]
fn git_does_what_was_answered_after_the_window_is_free_again() {
    for action in [commit(), merge(), WorktreeDisposeAction::Discard] {
        with_app(|cx, main, fx| {
            let wt = asked_about_a_draft(cx, main, fx);
            give(cx, main, action);
            assert_eq!(there(cx, main, fx, &wt), [true; 3]);
            let status = git_out(&wt.path, &["status", "--porcelain"]);
            assert_eq!(status, "?? draft.txt");
            assert!(
                shows(cx, main, "worktree-at-work"),
                "its row doesn't say so"
            );
            cx.run_until_parked();
            assert!(!wt.path.exists());
            assert!(!shows(cx, main, "worktree-at-work"));
        });
    }
}

#[test]
fn a_worktree_git_is_at_work_on_is_left_alone() {
    type Action = fn(&mut MuxelApp, Uuid, &mut Window, &mut Context<MuxelApp>);
    let others: [(&str, Action); 10] = [
        ("Resolve", |app, wid, _, cx| app.review_worktree(wid, cx)),
        ("Delete", |app, wid, _, cx| app.ask_delete_worktree(wid, cx)),
        ("Discard worktree", |app, wid, _, cx| {
            app.discard_worktree(wid, cx)
        }),
        ("Discard changes", |app, wid, _, cx| {
            app.discard_worktree_changes(wid, cx)
        }),
        ("Push branch", |app, wid, window, cx| {
            app.worktree_push_branch(wid, window, cx)
        }),
        ("Create PR", |app, wid, window, cx| {
            app.worktree_create_pr(wid, window, cx)
        }),
        ("New agent here", |app, wid, window, cx| {
            app.spawn_into_worktree(wid, window, cx)
        }),
        ("Open terminal here", |app, wid, window, cx| {
            let dir = app.workspace.worktree(wid).unwrap().path.join("src");
            let panes = app.workspace.instances.len();
            app.open_terminal_at(dir, window, cx);
            assert_eq!(app.workspace.instances.len(), panes);
        }),
        ("Review", |app, wid, window, cx| {
            app.run_runner_in_worktree(app.runners[0].id, wid, window, cx)
        }),
        ("Stage", |app, wid, window, cx| {
            let file = GitSource::Worktree(wid);
            let (ok, err) = (String::new(), String::new());
            app.run_git_source(file, ok, err, |_| Ok(String::new()), window, cx)
        }),
    ];
    with_app(|cx, main, fx| {
        let wt = asked_about_a_draft(cx, main, fx);
        give(cx, main, commit());
        for (name, act) in others {
            main.update(cx, |app, window, cx| {
                app.notifications.clear();
                act(app, wt.wid, window, cx);
                let said: Vec<_> = app.notifications.iter().map(|n| &*n.title).collect();
                assert_eq!(said, ["Worktree busy"], "{name}");
                assert!(app.workspace.instances_using(wt.wid).is_empty(), "{name}");
            });
        }
        cx.run_until_parked();
        assert_eq!(there(cx, main, fx, &wt), [false, true, false]);
        assert_eq!(newest(fx, "muxel/wt"), "saved");
    });
}

#[test]
fn the_next_worktree_is_asked_about_and_committed_meanwhile() {
    with_app(|cx, main, fx| {
        let first = asked_about_a_draft(cx, main, fx);
        let second = worktree_on(cx, main, fx, Some("main"), "muxel/second");
        give(cx, main, commit());
        main.update(cx, |app, _, cx| app.review_worktree(second.wid, cx));
        assert!(first.path.exists(), "git ran before the second question");
        assert_eq!(asked(cx, main), Some((0, 1)));
        std::fs::write(second.path.join("draft.txt"), "draft\n").unwrap();
        answer(cx, main, commit());
        assert!(!first.path.exists() && !second.path.exists());
        for branch in ["muxel/wt", "muxel/second"] {
            assert_eq!(newest(fx, branch), "saved");
        }
    });
}

/// What was checked when the commit began isn't true any more.
#[test]
fn a_pane_that_is_there_after_the_commit_keeps_the_worktree() {
    with_app(|cx, main, fx| {
        let wt = asked_about_a_draft(cx, main, fx);
        give(cx, main, commit());
        main.update(cx, |app, _, _| {
            let mut pane = Instance::shell(fx.pid);
            pane.worktree_id = Some(wt.wid);
            app.workspace.add_instance(pane);
        });
        cx.run_until_parked();
        assert_eq!(newest(fx, "muxel/wt"), "saved");
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
    });
}

#[test]
fn a_project_stays_while_git_is_at_work_in_it() {
    with_app(|cx, main, fx| {
        let _wt = asked_about_a_draft(cx, main, fx);
        give(cx, main, commit());
        let mut remove = || {
            main.update(cx, |app, _, cx| app.delete_project(fx.pid, cx));
            cx.run_until_parked();
            main.update(cx, |app, _, _| app.workspace.project(fx.pid).is_none())
        };
        assert!(!remove());
        assert!(remove(), "it can go once git is done");
    });
}

/// Choose **Quit** in its question. Returns whether muxel is quitting.
fn quit(cx: &mut TestAppContext, main: &Main) -> bool {
    main.update(cx, |app, _, cx| {
        app.show_quit_confirm = true;
        app.confirm_quit_dialog(cx);
        app.confirm_quit
    })
}

/// Muxel is what aborts a merge that fails.
#[test]
fn quit_waits_for_a_merge_and_can_be_cancelled_meanwhile() {
    for cancel in [false, true] {
        with_app(|cx, main, fx| {
            let wt = asked_about_a_draft(cx, main, fx);
            give(cx, main, merge());
            assert!(!quit(cx, main));
            assert!(
                shows(cx, main, "quit-git"),
                "it doesn't say what it waits for"
            );
            if cancel {
                main.update(cx, |app, _, _| app.cancel_quit_dialog());
            }
            cx.run_until_parked();
            assert_eq!(there(cx, main, fx, &wt), [false; 3]);
            let quitting = main.update(cx, |app, _, _| app.confirm_quit);
            assert_eq!(quitting, !cancel);
        });
    }
}

#[test]
fn muxel_stays_open_to_say_why_a_merge_failed() {
    with_app(|cx, main, fx| {
        let wt = asked_about_a_draft(cx, main, fx);
        fx.a.commit(&[("notes.txt", "first\nother\n")], "in its way");
        give(cx, main, merge());
        assert!(!quit(cx, main));
        cx.run_until_parked();
        let [quitting, asking] =
            main.update(cx, |app, _, _| [app.confirm_quit, app.show_quit_confirm]);
        assert!(!quitting && !asking);
        let notice = last_notice(cx, main);
        assert!(notice.starts_with("Worktree kept: git merge"), "{notice}");
        assert!(notice.contains("notes.txt"), "{notice}");
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
    });
}

/// Git finishes a commit by itself. Nothing would take the worktree off the list, so it
/// isn't removed either.
#[test]
fn quit_leaves_a_commit_to_git_and_keeps_the_worktree() {
    with_app(|cx, main, fx| {
        let wt = asked_about_a_draft(cx, main, fx);
        give(cx, main, commit());
        assert!(quit(cx, main));
        cx.run_until_parked();
        assert_eq!(newest(fx, "muxel/wt"), "saved");
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
    });
}

#[test]
fn restart_for_an_update_does_not_cut_a_merge_off() {
    with_app(|cx, main, fx| {
        let _wt = asked_about_a_draft(cx, main, fx);
        give(cx, main, merge());
        main.update(cx, |app, _, cx| {
            app.update_state = UpdateState::Ready {
                plan: RelaunchPlan::Executable("nowhere".into()),
                error: None,
            };
            app.begin_pending_restart(cx);
            let UpdateState::Ready { error, .. } = &app.update_state else {
                panic!("it restarts");
            };
            let why = error.as_deref().unwrap_or_default();
            assert!(why.starts_with("Merging fixture into main"), "{why}");
        });
    });
}

/// Open another workspace, and return what the one before it saved.
fn change_workspace(cx: &mut TestAppContext, main: &Main) -> muxel_core::Workspace {
    let next = Uuid::new_v4();
    let left = main.update(cx, |app, window, cx| {
        let left = app.current_workspace.unwrap();
        app.enter_workspace(next, window, cx);
        left
    });
    // It is tried again every 20 ms.
    for _ in 0..5 {
        cx.executor().advance_clock(Duration::from_millis(20));
        cx.run_until_parked();
    }
    let now = main.update(cx, |app, _, _| app.current_workspace);
    assert_eq!(now, Some(next));
    let document = muxel_store::workspace_doc_path(left).unwrap();
    muxel_store::load_workspace_from(&document).unwrap()
}

#[test]
fn a_worktree_that_goes_as_the_workspace_changes_is_not_listed_later() {
    with_app(|cx, main, fx| {
        let wt = asked_about_a_draft(cx, main, fx);
        give(cx, main, WorktreeDisposeAction::Discard);
        let saved = change_workspace(cx, main);
        assert!(!wt.path.exists());
        assert!(saved.worktree(wt.wid).is_none());
    });
}

#[test]
fn a_worktree_committed_after_the_workspace_changed_is_kept() {
    with_app(|cx, main, fx| {
        let wt = asked_about_a_draft(cx, main, fx);
        give(cx, main, commit());
        let saved = change_workspace(cx, main);
        assert_eq!(newest(fx, "muxel/wt"), "saved");
        assert!(wt.path.exists());
        assert!(saved.worktree(wt.wid).is_some_and(|w| w.detached));
    });
}

/// With tray Quit, the window can still be used while muxel's last panes close.
#[test]
fn nothing_new_starts_once_muxel_is_quitting() {
    with_app(|cx, main, fx| {
        let wt = asked_about_a_draft(cx, main, fx);
        main.update(cx, |app, _, _| app.confirm_quit = true);
        answer(cx, main, merge());
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
    });
}

/// With the project on no branch, each has its commit on the other's branch as well.
#[test]
fn two_worktrees_on_the_same_commit_dont_both_go() {
    with_app(|cx, main, fx| {
        let first = worktree_of_a(cx, main, fx, Some("main"));
        let second = worktree_on(cx, main, fx, Some("main"), "muxel/second");
        git_out(&second.path, &["reset", "-q", "--hard", "muxel/wt"]);
        fx.a.git(&["switch", "-q", "--detach"]);
        main.update(cx, |app, _, cx| {
            app.dispose_worktree_if_orphaned(first.wid, cx);
            app.dispose_worktree_if_orphaned(second.wid, cx);
        });
        cx.run_until_parked();
        assert_eq!([first.path.exists(), second.path.exists()], [false, true]);
        assert_eq!(newest(fx, "muxel/second"), "worktree work");
    });
}

/// Have `hook` run `script` in the project, as somebody could while a hook takes its time.
fn set_hook(fx: &Fixture, hook: &str, script: &str) {
    let project = fx.a.path().to_string_lossy().replace('\\', "/");
    let hooks = format!("{project}/.git/hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    fx.a.git(&["config", "core.hooksPath", &hooks]);
    let hook = format!("{hooks}/{hook}");
    let script = format!(
        "#!/bin/sh\nunset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE\ncd '{project}'\n{script}\n"
    );
    std::fs::write(&hook, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// **Stage** in the Changes panel does that, and the window is free meanwhile.
#[test]
fn what_is_staged_in_the_project_while_a_merge_waits_for_its_hook_stays() {
    with_app(|cx, main, fx| {
        let wt = asked_about_a_draft(cx, main, fx);
        // Windows git's system core.autocrlf=true would put the file back with CRLF.
        fx.a.git(&["config", "core.autocrlf", "false"]);
        // So that git makes a commit for the merge, which the hook can refuse.
        fx.a.commit(&[("other.txt", "other\n")], "meanwhile");
        let stage = "echo plan > plan.txt; git add plan.txt; exit 1";
        set_hook(fx, "pre-merge-commit", stage);
        answer(cx, main, merge());
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
        let status = fx.a.git(&["status", "--porcelain"]);
        let notice = last_notice(cx, main);
        assert_eq!(status.trim(), "A  plan.txt", "{notice}");
        assert!(notice.starts_with("Worktree kept: "), "{notice}");
    });
}

/// The project's branch was the right one when the commit began.
#[test]
fn a_merge_does_not_go_into_a_branch_the_project_switched_to_meanwhile() {
    with_app(|cx, main, fx| {
        let wt = asked_about_a_draft(cx, main, fx);
        fx.a.git(&["branch", "other"]);
        let before = newest(fx, "other");
        set_hook(fx, "pre-commit", "git switch -q other");
        answer(cx, main, merge());
        assert_eq!(newest(fx, "other"), before);
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
        let notice = last_notice(cx, main);
        assert!(notice.contains("is on other now, not main"), "{notice}");
    });
}

/// On Windows a folder can't go while git is reading in it.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn the_changes_panel_reads_nothing_while_a_worktree_is_removed() {
    with_app(|cx, main, fx| {
        let wt = asked_about_a_draft(cx, main, fx);
        dock_changes(cx, main);
        main.update(cx, |app, _, cx| {
            app.set_git_diff_tab(GitDiffTab::Worktrees, cx)
        });
        cx.run_until_parked();
        let listed = |cx: &mut TestAppContext| {
            main.update(cx, |app, _, _| {
                app.git_diff_worktree_files.contains_key(&wt.wid)
            })
        };
        assert!(listed(cx));
        give(cx, main, WorktreeDisposeAction::Discard);
        assert!(wt.path.exists());
        main.update(cx, |app, _, cx| app.request_changes(cx));
        let reads = main.update(cx, |app, _, _| {
            app.diff_panes.schedule.running(CHANGES_WORKTREES)
        });
        assert!(!reads);
        cx.run_until_parked();
        assert!(!wt.path.exists());
        assert!(!listed(cx), "it goes on once the folder is gone");
    });
}

/// A worktree whose branch the project already has all of.
fn landed(cx: &mut TestAppContext, main: &Main, fx: &Fixture) -> WorktreeOfA {
    let wt = worktree_of_a(cx, main, fx, Some("main"));
    fx.a.git(&["merge", "-q", "--ff-only", "muxel/wt"]);
    wt
}

/// Add a terminal that belongs to the worktree `wid`, or to none.
fn terminal(
    cx: &mut TestAppContext,
    main: &Main,
    wid: Option<Uuid>,
    dir: Option<&Path>,
    mut pane: Instance,
) -> Uuid {
    pane.custom_name = Some("Helper".into());
    pane.worktree_id = wid;
    pane.launch_dir = dir.map(Path::to_path_buf);
    let iid = pane.id;
    main.update(cx, |app, _, _| {
        // Undo would start it otherwise.
        app.failed_launches.insert(iid, String::new());
        app.workspace.add_instance(pane)
    });
    iid
}

fn own_pane(cx: &mut TestAppContext, main: &Main, fx: &Fixture, wt: &WorktreeOfA) -> Uuid {
    terminal(cx, main, Some(wt.wid), None, Instance::shell(fx.pid))
}

/// As `ctl new --cwd` opens one in `dir`.
fn helper_in(cx: &mut TestAppContext, main: &Main, fx: &Fixture, dir: &Path) -> Uuid {
    terminal(cx, main, None, Some(dir), Instance::shell(fx.pid))
}

fn gone(cx: &mut TestAppContext, main: &Main, pane: Uuid) {
    main.update(cx, |app, _, _| app.workspace.remove_instance_meta(pane));
}

const HELPER_KEEPS_IT: &str = "Worktree kept: Helper is working in fixture.";

#[test]
fn a_worktree_stays_while_another_agent_works_in_its_folder() {
    let delete: Step =
        |cx, main, wt| main.update(cx, |app, _, cx| app.ask_delete_worktree(wt.wid, cx));
    for look in LOOKS.into_iter().chain([delete]) {
        with_app(|cx, main, fx| {
            let wt = landed(cx, main, fx);
            let helper = helper_in(cx, main, fx, &wt.path);
            look(cx, main, &wt);
            assert_eq!(asked(cx, main), None);
            assert_eq!(there(cx, main, fx, &wt), [true; 3]);
            assert_eq!(last_notice(cx, main), HELPER_KEEPS_IT);
            gone(cx, main, helper);
            review(cx, main, &wt);
            assert_eq!(there(cx, main, fx, &wt), [false; 3]);
        });
    }
}

#[test]
fn what_would_close_a_worktrees_panes_closes_none_while_another_agent_works_there() {
    let removals: [Step; 3] = [
        |cx, main, wt| main.update(cx, |app, _, cx| app.discard_worktree(wt.wid, cx)),
        |cx, main, wt| {
            main.update(cx, |app, _, cx| {
                app.remove_merged_worktree(wt.wid, "main".into(), cx)
            })
        },
        |cx, main, wt| {
            let gone = main.update(cx, |app, _, cx| app.discard_run_worktree(wt.wid, cx));
            assert!(!gone);
        },
    ];
    for remove in removals {
        with_app(|cx, main, fx| {
            let wt = landed(cx, main, fx);
            let own = own_pane(cx, main, fx, &wt);
            helper_in(cx, main, fx, &wt.path);
            remove(cx, main, &wt);
            cx.run_until_parked();
            assert_eq!(there(cx, main, fx, &wt), [true; 3]);
            assert_eq!(last_notice(cx, main), HELPER_KEEPS_IT);
            main.update(cx, |app, _, _| {
                assert!(app.workspace.instance(own).is_some())
            });
        });
    }
}

/// Another way to the folder `dir`.
fn link_to(dir: &Path) -> PathBuf {
    let link = crate::test_support::short_temp_path();
    #[cfg(windows)]
    {
        let mut junction = std::process::Command::new("cmd");
        junction.args(["/c", "mklink", "/J"]).arg(&link).arg(dir);
        assert!(junction.output().unwrap().status.success());
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(dir, &link).unwrap();
    link
}

#[test]
fn the_folder_is_the_same_however_it_is_written() {
    with_app(|cx, main, fx| {
        let wt = landed(cx, main, fx);
        let below = wt.path.join("empty");
        std::fs::create_dir(&below).unwrap();
        let link = link_to(&wt.path);
        let mut ways = vec![below, wt.path.join("deleted"), link.clone()];
        if cfg!(windows) {
            let path = wt.path.to_string_lossy().replace('\\', "/");
            ways.push(path.to_uppercase().into());
        }
        for way in ways {
            let helper = helper_in(cx, main, fx, &way);
            review(cx, main, &wt);
            assert!(wt.path.join("notes.txt").exists(), "{way:?}");
            assert_eq!(last_notice(cx, main), HELPER_KEEPS_IT, "{way:?}");
            gone(cx, main, helper);
        }
        #[cfg(windows)]
        std::fs::remove_dir(&link).unwrap();
        #[cfg(unix)]
        std::fs::remove_file(&link).unwrap();

        // Neither of these is in it.
        let beside = PathBuf::from(format!("{}2", wt.path.display()));
        std::fs::create_dir(&beside).unwrap();
        helper_in(cx, main, fx, &beside);
        helper_in(cx, main, fx, Path::new("/nowhere/at/all"));
        review(cx, main, &wt);
        std::fs::remove_dir(&beside).unwrap();
        assert_eq!(there(cx, main, fx, &wt), [false; 3]);
    });
}

/// It stays anyway, so what happens to the files in it isn't asked.
#[test]
fn closing_the_last_pane_asks_nothing_while_another_agent_works_there() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        let own = own_pane(cx, main, fx, &wt);
        let helper = helper_in(cx, main, fx, &wt.path);
        let close = |cx: &mut TestAppContext, panes: Vec<Uuid>| {
            main.update(cx, |app, _, cx| app.preflight_close_worktrees(panes, cx))
        };
        assert_eq!(close(cx, vec![own]), Some(vec![own]));
        assert_eq!(asked(cx, main), None);
        assert_eq!(close(cx, vec![own, helper]), None, "both go");
        assert_eq!(asked(cx, main), Some((0, 1)));
    });
}

#[test]
fn an_agent_that_is_there_after_the_commit_keeps_the_worktree() {
    with_app(|cx, main, fx| {
        let wt = asked_about_a_draft(cx, main, fx);
        give(cx, main, commit());
        helper_in(cx, main, fx, &wt.path);
        cx.run_until_parked();
        assert_eq!(newest(fx, "muxel/wt"), "saved");
        assert_eq!(there(cx, main, fx, &wt), [true; 3]);
        assert_eq!(last_notice(cx, main), HELPER_KEEPS_IT);
    });
}

/// It began to close later, so it can still be brought back when the last own pane is gone.
#[test]
fn a_worktree_goes_once_the_other_agent_has_closed_as_well() {
    for (at_once, then) in [
        (false, "it closes"),
        (false, "it comes back"),
        (false, "a peer closes it"),
        (true, "it closes"),
        (true, "it comes back"),
    ] {
        with_app(|cx, main, fx| {
            let wt = landed(cx, main, fx);
            let own = own_pane(cx, main, fx, &wt);
            let helper = helper_in(cx, main, fx, &wt.path);
            let later = main.update(cx, |app, _, cx| {
                // With tmux on this machine, a close waits for the shared layout.
                app.use_tmux = false;
                app.workspace.project_mut(fx.pid).unwrap().layout = Some(PaneNode::leaf(helper));
                if at_once {
                    // The own pane's program has exited, so that one has no Undo.
                    let all = vec![own, helper];
                    app.admit_close_with_facts(
                        all,
                        CloseAdmission::Confirmed,
                        cx,
                        |app, iid, cx| {
                            let mut facts = app.close_facts(iid, cx);
                            facts.attributable = true;
                            (facts.status, facts.evidence) = if iid == own {
                                (AgentState::Exited, CloseEvidence::Process)
                            } else {
                                (AgentState::Working, CloseEvidence::Title)
                            };
                            facts
                        },
                    );
                    assert!(app.workspace.instance(own).is_none());
                    return app.close_groups[0].id;
                }
                let [first, later] =
                    [own, helper].map(|pane| app.hold_closes(vec![(pane, true)], None, cx));
                app.finalize_close_group(first.unwrap(), cx);
                later.unwrap()
            });
            cx.run_until_parked();
            assert_eq!(there(cx, main, fx, &wt), [true; 3]);
            assert_eq!(last_notice(cx, main), "");
            main.update(cx, |app, window, cx| match then {
                "it closes" => app.finalize_close_group(later, cx),
                "it comes back" => app.undo_close(later, window, cx),
                _ => {
                    let mut peer = app.sync_capture(fx.pid, 1).unwrap();
                    peer.instances.retain(|pane| pane.id != helper);
                    assert!(muxel_core::remove(&mut peer.layout, helper));
                    app.adopt_peer_layout(fx.pid, peer, window, cx);
                }
            });
            let brought_back = then == "it comes back";
            cx.run_until_parked();
            assert_eq!(there(cx, main, fx, &wt), [brought_back; 3], "{then}");
            let said = if brought_back { HELPER_KEEPS_IT } else { "" };
            assert_eq!(last_notice(cx, main), said);
        });
    }
}

/// Claude moved there by itself, and that is where muxel wakes it. Its transcript moves
/// along, which muxel may not know yet.
#[test]
fn a_sleeping_agent_keeps_the_worktree_its_conversation_is_in() {
    for known in [true, false] {
        with_app(|cx, main, fx| {
            let wt = landed(cx, main, fx);
            let home = crate::test_support::short_temp_path();
            let _home = claude_test_home(Some(home.clone()));
            let id = Uuid::new_v4().to_string();
            let transcript = muxel_core::claude_session_path(&home, &wt.path, &id);
            let before = muxel_core::claude_session_path(&home, fx.a.path(), &id);
            std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
            let entry = serde_json::json!({ "cwd": wt.path }).to_string();
            std::fs::write(&transcript, entry + "\n").unwrap();
            let mut claude = Instance::from_preset(fx.pid, &AgentPreset::claude());
            claude.session_id = Some(id);
            claude.session_path = Some(if known { transcript } else { before });
            terminal(cx, main, None, None, claude);
            last_pane_closed(cx, main, &wt);
            std::fs::remove_dir_all(&home).unwrap();
            assert_eq!(there(cx, main, fx, &wt), [true; 3], "known: {known}");
            assert_eq!(last_notice(cx, main), HELPER_KEEPS_IT);
        });
    }
}
