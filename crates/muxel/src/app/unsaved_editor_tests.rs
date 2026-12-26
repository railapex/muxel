//! What you typed in an editor stays when a pane is closed on another computer.

use super::{
    ConfirmAction, MuxelApp, SecondaryWindow, WorkspaceWindow, remote_editor_tests::with_app,
};
use gpui::{AppContext as _, EntityInputHandler, TestAppContext, WindowHandle};
use muxel_core::{
    Instance, PaneNode, Project, RemoteLayout, SplitDirection, add_tab, remove, split,
};
use std::path::PathBuf;
use uuid::Uuid;

/// A project whose layout is shared with another computer: `notes.md` in a pane beside
/// `main.rs`, which has `todo.md` as a second tab.
struct Shared {
    root: PathBuf,
    pid: Uuid,
    notes: Uuid,
    todo: Uuid,
}

impl Shared {
    fn open(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) -> Self {
        let root = muxel_store::data_dir().unwrap().join("project");
        std::fs::create_dir_all(root.join(".muxel")).unwrap();
        for name in ["main.rs", "notes.md", "todo.md"] {
            std::fs::write(root.join(name), "saved").unwrap();
        }
        window
            .update(cx, |app, window, cx| {
                app._status_timer = gpui::Task::ready(());
                app.use_tmux = true;
                let pid = app.workspace.add_project(Project::new("shared", &root));
                app.workspace.active_project = Some(pid);
                let panes = ["main.rs", "notes.md", "todo.md"]
                    .map(|name| Instance::editor(pid, Some(root.join(name))));
                let [main, notes, todo] = [0, 1, 2].map(|i| panes[i].id);
                let mut layout = Some(PaneNode::leaf(main));
                split(&mut layout, main, SplitDirection::Horizontal, notes);
                add_tab(&mut layout, main, todo);
                let project = app.workspace.project_mut(pid).unwrap();
                project.layout = layout;
                project.layout_updated_at = Some(1);
                let shared = Self {
                    root: root.clone(),
                    pid,
                    notes,
                    todo,
                };
                for pane in panes {
                    let iid = pane.id;
                    app.workspace.add_instance(pane);
                    app.spawn_project_pane(iid, window, cx);
                }
                // Both computers have this layout.
                app.remote_synced.insert(pid);
                let key = shared.layout(app).content_key();
                app.seed_adopted_layout(pid, key);
                shared
            })
            .unwrap()
    }

    /// The layout as this computer shares it.
    fn layout(&self, app: &MuxelApp) -> RemoteLayout {
        app.sync_capture(self.pid, 1).unwrap()
    }

    fn type_in(&self, cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, editor: Uuid) {
        window
            .update(cx, |app, window, cx| {
                let input = app.editors[&editor].read(cx).input_for_test();
                input.update(cx, |input, cx| {
                    input.replace_text_in_range(None, "typed, ", window, cx);
                });
            })
            .unwrap();
        cx.run_until_parked();
    }

    /// Another computer saves `layout` without the panes `closed`. Returns its content.
    fn save_elsewhere(&self, mut layout: RemoteLayout, closed: &[Uuid], revision: u64) -> String {
        for &iid in closed {
            assert!(remove(&mut layout.layout, iid));
            layout.instances.retain(|pane| pane.id != iid);
        }
        layout.updated_at = revision;
        std::fs::write(self.root.join(".muxel/workspace.json"), layout.to_json()).unwrap();
        layout.content_key()
    }

    /// Look at what the other computer saved, as muxel does every few seconds.
    fn look(&self, cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) {
        window
            .update(cx, |app, window, cx| app.fetch_remote_layouts(window, cx))
            .unwrap();
        cx.run_until_parked();
    }

    /// Quit muxel and start it again with what it saved.
    fn restart(&self, cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) {
        window
            .update(cx, |app, window, cx| {
                let id = Uuid::new_v4();
                app.current_workspace = Some(id);
                assert!(app.save_workspace_now());
                let saved = muxel_store::workspace_doc_path(id).unwrap();
                *app = MuxelApp::new(window, cx);
                app._status_timer = gpui::Task::ready(());
                app.use_tmux = true;
                let saved = muxel_store::load_workspace_from(&saved).unwrap();
                app.restore(saved, window, cx);
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn panes(&self, app: &MuxelApp) -> Vec<Uuid> {
        app.workspace.project(self.pid).unwrap().instances()
    }

    /// What `editor` holds, if it's open in the project.
    fn text(&self, app: &MuxelApp, editor: Uuid, cx: &gpui::App) -> Option<String> {
        app.workspace.instance(editor)?;
        let panes = self.panes(app);
        let view = app
            .editors
            .get(&editor)
            .filter(|_| panes.contains(&editor))?;
        Some(view.read(cx).text(cx))
    }
}

/// With unsaved text in it, `notes` is popped out there, then here, and docked there again.
/// Returns the layout that has it.
fn popped_out_here_and_docked_there(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
) -> (Shared, RemoteLayout) {
    let shared = Shared::open(cx, window);
    let notes = shared.notes;
    shared.type_in(cx, window, notes);
    let first = window.read_with(cx, |app, _| shared.layout(app)).unwrap();
    shared.save_elsewhere(first.clone(), &[notes], 2);
    shared.look(cx, window);
    window
        .update(cx, |app, window, cx| {
            app.pop_out_instance(notes, window, cx)
        })
        .unwrap();
    cx.run_until_parked();
    shared.save_elsewhere(first.clone(), &[], 3);
    shared.look(cx, window);
    window
        .read_with(cx, |app, _| {
            assert!(shared.panes(app).contains(&notes));
            assert!(app.popouts.contains_key(&notes));
        })
        .unwrap();
    (shared, first)
}

#[test]
fn unsaved_text_stays_when_its_pane_is_closed_on_another_computer() {
    with_app(|cx, window| {
        let shared = Shared::open(cx, window);
        let (pid, notes, todo) = (shared.pid, shared.notes, shared.todo);
        shared.type_in(cx, window, notes);
        let first = window.read_with(cx, |app, _| shared.layout(app)).unwrap();

        // Closed there, one after the other. Only the first has unsaved text.
        for (revision, closed) in [(2, &[notes][..]), (3, &[notes, todo][..])] {
            let theirs = shared.save_elsewhere(first.clone(), closed, revision);
            shared.look(cx, window);
            window
                .read_with(cx, |app, cx| {
                    let text = shared.text(app, notes, cx);
                    assert_eq!(text.as_deref(), Some("typed, saved"), "{revision}");
                    assert_eq!(shared.text(app, todo, cx).is_some(), revision == 2);
                    // It isn't sent back to where it was closed.
                    assert_eq!(shared.layout(app).content_key(), theirs);
                    assert!(!app.remote_push_due.contains_key(&pid));
                    let kept = |n: &&super::Notification| n.title == "Editor kept open";
                    assert_eq!(app.notifications.iter().filter(kept).count(), 1);
                })
                .unwrap();
        }

        // Back in the layout there, it's shared again, with its text.
        let theirs = shared.save_elsewhere(first, &[], 4);
        shared.look(cx, window);
        window
            .read_with(cx, |app, cx| {
                let text = shared.text(app, notes, cx);
                assert_eq!(text.as_deref(), Some("typed, saved"));
                assert_eq!(shared.layout(app).content_key(), theirs);
            })
            .unwrap();
    });
}

/// It was closed on the other computer, so a restart here doesn't open it there again.
#[test]
fn an_editor_that_stayed_is_only_open_here_after_a_restart_too() {
    with_app(|cx, window| {
        let shared = Shared::open(cx, window);
        let (pid, notes, todo) = (shared.pid, shared.notes, shared.todo);
        shared.type_in(cx, window, notes);
        let first = window.read_with(cx, |app, _| shared.layout(app)).unwrap();
        let mut theirs = shared.save_elsewhere(first.clone(), &[notes], 2);
        shared.look(cx, window);
        shared.restart(cx, window);
        for revision in [2, 3] {
            window
                .read_with(cx, |app, _| {
                    let panes = app.workspace.project(pid).unwrap().instances();
                    assert!(panes.contains(&notes), "{revision}");
                    assert_eq!(panes.contains(&todo), revision == 2);
                    assert_eq!(shared.layout(app).content_key(), theirs, "{revision}");
                    assert!(!app.remote_push_due.contains_key(&pid), "{revision}");
                })
                .unwrap();
            // Then another pane is closed there.
            theirs = shared.save_elsewhere(first.clone(), &[notes, todo], 3);
            shared.look(cx, window);
        }
    });
}

#[test]
fn unsaved_text_stays_when_its_project_connects_again() {
    with_app(|cx, window| {
        let shared = Shared::open(cx, window);
        let (pid, notes, todo) = (shared.pid, shared.notes, shared.todo);
        shared.type_in(cx, window, notes);
        shared.type_in(cx, window, todo);
        // Meanwhile one of the two was closed on another computer.
        let first = window.read_with(cx, |app, _| shared.layout(app)).unwrap();
        shared.save_elsewhere(first, &[notes], 2);
        window
            .update(cx, |app, window, cx| app.reconnect_project(pid, window, cx))
            .unwrap();
        cx.run_until_parked();
        window
            .read_with(cx, |app, cx| {
                for editor in [notes, todo] {
                    let text = shared.text(app, editor, cx);
                    assert_eq!(text.as_deref(), Some("typed, saved"));
                    let same = app.workspace.instances.iter().filter(|i| i.id == editor);
                    assert_eq!(same.count(), 1);
                }
            })
            .unwrap();
    });
}

#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn save_writes_what_was_typed_in_an_editors_own_window() {
    with_app(|cx, window| {
        let (shared, _) = popped_out_here_and_docked_there(cx, window);
        let notes = shared.notes;
        window
            .update(cx, |app, window, cx| {
                app.save_editor(notes, window, cx);
                let saved = std::fs::read_to_string(shared.root.join("notes.md")).unwrap();
                assert_eq!(saved, "typed, saved");
                app.request_close_instance(notes, cx);
            })
            .unwrap();
        cx.run_until_parked();
        window
            .read_with(cx, |app, _| {
                assert!(app.workspace.instance(notes).is_none());
                assert!(!app.popouts.contains_key(&notes));
                assert!(!shared.panes(app).contains(&notes));
            })
            .unwrap();
    });
}

#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn close_asks_about_unsaved_text_in_an_editors_own_window() {
    with_app(|cx, window| {
        let (shared, _) = popped_out_here_and_docked_there(cx, window);
        let notes = shared.notes;
        window
            .update(cx, |app, _, cx| {
                app.request_close_instance(notes, cx);
                let asked = app.confirm.as_ref().map(|confirm| &confirm.action);
                assert!(matches!(
                    asked,
                    Some(ConfirmAction::SaveEditorBeforeClose { iid, .. }) if *iid == notes
                ));
                assert!(app.popouts.contains_key(&notes));
            })
            .unwrap();
    });
}

#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "gpui_component::Root asks a test window for its NSView, which gpui's test platform can't give"
)]
fn an_editor_in_its_own_window_docks_where_the_layout_has_it() {
    with_app(|cx, window| {
        let (shared, first) = popped_out_here_and_docked_there(cx, window);
        let notes = shared.notes;
        // Closed there, it's still in its own window here.
        let theirs = shared.save_elsewhere(first.clone(), &[notes], 4);
        shared.look(cx, window);
        window
            .read_with(cx, |app, _| {
                assert!(!shared.panes(app).contains(&notes));
                assert!(app.workspace.instance(notes).is_some());
                assert_eq!(shared.layout(app).content_key(), theirs);
            })
            .unwrap();

        let theirs = shared.save_elsewhere(first, &[], 5);
        shared.look(cx, window);
        window
            .update(cx, |app, window, cx| {
                app.redock_popout(notes, cx);
                app.drain_editor_redocks(window, cx);
                let text = shared.text(app, notes, cx);
                assert_eq!(text.as_deref(), Some("typed, saved"));
                let panes = shared.panes(app);
                assert_eq!(panes.iter().filter(|pane| **pane == notes).count(), 1);
                assert_eq!(shared.layout(app).content_key(), theirs);
            })
            .unwrap();
    });
}

/// The main window is minimized, so the editors of a project window you closed are still on
/// their way to it.
#[test]
fn unsaved_text_stays_while_it_moves_to_the_main_window() {
    with_app(|cx, window| {
        let shared = Shared::open(cx, window);
        let (pid, notes) = (shared.pid, shared.notes);
        shared.type_in(cx, window, notes);
        let first = window.read_with(cx, |app, _| shared.layout(app)).unwrap();
        window
            .update(cx, |app, window, cx| {
                let (this, display) = (cx.weak_entity(), Uuid::new_v4());
                let view = cx.new(|cx| WorkspaceWindow::new(this, pid, display, window, cx));
                let handle = window.window_handle();
                app.secondary_windows.push(SecondaryWindow {
                    pid,
                    display_uuid: display,
                    handle,
                    window_id: handle.window_id(),
                    focus_handle: view.read(cx).focus_handle.clone(),
                    view,
                    active: false,
                });
                app.handle_secondary_closed(handle.window_id(), cx);
            })
            .unwrap();
        cx.run_until_parked();
        shared.save_elsewhere(first, &[notes], 2);
        shared.look(cx, window);
        window
            .update(cx, |app, window, cx| {
                app.drain_editor_redocks(window, cx);
                let text = shared.text(app, notes, cx);
                assert_eq!(text.as_deref(), Some("typed, saved"));
            })
            .unwrap();
    });
}
