//! Discard, in the question about a worktree's work, deletes that for good. Pressed with the
//! keyboard it asks once more, and no key says yes there.
use super::diff_refresh_tests::{Main, WorktreeOfA, with_app, worktree_of_a};
use super::{WorktreeDispose, install_keybindings};
use gpui::{
    Focusable as _, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, MouseButton, VisualTestContext,
};
use muxel_core::Settings;
use uuid::Uuid;

/// The question about a worktree with a changed file and a commit that only it has.
fn with_a_question(run: impl FnOnce(&mut VisualTestContext, &Main, &WorktreeOfA)) {
    with_app(|cx, main, fx| {
        cx.update(|cx| install_keybindings(&Settings::default(), cx));
        let wt = worktree_of_a(cx, main, fx, Some("main"));
        std::fs::write(wt.path.join("draft.txt"), "draft\n").unwrap();
        main.update(cx, |app, _, cx| {
            app.dispose_worktree_if_orphaned(wt.wid, cx)
        });
        let mut cx = VisualTestContext::from_window(main.window.into(), cx);
        cx.run_until_parked();
        assert_eq!(questions(&mut cx, main), ["fixture"]);
        run(&mut cx, main, &wt);
    });
}

/// The worktrees that muxel still asks about.
fn questions(cx: &mut VisualTestContext, main: &Main) -> Vec<String> {
    main.update(cx, |app, _, _| {
        let asked = app.pending_worktree_dispose.iter();
        asked.map(|d| d.name.clone()).collect()
    })
}

/// What muxel asks before it deletes one.
fn asks_again(cx: &mut VisualTestContext, main: &Main) -> Option<String> {
    main.update(cx, |app, _, _| {
        app.confirm.as_ref().map(|asked| asked.message.to_string())
    })
}

/// Press `key` and let it go, as a button needs it.
fn press(cx: &mut VisualTestContext, key: &str) {
    let keystroke = Keystroke::parse(key).unwrap();
    cx.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(KeyUpEvent { keystroke });
    cx.run_until_parked();
}

/// Put the keyboard on Discard: with Tab from the message box, or with a right click.
fn to_discard(cx: &mut VisualTestContext, main: &Main, with_tab: bool) {
    if with_tab {
        main.update(cx, |app, window, cx| {
            let message = app.dispose_commit_input.read(cx).focus_handle(cx);
            window.focus(&message, cx);
        });
        cx.run_until_parked();
        press(cx, "tab");
        press(cx, "tab");
    } else {
        let at = cx.debug_bounds("wt-discard").expect("a button").center();
        cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
    }
}

#[test]
fn no_key_discards_a_worktree() {
    for (with_tab, key) in [(true, "enter"), (true, "space"), (false, "enter")] {
        with_a_question(|cx, main, wt| {
            to_discard(cx, main, with_tab);
            press(cx, key);
            assert!(wt.path.exists(), "{key} deleted it");
            assert_eq!(
                asks_again(cx, main).as_deref(),
                Some(
                    "fixture is deleted with 1 uncommitted file and 1 unmerged commit \
                     (not in main). This can't be undone."
                )
            );
            for next in "enter space tab enter shift-tab space left enter right enter".split(' ') {
                press(cx, next);
                assert!(wt.path.exists(), "{key}, {next} deleted it");
                assert!(asks_again(cx, main).is_some(), "{key}, {next} answered it");
            }
            // Escape goes back to the first question, where Discard still has the keyboard.
            press(cx, "escape");
            assert_eq!(asks_again(cx, main), None);
            assert_eq!(questions(cx, main), ["fixture"]);
            press(cx, key);
            assert!(wt.path.exists(), "{key} deleted it the second time");
            assert!(asks_again(cx, main).is_some());
            main.update(cx, |app, window, cx| app.run_confirm(window, cx));
            cx.run_until_parked();
            assert!(!wt.path.exists(), "you said yes");
            assert!(questions(cx, main).is_empty());
        });
    }
}

#[test]
fn a_click_on_discard_acts_at_once() {
    with_a_question(|cx, main, wt| {
        let discard = cx.debug_bounds("wt-discard").expect("a button");
        cx.simulate_click(discard.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(asks_again(cx, main), None);
        assert!(!wt.path.exists());
        assert!(questions(cx, main).is_empty());
    });
}

/// The question that it's about can be answered another way meanwhile, and the next one is in
/// its place then.
#[test]
fn a_yes_is_only_for_the_worktree_it_was_asked_about() {
    with_a_question(|cx, main, wt| {
        main.update(cx, |app, _, cx| {
            let behind = &app.pending_worktree_dispose[0];
            let first = WorktreeDispose {
                project_id: behind.project_id,
                close_after: Vec::new(),
                close_rest: Vec::new(),
                wid: Uuid::new_v4(),
                name: "another".into(),
                color: 0,
                path: "another".into(),
                root: behind.root.clone(),
                branch: "muxel/another".into(),
                changed: 2,
                unmerged: 0,
                base_label: "main".into(),
            };
            app.pending_worktree_dispose.push_front(first);
            cx.notify();
        });
        cx.run_until_parked();
        to_discard(cx, main, true);
        press(cx, "enter");
        assert_eq!(
            asks_again(cx, main).as_deref(),
            Some("another is deleted with 2 uncommitted files. This can't be undone.")
        );
        main.update(cx, |app, window, cx| {
            app.dispose_worktree_keep(cx);
            app.run_confirm(window, cx);
        });
        cx.run_until_parked();
        assert_eq!(questions(cx, main), ["fixture"]);
        assert!(wt.path.exists(), "it deleted the next one");
    });
}
