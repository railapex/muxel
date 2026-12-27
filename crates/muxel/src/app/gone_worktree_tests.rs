//! Not part of a change: what becomes of unsaved text when its worktree is removed.

use super::diff_refresh_tests::{Fixture, Main, WorktreeOfA, with_app, worktree_of_a};
use super::{ConfirmAction, ExternalChange, OpenFocus, ResourceOrigin};
use gpui::{EntityInputHandler as _, TestAppContext};
use std::time::Duration;
use uuid::Uuid;

/// Open the worktree's `notes.txt` as any file is opened, and type into it.
fn type_there(cx: &mut TestAppContext, main: &Main, fx: &Fixture, wt: &WorktreeOfA) -> Uuid {
    let pane = main.update(cx, |app, window, cx| {
        let near = ResourceOrigin::Chrome { near: None };
        let file = Some(wt.path.join("notes.txt"));
        let pane = app
            .open_editor_at(fx.pid, file, near, OpenFocus::Focus, window, cx)
            .unwrap();
        let input = app.editors[&pane].read(cx).input_for_test();
        input.update(cx, |input, cx| {
            input.replace_text_in_range(None, "typed, ", window, cx);
        });
        assert!(app.editors[&pane].read(cx).is_dirty(cx));
        pane
    });
    cx.run_until_parked();
    pane
}

/// The worktree is gone. The pane has its text and says that its file is gone, and Save As
/// puts the text in another one.
fn text_is_kept(cx: &mut TestAppContext, main: &Main, fx: &Fixture, wt: &WorktreeOfA, pane: Uuid) {
    assert!(!wt.path.exists(), "the worktree is still there");
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    main.update(cx, |app, _, cx| {
        let editor = app.editors.get(&pane).expect("the pane is closed").read(cx);
        assert_eq!(editor.text(cx), "typed, first\nsecond\n");
        assert!(editor.is_dirty(cx));
        let said = editor.external_change();
        assert!(matches!(said, Some(ExternalChange::Deleted)), "no notice");
        app.save_editor_as(pane, cx);
    });
    let saved = fx.b.path().join("saved.txt");
    let picked = saved.clone();
    cx.simulate_new_path_selection(|_| Some(picked));
    cx.run_until_parked();
    let saved = std::fs::read_to_string(saved).unwrap();
    assert_eq!(saved, "typed, first\nsecond\n");
}

#[test]
fn unsaved_text_outlives_a_merged_worktree() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        let pane = type_there(cx, main, fx, &wt);
        main.update(cx, |app, window, cx| {
            app.worktree_merge_into(wt.wid, "main".into(), window, cx)
        });
        cx.run_until_parked();
        main.update(cx, |app, window, cx| {
            let asked = app.confirm.as_ref().map(|asked| &asked.action);
            let removes = matches!(asked, Some(ConfirmAction::RemoveMergedWorktree { .. }));
            assert!(removes, "no question");
            app.run_confirm(window, cx);
        });
        cx.run_until_parked();
        text_is_kept(cx, main, fx, &wt, pane);
    });
}

#[test]
fn unsaved_text_outlives_the_worktree_of_a_run() {
    with_app(|cx, main, fx| {
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        fx.a.git(&["merge", "-q", "--ff-only", "muxel/wt"]);
        let pane = type_there(cx, main, fx, &wt);
        assert!(main.update(cx, |app, _, cx| app.discard_run_worktree(wt.wid, cx)));
        cx.run_until_parked();
        text_is_kept(cx, main, fx, &wt, pane);
    });
}
