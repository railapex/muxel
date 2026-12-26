//! What you typed in an editor stays when a pane is closed on another computer.

use super::{MuxelApp, remote_editor_tests::with_app};
use gpui::{EntityInputHandler, TestAppContext, WindowHandle};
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

    /// What `editor` holds, if it's open in the project.
    fn text(&self, app: &MuxelApp, editor: Uuid, cx: &gpui::App) -> Option<String> {
        app.workspace.instance(editor)?;
        let panes = app.workspace.project(self.pid)?.instances();
        let view = app
            .editors
            .get(&editor)
            .filter(|_| panes.contains(&editor))?;
        Some(view.read(cx).text(cx))
    }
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
