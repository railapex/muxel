//! A pane closed in its own window can come back for a while. Nothing shows up on another
//! computer before it does.

use super::{MuxelApp, recoverable_close::CLOSE_GRACE, remote_editor_tests::with_app};
use gpui::{App, AppContext as _, TestAppContext, WindowHandle};
use muxel_core::{
    Instance, PaneNode, Project, RemoteLayout, SplitDirection, remove, split, split_beside,
};
use muxel_terminal::{CommandSpec, TerminalLaunch, TerminalSession, TerminalView};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Four panes side by side, in a project whose layout is shared with another computer.
/// The second runs a program and is in its own window.
struct Row {
    root: PathBuf,
    pid: Uuid,
    panes: [Uuid; 4],
    program: Arc<TerminalSession>,
}

impl Drop for Row {
    fn drop(&mut self) {
        self.program.kill();
    }
}

impl Row {
    fn open(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) -> Self {
        let root = muxel_store::data_dir().unwrap().join("project");
        std::fs::create_dir_all(root.join(".muxel")).unwrap();
        // It waits for input.
        let waits = if cfg!(windows) {
            let args = ["/d", "/q", "/c", "more"].map(String::from);
            CommandSpec::program("cmd.exe", args.to_vec())
        } else {
            CommandSpec::program("cat", Vec::new())
        };
        window
            .update(cx, |app, window, cx| {
                app._status_timer = gpui::Task::ready(());
                app.use_tmux = true;
                // No test here may ask a real tmux.
                app.tmux_available = false;
                app.settings.confirm_close_terminal = false;
                let pid = app.workspace.add_project(Project::new("shared", &root));
                app.workspace.active_project = Some(pid);
                let panes = [(); 4].map(|()| {
                    let mut pane = Instance::shell(pid);
                    pane.literal_argv = true;
                    let iid = pane.id;
                    app.workspace.add_instance(pane);
                    iid
                });
                let mut layout = Some(PaneNode::leaf(panes[0]));
                for beside in panes.windows(2) {
                    split(
                        &mut layout,
                        beside[0],
                        SplitDirection::Horizontal,
                        beside[1],
                    );
                }
                app.workspace.project_mut(pid).unwrap().layout = layout;
                app.remote_synced.insert(pid);
                for docked in [0, 2, 3] {
                    let none = "it has no program in this test".into();
                    app.failed_launches.insert(panes[docked], none);
                }
                let popped_out = panes[1];
                let launch = TerminalLaunch::spawn(waits, (80, 24)).expect("spawn the fixture");
                let view =
                    cx.new(|cx| TerminalView::new(launch, popped_out, Instant::now(), window, cx));
                let program = view.read(cx).session().clone();
                app.terminals.insert(popped_out, view);
                app.pop_out_instance(popped_out, window, cx);
                assert!(app.popouts.contains_key(&popped_out));
                Self {
                    root: root.clone(),
                    pid,
                    panes,
                    program,
                }
            })
            .unwrap()
    }

    fn layout_file(&self) -> PathBuf {
        self.root.join(".muxel/workspace.json")
    }

    /// Save the layout for the other computer, as muxel does after a change. Returns what
    /// is there to read.
    fn share(&self, cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) -> String {
        window
            .update(cx, |app, window, cx| {
                app.push_remote_layout_now(self.pid, window, cx);
            })
            .unwrap();
        cx.run_until_parked();
        std::fs::read_to_string(self.layout_file()).unwrap()
    }

    /// The layout in `json`, as the other computer reads it.
    fn read(&self, json: &str) -> RemoteLayout {
        RemoteLayout::parse(json, &self.root.display().to_string()).unwrap()
    }

    /// The other computer changes the shared layout.
    fn changes_there(&self, change: impl FnOnce(&mut RemoteLayout)) {
        let mut layout = self.read(&std::fs::read_to_string(self.layout_file()).unwrap());
        change(&mut layout);
        layout.updated_at = u64::from(u32::MAX);
        std::fs::write(self.layout_file(), layout.to_json()).unwrap();
    }

    /// Look at what the other computer saved, as muxel does every few seconds.
    fn look(&self, cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) {
        window
            .update(cx, |app, window, cx| app.fetch_remote_layouts(window, cx))
            .unwrap();
        cx.run_until_parked();
    }

    /// Close the window of the pane that has its own.
    fn close_window(&self, cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) {
        window
            .update(cx, |app, _, cx| {
                // What the window's own close button does.
                app.request_close_instance(self.panes[1], cx);
            })
            .unwrap();
        cx.run_until_parked();
        window
            .read_with(cx, |app, _| {
                assert!(app.is_closing(self.panes[1]));
                assert!(app.popouts.is_empty());
            })
            .unwrap();
    }

    fn undo(&self, cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) {
        window
            .update(cx, |app, window, cx| {
                let close = app.close_groups.last().expect("it can be undone").id;
                app.undo_close(close, window, cx);
                assert!(self.goes_on(app, cx), "it's another program now");
            })
            .unwrap();
    }

    /// The time to undo is up. muxel looks at the shared layout first.
    fn time_is_up(&self, cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) {
        for look_first in [true, false] {
            window
                .update(cx, |app, _, cx| {
                    let later = Instant::now() + CLOSE_GRACE + Duration::from_secs(1);
                    app.expire_closes(later, cx);
                })
                .unwrap();
            if look_first {
                self.look(cx, window);
            }
        }
    }

    /// Whether the program from the start still runs in its pane.
    fn goes_on(&self, app: &MuxelApp, cx: &App) -> bool {
        app.terminal_view(self.panes[1]).is_some_and(|view| {
            let view = view.read(cx);
            !view.exited() && Arc::ptr_eq(view.session(), &self.program)
        })
    }

    fn docked(&self, app: &MuxelApp) -> Vec<Uuid> {
        app.workspace.project(self.pid).unwrap().instances()
    }
}

/// The other computer would start a program for it, and lose that again when the time is up.
#[test]
fn a_pane_closed_in_its_own_window_is_shared_only_after_undo() {
    for undone in [true, false] {
        with_app(|cx, window| {
            let row = Row::open(cx, window);
            let shared = row.share(cx, window);
            let there = row.read(&shared).layout.unwrap().collect_instances();
            assert_eq!(there, [row.panes[0], row.panes[2], row.panes[3]]);

            row.close_window(cx, window);
            assert_eq!(row.share(cx, window), shared, "it can still be undone");
            window
                .read_with(cx, |app, _| {
                    // If muxel ends before the countdown does, this is what it starts with.
                    let saved = app.workspace_with_closes_restored();
                    let saved = saved.project(row.pid).unwrap().instances();
                    assert_eq!(saved, row.panes);
                })
                .unwrap();

            if undone {
                row.undo(cx, window);
                let shared = row.share(cx, window);
                let there = row.read(&shared).layout.unwrap().collect_instances();
                assert_eq!(there, row.panes);
            } else {
                row.time_is_up(cx, window);
                window
                    .read_with(cx, |app, _| {
                        assert!(app.workspace.instance(row.panes[1]).is_none());
                    })
                    .unwrap();
                assert_eq!(row.share(cx, window), shared);
            }
        });
    }
}

/// Closed together with a docked pane. The one it was next to may be gone by then.
#[test]
fn undo_still_works_after_a_layout_from_another_computer() {
    for gone in [0, 2] {
        with_app(|cx, window| {
            let row = Row::open(cx, window);
            row.share(cx, window);
            window
                .update(cx, |app, _, cx| {
                    let both = vec![(row.panes[1], true), (row.panes[3], true)];
                    app.hold_closes(both, None, cx).unwrap();
                })
                .unwrap();
            cx.run_until_parked();
            row.changes_there(|layout| {
                assert!(remove(&mut layout.layout, row.panes[gone]));
                layout.instances.retain(|pane| pane.id != row.panes[gone]);
            });
            row.look(cx, window);
            window
                .read_with(cx, |app, _| {
                    assert!(app.workspace.instance(row.panes[gone]).is_none());
                })
                .unwrap();

            row.undo(cx, window);
            let mut back = window.read_with(cx, |app, _| row.docked(app)).unwrap();
            let mut panes = row.panes.to_vec();
            panes.remove(gone);
            back.sort_unstable();
            panes.sort_unstable();
            assert_eq!(back, panes, "{gone}");
        });
    }
}

/// Another computer can still have it docked, or dock it while it's closing. Its layout
/// comes in by itself, or with **Reconnect**, which takes all of it.
#[test]
fn a_pane_docked_on_another_computer_comes_back_once() {
    for (while_closing, reconnects) in [(false, false), (true, false), (true, true)] {
        with_app(|cx, window| {
            let row = Row::open(cx, window);
            row.share(cx, window);
            let dock = |layout: &mut Option<PaneNode>| {
                let beside = SplitDirection::Horizontal;
                assert!(split_beside(
                    layout,
                    row.panes[0],
                    beside,
                    row.panes[1],
                    false
                ));
            };
            if while_closing {
                let pane = window
                    .read_with(cx, |app, _| app.workspace.instance(row.panes[1]).cloned())
                    .unwrap();
                row.close_window(cx, window);
                row.changes_there(|layout| {
                    dock(&mut layout.layout);
                    layout.instances.extend(pane);
                });
                if reconnects {
                    window
                        .update(cx, |app, window, cx| {
                            app.reconnect_project(row.pid, window, cx);
                        })
                        .unwrap();
                    cx.run_until_parked();
                } else {
                    row.look(cx, window);
                }
            } else {
                window
                    .update(cx, |app, _, _| {
                        dock(&mut app.workspace.project_mut(row.pid).unwrap().layout);
                    })
                    .unwrap();
                row.close_window(cx, window);
            }
            window
                .read_with(cx, |app, _| {
                    assert!(app.is_closing(row.panes[1]));
                    let shared = app.sync_capture(row.pid, 1).unwrap().layout.unwrap();
                    assert_eq!(shared.collect_instances(), row.panes, "{while_closing}");
                })
                .unwrap();

            row.undo(cx, window);
            window
                .read_with(cx, |app, _| {
                    assert_eq!(row.docked(app), row.panes, "{while_closing}");
                    let listed = app.workspace.instances.iter().map(|pane| pane.id);
                    let listed = listed.filter(|pane| *pane == row.panes[1]).count();
                    assert_eq!(listed, 1, "{reconnects}");
                })
                .unwrap();
        });
    }
}
