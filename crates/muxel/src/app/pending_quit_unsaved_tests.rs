//! What was typed in an editor and not saved: muxel says so before it's gone.

use super::popout_lifecycle_tests::with_visual_app;
use super::{EditorSnapshot, MuxelApp, WorkspaceMeta, add_tab};
use gpui::{
    AnyWindowHandle, Entity, EntityInputHandler, Modifiers, VisualTestContext, point, px, size,
};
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

/// Open `file` in a tab beside `note`.
fn open_beside(note: Uuid, file: &str, app: &Entity<MuxelApp>, cx: &mut VisualTestContext) -> Uuid {
    let path = muxel_store::data_dir().unwrap().join("project").join(file);
    std::fs::write(&path, "saved").unwrap();
    cx.update(|window, cx| {
        app.update(cx, |app, cx| {
            let pid = app.workspace.active_project.unwrap();
            let editor = Instance::editor(pid, Some(path));
            let iid = editor.id;
            app.workspace.add_instance(editor);
            let layout = &mut app.workspace.project_mut(pid).unwrap().layout;
            assert!(add_tab(layout, note, iid));
            app.spawn_project_pane(iid, window, cx);
            iid
        })
    })
}

fn type_in(
    window: AnyWindowHandle,
    file: Uuid,
    text: &str,
    app: &Entity<MuxelApp>,
    cx: &mut VisualTestContext,
) {
    let input = app.read_with(cx, |app, cx| app.editors[&file].read(cx).input_for_test());
    window
        .update(cx, |_, window, cx| {
            input.update(cx, |input, cx| {
                input.replace_text_in_range(None, text, window, cx);
            });
        })
        .unwrap();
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

/// The text in `file` isn't gone yet, and a question on screen names it as `row`.
fn asks_to_drop(
    file: Uuid,
    text: &str,
    row: &'static str,
    app: &Entity<MuxelApp>,
    cx: &mut VisualTestContext,
) {
    draw(cx);
    app.read_with(cx, |app, cx| {
        let now = app.editors.get(&file).map(|file| file.read(cx).text(cx));
        assert_eq!(now.as_deref(), Some(text), "the text is gone");
        assert!(!app.confirm_quit, "it quit");
    });
    let asked = ["confirm-ok", "quit-confirm"].map(|yes| cx.debug_bounds(yes).is_some());
    assert!(asked.contains(&true), "no question");
    assert!(cx.debug_bounds(row).is_some(), "it doesn't name {row}");
}

fn asks_about(note: Uuid, app: &Entity<MuxelApp>, cx: &mut VisualTestContext) {
    asks_to_drop(note, "typed, saved", "project: notes.md", app, cx);
}

/// Click a button of the question in the main window, which has to be in the window.
fn press(button: &'static str, cx: &mut VisualTestContext) {
    draw(cx);
    let bounds = cx.debug_bounds(button).expect("the button");
    let window = cx.update(|window, _| window.viewport_size());
    assert!(
        bounds.top() >= px(0.0) && bounds.bottom() <= window.height,
        "{button} is out of reach: {bounds:?} in {window:?}"
    );
    cx.simulate_click(bounds.center(), Modifiers::none());
    draw(cx);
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

/// The question is in the main window. A project in a window of its own can still be saved
/// and typed in meanwhile, so a yes counts only for what was unsaved when muxel asked.
fn asks_again_about_newer_text(quit: bool) {
    with_visual_app(|app, cx| {
        let note = open_a_note(&app, true, cx);
        let later = open_beside(note, "later.md", &app, cx);
        cx.update(|window, cx| {
            let display = cx.displays().into_iter().next().expect("a test display");
            app.update(cx, |app, cx| {
                let pid = app.workspace.active_project.unwrap();
                let uuid = display.uuid().unwrap();
                app.open_project_on_monitor(pid, display.id(), uuid, window, cx);
            });
        });
        cx.run_until_parked();
        let own = app.read_with(cx, |app, _| app.secondary_windows[0].handle);

        let other = pick_from_one(&app, cx);
        let yes = if quit {
            app.update(cx, |app, cx| app.request_quit(cx));
            "quit-confirm"
        } else {
            click_the_other_workspace(cx);
            "confirm-ok"
        };
        asks_about(note, &app, cx);

        own.update(cx, |_, window, cx| {
            app.update(cx, |app, cx| app.save_editor(note, window, cx));
        })
        .unwrap();
        type_in(own, later, "new, ", &app, cx);
        press(yes, cx);
        let row = "project: later.md";
        asks_to_drop(later, "new, saved", row, &app, cx);
        let saved = cx.debug_bounds("project: notes.md").is_none();
        assert!(saved, "it names a file that was saved");

        type_in(own, later, "newer, ", &app, cx);
        press(yes, cx);
        asks_to_drop(later, "new, newer, saved", row, &app, cx);

        press(yes, cx);
        app.read_with(cx, |app, _| {
            assert_eq!(app.confirm_quit, quit);
            assert_eq!(app.current_workspace == Some(other), !quit);
            assert_eq!(app.editors.is_empty(), !quit);
        });
    });
}

#[test]
fn a_yes_to_another_workspace_drops_no_text_newer_than_the_question() {
    asks_again_about_newer_text(false);
}

#[test]
fn a_yes_to_quit_drops_no_text_newer_than_the_question() {
    asks_again_about_newer_text(true);
}

/// However many files it names, in a window as small as a project's own can get.
#[test]
fn both_answers_about_another_workspace_can_be_clicked_in_a_small_window() {
    with_visual_app(|app, cx| {
        let note = open_a_note(&app, true, cx);
        let main = cx.update(|window, _| window.window_handle());
        for n in 0..20 {
            let file = open_beside(note, &format!("{n}.md"), &app, cx);
            type_in(main, file, "typed, ", &app, cx);
        }
        let other = pick_from_one(&app, cx);
        for (answer, goes) in [("confirm-cancel", false), ("confirm-ok", true)] {
            cx.simulate_resize(size(px(1400.0), px(800.0)));
            click_the_other_workspace(cx);
            cx.simulate_resize(size(px(480.0), px(320.0)));
            asks_about(note, &app, cx);
            press(answer, cx);
            app.read_with(cx, |app, _| {
                assert!(app.confirm.is_none(), "{answer} did nothing");
                assert_eq!(app.current_workspace == Some(other), goes);
                assert_eq!(app.editors.len(), if goes { 0 } else { 21 });
            });
        }
    });
}
