//! Removing a project closes its editors, so the question names what was typed in them.

use super::diff_refresh_tests::{Main, with_app};
use super::{ConfirmAction, OpenFocus, Project, ResourceOrigin};
use gpui::{EntityInputHandler as _, Modifiers, MouseButton, TestAppContext, VisualTestContext};
use uuid::Uuid;

/// Open the project's `notes.txt` in a pane.
fn open_notes(cx: &mut TestAppContext, main: &Main, pid: Uuid) -> Uuid {
    let iid = main.update(cx, |app, window, cx| {
        let root = app.workspace.project(pid).unwrap().root_path.clone();
        let near = ResourceOrigin::Chrome { near: None };
        let file = Some(root.join("notes.txt"));
        app.open_editor_at(pid, file, near, OpenFocus::Focus, window, cx)
            .unwrap()
    });
    cx.run_until_parked();
    iid
}

/// Also what you do in a pane's own window, which a question in this one doesn't cover.
fn type_in(cx: &mut TestAppContext, main: &Main, pane: Uuid) {
    main.update(cx, |app, window, cx| {
        let input = app.editors[&pane].read(cx).input_for_test();
        input.update(cx, |input, cx| {
            input.replace_text_in_range(None, "typed, ", window, cx);
        });
    });
    cx.run_until_parked();
}

/// What is in the pane, or `None` once it's closed.
fn text(cx: &mut TestAppContext, main: &Main, pane: Uuid) -> Option<String> {
    main.update(cx, |app, _, cx| {
        app.editors.get(&pane).map(|pane| pane.read(cx).text(cx))
    })
}

/// Choose **Remove**, the last item in the menu of the first project in the sidebar.
fn choose_remove(cx: &mut TestAppContext, main: &Main) {
    // gpui-component never lets go of a menu it opened, so gpui's leak check would fail
    // this test when the app is dropped.
    std::mem::forget(cx.clone());
    let mut visual = VisualTestContext::from_window(main.window.into(), cx);
    let draw = |visual: &mut VisualTestContext| {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    };
    draw(&mut visual);
    let row = visual.debug_bounds("proj-row-0").expect("the row is drawn");
    visual.simulate_mouse_down(row.center(), MouseButton::Right, Modifiers::none());
    draw(&mut visual);
    visual.simulate_keystrokes("up enter");
    draw(&mut visual);
}

/// What the question about project `pid` says, and what it names.
fn asked(cx: &mut TestAppContext, main: &Main, pid: Uuid) -> (String, Vec<String>) {
    main.update(cx, |app, _, _| {
        assert!(app.main_draws_confirm(), "no question");
        let question = app.confirm.as_ref().unwrap();
        assert!(matches!(question.action, ConfirmAction::DeleteProject(of) if of == pid));
        let named = question.details.iter();
        let named = named.map(|(project, file)| format!("{project}: {file}"));
        (question.message.to_string(), named.collect())
    })
}

fn say_yes(cx: &mut TestAppContext, main: &Main) {
    main.update(cx, |app, window, cx| app.run_confirm(window, cx));
    cx.run_until_parked();
}

#[test]
fn removing_a_project_names_its_unsaved_text() {
    with_app(|cx, main, fx| {
        let other = main.update(cx, |app, _, _| {
            app.workspace
                .add_project(Project::new("other", fx.b.path()))
        });
        let [others, notes] = [other, fx.pid].map(|pid| {
            let pane = open_notes(cx, main, pid);
            type_in(cx, main, pane);
            pane
        });
        let typed = Some("typed, first\n".to_string());
        assert_eq!(text(cx, main, notes), typed);

        choose_remove(cx, main);
        let (message, named) = asked(cx, main, fx.pid);
        assert_eq!(named, ["diff fixture: notes.txt"]);
        assert!(
            message.ends_with(" Unsaved changes will be lost."),
            "{message}"
        );
        main.update(cx, |app, _, cx| app.cancel_confirm(cx));
        assert_eq!(text(cx, main, notes), typed);

        choose_remove(cx, main);
        say_yes(cx, main);
        assert_eq!(text(cx, main, notes), None);
        assert_eq!(text(cx, main, others), typed);
    });
}

#[test]
fn text_typed_while_muxel_asks_about_a_project_is_named_before_it_goes() {
    with_app(|cx, main, fx| {
        let notes = open_notes(cx, main, fx.pid);
        choose_remove(cx, main);
        assert!(asked(cx, main, fx.pid).1.is_empty());
        type_in(cx, main, notes);
        say_yes(cx, main);
        assert!(text(cx, main, notes).is_some(), "the text is gone");
        assert_eq!(asked(cx, main, fx.pid).1, ["diff fixture: notes.txt"]);
        say_yes(cx, main);
        assert_eq!(text(cx, main, notes), None);
    });
}

#[test]
fn a_project_with_everything_saved_is_removed_after_the_same_question_as_before() {
    with_app(|cx, main, fx| {
        let notes = open_notes(cx, main, fx.pid);
        choose_remove(cx, main);
        let (message, named) = asked(cx, main, fx.pid);
        assert_eq!(message, "The project and its panes will be removed.");
        assert!(named.is_empty(), "{named:?}");
        say_yes(cx, main);
        assert_eq!(text(cx, main, notes), None);
        main.update(cx, |app, _, _| {
            assert!(app.workspace.project(fx.pid).is_none())
        });
    });
}
