//! What was typed in an editor and not saved: muxel says so before it's gone.

use super::popout_lifecycle_tests::with_visual_app;
use super::{EditorSnapshot, MuxelApp, WorkspaceMeta};
use gpui::{Entity, EntityInputHandler, Modifiers, VisualTestContext, point, px};
use muxel_core::{Instance, PaneNode, Project};
use uuid::Uuid;

/// Open a workspace with `notes.md` in an editor, and type into it if `typed`.
fn open_a_note(app: &Entity<MuxelApp>, typed: bool, cx: &mut VisualTestContext) -> Uuid {
    let root = muxel_store::data_dir().unwrap().join("project");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("notes.md"), "saved").unwrap();
    let iid = cx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app._status_timer = gpui::Task::ready(());
            app.show_terms = false;
            app.show_workspace_selector = false;
            app.current_workspace = Some(Uuid::new_v4());
            let pid = app.workspace.add_project(Project::new("project", &root));
            app.workspace.active_project = Some(pid);
            let editor = Instance::editor(pid, Some(root.join("notes.md")));
            let iid = editor.id;
            app.workspace.add_instance(editor);
            app.workspace.project_mut(pid).unwrap().layout = Some(PaneNode::leaf(iid));
            app.spawn_project_pane(iid, window, cx);
            let input = app.editors[&iid].read(cx).input_for_test();
            if typed {
                input.update(cx, |input, cx| {
                    input.replace_text_in_range(None, "typed, ", window, cx);
                });
            }
            iid
        })
    });
    cx.run_until_parked();
    app.read_with(cx, |app, cx| {
        assert_eq!(
            app.editors[&iid].read(cx).is_dirty(cx),
            typed,
            "the fixture"
        );
    });
    iid
}

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

/// Whether the Quit question is on screen and names the note.
fn quit_names_the_note(cx: &mut VisualTestContext) -> bool {
    draw(cx);
    cx.debug_bounds("Quit muxel?").is_some() && cx.debug_bounds("project: notes.md").is_some()
}

/// Open the workspace picker with one other workspace in it.
fn pick_from_one(app: &Entity<MuxelApp>, cx: &mut VisualTestContext) -> Uuid {
    let id = Uuid::new_v4();
    app.update(cx, |app, cx| {
        app.open_workspace_selector(cx);
        app.workspaces.workspaces = vec![WorkspaceMeta {
            id,
            name: "other".into(),
        }];
    });
    id
}

fn click_the_other_workspace(cx: &mut VisualTestContext) {
    draw(cx);
    let list = cx.debug_bounds("workspaces-list").expect("the picker");
    let name = point(list.left() + px(20.0), list.center().y);
    cx.simulate_click(name, Modifiers::none());
    draw(cx);
}

/// Nothing is gone yet, and a question on screen names the note.
fn asks_about(note: Uuid, app: &Entity<MuxelApp>, cx: &mut VisualTestContext) {
    app.read_with(cx, |app, cx| {
        let text = app.editors.get(&note).map(|note| note.read(cx).text(cx));
        assert_eq!(text.as_deref(), Some("typed, saved"), "the text is gone");
        assert!(app.main_draws_confirm(), "no question");
        let details = app.confirm.as_ref().unwrap().details.iter();
        let named: Vec<_> = details.map(|(of, file)| format!("{of}: {file}")).collect();
        assert_eq!(named, ["project: notes.md"]);
    });
}

#[test]
fn the_quit_question_names_unsaved_text() {
    with_visual_app(|app, cx| {
        open_a_note(&app, true, cx);
        for by_the_x in [true, false] {
            if by_the_x {
                assert!(!cx.simulate_close());
            } else {
                app.update(cx, |app, cx| app.request_quit(cx));
            }
            assert!(quit_names_the_note(cx), "by the window's X: {by_the_x}");
            app.update(cx, |app, cx| {
                assert!(!app.confirm_quit);
                app.cancel_quit_dialog();
                cx.notify();
            });
        }
    });
}

/// Also while the editor is on its way back from a window of its own.
#[test]
fn the_tray_asks_before_it_quits_with_unsaved_text() {
    for moving in [false, true] {
        with_visual_app(|app, cx| {
            let note = open_a_note(&app, true, cx);
            cx.update(|window, cx| {
                app.update(cx, |app, cx| {
                    if moving {
                        let editor = app.editors.remove(&note).unwrap();
                        let text = EditorSnapshot::capture(&editor, cx);
                        app.pending_editor_rebuild.push((note, text));
                    }
                    app.handle_tray_action(muxel_tray::TrayAction::Quit, window, cx);
                    assert!(!app.confirm_quit, "it quit unasked, moving: {moving}");
                });
            });
            assert!(quit_names_the_note(cx), "moving: {moving}");
        });
    }
}

#[test]
fn another_workspace_opens_only_after_a_word_about_unsaved_text() {
    with_visual_app(|app, cx| {
        let note = open_a_note(&app, true, cx);
        let other = pick_from_one(&app, cx);
        click_the_other_workspace(cx);
        asks_about(note, &app, cx);
        app.update(cx, |app, cx| app.cancel_confirm(cx));

        click_the_other_workspace(cx);
        asks_about(note, &app, cx);
        cx.update(|window, cx| app.update(cx, |app, cx| app.run_confirm(window, cx)));
        app.read_with(cx, |app, _| {
            assert_eq!(app.current_workspace, Some(other));
            assert!(app.editors.is_empty() && app.confirm.is_none());
        });
    });
}

#[test]
fn a_new_workspace_is_made_only_after_a_word_about_unsaved_text() {
    with_visual_app(|app, cx| {
        let note = open_a_note(&app, true, cx);
        pick_from_one(&app, cx);
        let made = |app: &MuxelApp| {
            let made = app.workspaces.workspaces.iter().find(|w| w.name == "new");
            made.map(|workspace| workspace.id)
        };
        cx.update(|window, cx| {
            app.update(cx, |app, cx| {
                let name = app.workspace_name_input.clone();
                name.update(cx, |name, cx| name.set_value("new", window, cx));
                app.create_workspace_from_input(window, cx);
            });
        });
        asks_about(note, &app, cx);
        cx.update(|window, cx| {
            app.update(cx, |app, cx| {
                assert_eq!(made(app), None);
                app.cancel_confirm(cx);
                // The name is still there to try again.
                app.create_workspace_from_input(window, cx);
                app.run_confirm(window, cx);
                assert!(made(app).is_some() && app.current_workspace == made(app));
                assert!(app.workspace_name_input.read(cx).value().is_empty());
            });
        });
    });
}

#[test]
fn another_workspace_opens_at_once_with_everything_saved() {
    with_visual_app(|app, cx| {
        open_a_note(&app, false, cx);
        let other = pick_from_one(&app, cx);
        click_the_other_workspace(cx);
        app.read_with(cx, |app, _| {
            assert!(app.confirm.is_none());
            assert_eq!(app.current_workspace, Some(other));
        });
    });
}
