//! Follow one session through the desktop and socket paths.
use super::*;
use gpui::EntityInputHandler;
use serde_json::{Value, json};

struct Desktop<'a> {
    cx: &'a mut TestAppContext,
    main: WindowHandle<MuxelApp>,
}

impl Desktop<'_> {
    fn act<T>(
        &mut self,
        f: impl FnOnce(&mut MuxelApp, &mut Window, &mut Context<MuxelApp>) -> T,
    ) -> T {
        let result = self.main.update(self.cx, f).unwrap();
        self.cx.run_until_parked();
        result
    }

    fn close(&mut self, ids: &[Uuid], keep: bool) -> Value {
        ask(
            self.cx,
            self.main,
            19,
            json!({"cmd":"close","agents":ids,"force":true,"keep_opened":keep}),
        )
    }
}

fn with_opened(
    in_worktree: bool,
    test: impl FnOnce(&mut Desktop<'_>, Uuid, Uuid, [Uuid; 3], PathBuf),
) {
    with_app(|cx, main| {
        let pid = project(cx, main);
        let (owner, _, _child) = terminal(cx, main, pid);
        let dir = if in_worktree {
            clean_worktree(cx, main, pid, owner).1
        } else {
            main.read_with(cx, |app, _| {
                app.workspace.project(pid).unwrap().root_path.clone()
            })
            .unwrap()
        };
        let path = dir.join("notes.txt");
        std::fs::write(&path, "saved").unwrap();
        let mut desktop = Desktop { cx, main };
        let resources = desktop.act(|app, window, cx| {
            app._status_timer = gpui::Task::ready(());
            app.settings.browser_enabled = true;
            let resources = [
                Instance::editor(pid, Some(path.clone())),
                Instance::diff(pid, dir),
                Instance::browser(pid, "https://example.test/".into()),
            ]
            .map(|mut pane| {
                pane.record_opener(Some(owner), 1);
                let id = pane.id;
                app.workspace.add_instance(pane);
                assert!(add_tab(
                    &mut app.workspace.project_mut(pid).unwrap().layout,
                    owner,
                    id
                ));
                app.spawn_project_pane(id, window, cx);
                id
            });
            app.focus_instance(owner, window, cx);
            resources
        });
        test(&mut desktop, pid, owner, resources, path);
    });
}

#[test]
fn close_opened_undo_reopens_tabs_by_address_without_taking_the_keyboard() {
    with_opened(false, |d, pid, owner, [file, diff, page], path| {
        let (child, _, process) = terminal(d.cx, d.main, pid);
        let address = "https://example.test/redirect";
        d.act(|app, window, cx| {
            app.workspace
                .instance_mut(child)
                .unwrap()
                .record_opener(Some(owner), 2);
            app.browsers[&page].update(cx, |v, _| v.commit_for_test(address));
            app.pop_out_instance(file, window, cx);
        });
        d.act(|app, window, cx| {
            assert!(app.popouts.contains_key(&file));
            window.activate_window();
            app.focus_instance(owner, window, cx);
        });
        let reply = d.close(&[owner], false);
        let result = &reply["result"];
        assert!(result["undo_until"].is_number(), "{reply}");
        let rows = result["panes"].as_array().unwrap();
        assert_eq!(rows.len(), 4);
        d.act(|app, window, cx| {
            assert!(app.is_closing(owner) && !app.is_closing(child) && !process.exited());
            for id in [file, diff, page] {
                let row = rows.iter().find(|r| r["uuid"] == json!(id)).unwrap();
                assert_eq!(row["opened_by"], json!(owner));
                assert!(app.workspace.instance(id).is_none() && !app.is_closing(id));
            }
            std::fs::write(&path, "written after close").unwrap();
            app.undo_latest_close(window, cx);
        });
        d.act(|app, _, cx| {
            assert!(app.popouts.is_empty());
            assert_eq!(app.active_instance, Some(owner));
            let reopened = app.find_open_editor(pid, &path, cx).unwrap();
            assert_eq!(
                app.editors[&reopened].read(cx).text(cx),
                "written after close"
            );
            assert!(
                app.editors
                    .values()
                    .any(|ed| ed.read(cx).diff_dir().is_some())
            );
            assert!(
                app.workspace.instances.iter().any(
                    |p| p.browser_url.as_deref() == Some(address) && p.opened_by == Some(owner)
                )
            );
            let layout = app.workspace.project(pid).unwrap().layout.as_ref().unwrap();
            assert!(layout.tab_group(owner).unwrap().contains(&reopened));
        });
    });
}

#[test]
fn close_opened_undo_reopens_a_local_screenshot_but_leaves_a_notice_alone() {
    with_opened(false, |d, pid, owner, _, path| {
        let [shot, warned, drawing] = ["shot.png", "warned.png", "drawing.svg"].map(|name| {
            let path = git_fixture_path(path.with_file_name(name));
            if name.ends_with("svg") {
                std::fs::write(&path, "<svg xmlns='http://www.w3.org/2000/svg'/>").unwrap();
            } else {
                image::RgbaImage::new(1, 1).save(&path).unwrap();
            }
            let link = muxel_terminal::OpenLinkBackground {
                pane: owner,
                url: muxel_terminal::file_uri(&path),
            };
            d.act(|app, window, cx| {
                app.on_open_link_background(&link, window, cx);
                let path = path.canonicalize().unwrap();
                app.find_open_editor(pid, &path, cx).unwrap()
            })
        });
        let original = d.act(|app, _, cx| {
            app.editors[&warned].update(cx, |ed, cx| {
                ed.set_external_change(crate::editor::ExternalChange::Deleted, cx);
            });
            app.editors[&shot].read(cx).path().unwrap().to_owned()
        });
        assert_eq!(d.close(&[owner], false)["result"]["closed"], true);
        d.act(|app, window, cx| {
            assert!(app.workspace.instance(shot).is_none());
            assert!(app.editors.contains_key(&warned));
            assert!(
                app.editors.contains_key(&drawing),
                "its text may be the last copy"
            );
            app.undo_latest_close(window, cx);
        });
        d.act(|app, _, cx| {
            let reopened = app.find_open_editor(pid, &original, cx).unwrap();
            let picture = app.editors[&reopened].read(cx);
            assert!(picture.is_image() && picture.show_rendered());
            assert_eq!(
                app.workspace.instance(reopened).unwrap().opened_by,
                Some(owner)
            );
            assert_eq!(app.active_instance, Some(owner));
        });
    });
}

#[test]
fn close_opened_ctl_refuses_composing_text_even_forced_and_can_leave_it_open() {
    with_opened(false, |d, pid, owner, resources, _| {
        let (other, _, _process) = terminal(d.cx, d.main, pid);
        let file = resources[0];
        d.act(|app, window, cx| {
            let input = app.editors[&file].read(cx).input_for_test();
            input.update(cx, |input, cx| {
                input.replace_and_mark_text_in_range(None, "あ", None, window, cx)
            });
        });
        let reply = d.close(&[other, owner], false);
        let reason = &reply["refused"][0];
        assert_eq!(reason["reason"], "unsaved_text", "{reply}");
        assert_eq!(reason["uuid"], json!(file));
        assert!(reason["error"].as_str().unwrap().contains("notes.txt"));
        let named = d.close(&[owner, file], false);
        assert_eq!(named["refused"].as_array().unwrap().len(), 1);
        d.act(|app, _, _| assert!(app.close_groups.is_empty()));
        for legacy in [false, true] {
            let reply = if legacy {
                ask(
                    d.cx,
                    d.main,
                    9,
                    json!({"cmd":"close","agents":[other,owner],"force":true}),
                )
            } else {
                d.close(&[other, owner], true)
            };
            assert_eq!(reply["result"]["closed"], true, "{reply}");
            d.act(|app, window, cx| {
                assert!(app.is_closing(owner) && app.is_closing(other));
                assert!(
                    resources
                        .iter()
                        .all(|&id| app.workspace.instance(id).is_some() && !app.is_closing(id))
                );
                app.undo_latest_close(window, cx);
            });
        }
    });
}

#[test]
fn close_opened_leaves_the_page_with_the_keyboard_and_another_projects_file() {
    with_opened(false, |d, pid, owner, [file, diff, page], _| {
        let other = project(d.cx, d.main);
        let (source, _, _process) = terminal(d.cx, d.main, other);
        d.act(|app, window, cx| {
            assert!(app.record_reopen(file, muxel_core::placement::ResourceOrigin::Pane(source)));
            app.workspace.active_project = Some(pid);
            window.activate_window();
            app.focus_instance(page, window, cx);
        });
        let reply = d.close(&[owner], false);
        assert_eq!(reply["result"]["closed"], true, "{reply}");
        d.act(|app, _, _| {
            assert!(app.workspace.instance(diff).is_none());
            assert!(app.editors.contains_key(&file) && app.browsers.contains_key(&page));
        });
    });
}

fn saved_tab(
    app: &mut MuxelApp,
    pid: Uuid,
    owner: Uuid,
    path: PathBuf,
    window: &mut Window,
    cx: &mut Context<MuxelApp>,
) -> Uuid {
    std::fs::write(&path, "saved").unwrap();
    let mut file = Instance::editor(pid, Some(path));
    file.record_opener(Some(owner), 1);
    let id = file.id;
    app.workspace.add_instance(file);
    assert!(add_tab(
        &mut app.workspace.project_mut(pid).unwrap().layout,
        owner,
        id
    ));
    app.spawn_project_pane(id, window, cx);
    id
}

#[test]
fn close_opened_keeps_a_notice_and_a_deleted_files_last_copy() {
    with_opened(false, |d, pid, owner, [file, _, _], path| {
        d.act(|app, window, cx| {
            let missing = saved_tab(app, pid, owner, path.with_file_name("gone"), window, cx);
            let clean = saved_tab(app, pid, owner, path.with_file_name("clean"), window, cx);
            app.focus_instance(owner, window, cx);
            app.settings.confirm_close_terminal = false;
            app.editors[&file].update(cx, |ed, cx| {
                ed.set_unreadable(
                    crate::editor::Unreadable::Failed("denied".into()),
                    window,
                    cx,
                );
                assert!(ed.disk_stamp().is_some() && !ed.is_dirty(cx));
            });
            std::fs::remove_file(path.with_file_name("gone")).unwrap();
            app.editors[&missing].update(cx, |ed, cx| {
                ed.apply_disk_change(crate::editor::DiskChange::Deleted, window, cx);
                ed.keep_mine(cx);
            });
            app.request_close_instance(owner, cx);
            assert!(app.is_closing(owner));
            assert!(app.workspace.instance(clean).is_none());
            for id in [file, missing] {
                assert_eq!(app.editors[&id].read(cx).text(cx), "saved");
            }
        });
    });
}

#[test]
fn close_opened_keeps_only_the_editor_that_sent_text_even_after_disconnect() {
    use muxel_web::{Ask, Browser, FromBrowser, Teller, Told, reply};
    with_opened(false, |d, pid, owner, [file, _, _], path| {
        let id = Uuid::new_v4();
        let (answer, mut told) = reply();
        let (teller, _reader) = Teller::pair();
        let other = d.act(|app, window, cx| {
            let other = saved_tab(app, pid, owner, path.with_file_name("other"), window, cx);
            app.focus_instance(owner, window, cx);
            let client = Browser {
                id,
                name: "test".into(),
                address: None,
            };
            app.hear_browser(FromBrowser::Joined(client, teller), cx);
            app.hear_browser(
                FromBrowser::Ask {
                    browser: Some(id),
                    ask: Ask::Open { pane: file },
                    answer,
                },
                cx,
            );
            other
        });
        let Told::Open(open) = told.try_recv().unwrap().unwrap() else {
            panic!("no editor")
        };
        assert_eq!(open.text.as_deref(), Some("saved"));
        d.act(|app, _, cx| app.hear_browser(FromBrowser::Left(id), cx));
        let result = d.close(&[owner], false);
        assert_eq!(result["result"]["closed"], true, "{result}");
        d.act(|app, _, _| {
            assert!(app.editors.contains_key(&file));
            assert!(app.workspace.instance(other).is_none());
        });
    });
}

#[test]
fn close_opened_ten_files_and_their_session_save_the_workspace_once() {
    with_opened(false, |d, pid, owner, [named, _, _], path| {
        d.act(|app, window, cx| {
            let mut files = vec![named];
            for i in 1..10 {
                files.push(saved_tab(
                    app,
                    pid,
                    owner,
                    path.with_file_name(format!("file-{i}")),
                    window,
                    cx,
                ));
            }
            app.focus_instance(owner, window, cx);
            app.settings.confirm_close_terminal = false;
            let before = app.workspace_writes;
            app.request_recoverable_close(vec![owner, named], cx);
            assert_eq!(app.workspace_writes - before, 1);
            assert!(app.is_closing(owner));
            assert!(files.iter().all(|&id| app.workspace.instance(id).is_none()));
        });
    });
}

#[test]
fn close_opened_undo_uses_a_surviving_sibling_after_two_neighbors_leave() {
    with_opened(false, |d, pid, owner, [file, diff, page], path| {
        let [named, first, last] = d.act(|app, window, cx| {
            let neighbors = std::array::from_fn(|_| {
                let p = Instance::editor(pid, None);
                let id = p.id;
                app.workspace.add_instance(p);
                id
            });
            let [x, y, z] = neighbors;
            let layout = &mut app.workspace.project_mut(pid).unwrap().layout;
            *layout = Some(PaneNode::leaf(owner));
            assert!(add_tab(layout, owner, diff) && add_tab(layout, owner, page));
            assert!(muxel_core::split(
                layout,
                owner,
                SplitDirection::Horizontal,
                x
            ));
            for other in [y, z, file] {
                assert!(add_tab(layout, x, other));
            }
            for id in neighbors {
                app.spawn_project_pane(id, window, cx);
            }
            app.focus_instance(owner, window, cx);
            neighbors
        });
        let reply = d.close(&[owner, named], false);
        assert_eq!(reply["result"]["closed"], true, "{reply}");
        d.act(|app, window, cx| {
            assert!(
                app.workspace.instance(named).is_none() && app.workspace.instance(file).is_none()
            );
            app.close_instance(first, cx);
            app.undo_latest_close(window, cx);
        });
        d.act(|app, _, cx| {
            let opened = app.find_open_editor(pid, &path, cx).unwrap();
            let layout = app.workspace.project(pid).unwrap().layout.as_ref().unwrap();
            assert!(layout.tab_group(last).unwrap().contains(&opened));
            assert!(!layout.tab_group(owner).unwrap().contains(&opened));
        });
    });
}

#[test]
fn close_opened_keeps_an_ignored_worktree_file_opened_by_a_terminal_link() {
    with_app(|cx, main| {
        let pid = project(cx, main);
        let (owner, _, _child) = terminal(cx, main, pid);
        let (_, dir) = clean_worktree(cx, main, pid, owner);
        let mut d = Desktop { cx, main };
        let (file, outside) = d.act(|app, window, cx| {
            app._status_timer = gpui::Task::ready(());
            app.settings.confirm_close_terminal = false;
            let root = app.workspace.project(pid).unwrap().root_path.clone();
            std::fs::write(root.join(".git/info/exclude"), "notes.txt\nvisited.txt\n").unwrap();
            let path = dir.join("notes.txt");
            std::fs::write(&path, "the only copy").unwrap();
            git_fixture(&dir, &["check-ignore", "notes.txt"]);
            assert!(git_fixture(&dir, &["status", "--porcelain"]).is_empty());

            // The link opens a verbatim drive path. Git's worktree root is ordinary.
            let link = muxel_terminal::OpenLink {
                pane: owner,
                url: muxel_terminal::file_uri(&path),
            };
            app.on_open_link(&link, window, cx);
            let file = *app.editors.keys().next().unwrap();
            assert_eq!(app.workspace.instance(file).unwrap().opened_by, Some(owner));
            let outside = saved_tab(app, pid, owner, root.join("outside.txt"), window, cx);
            (file, outside)
        });
        // The worktree can go after this session has, so who opened the file doesn't count.
        let (visitor, _, _process) = terminal(d.cx, d.main, pid);
        let visited = dir.join("visited.txt");
        let visited = d.act(|app, window, cx| {
            let id = saved_tab(app, pid, visitor, visited, window, cx);
            app.focus_instance(owner, window, cx);
            id
        });
        assert_eq!(d.close(&[visitor], false)["result"]["closed"], true);
        d.act(|app, _, _| assert!(app.editors.contains_key(&visited)));
        d.act(|app, window, cx| app.focus_instance(owner, window, cx));
        d.act(|app, _, cx| {
            app.request_close_instance(owner, cx);
            assert!(app.is_closing(owner));
            assert!(app.workspace.instance(outside).is_none());
            assert_eq!(app.editors[&file].read(cx).text(cx), "the only copy");
        });
    });
}

#[test]
fn close_opened_keeps_a_worktree_buffer_after_discard() {
    with_opened(true, |d, _, owner, [file, diff, _], _| {
        d.act(|app, _, cx| app.request_close_instance(owner, cx));
        d.act(|app, _, cx| app.dispose_worktree_discard(cx));
        d.act(|app, window, cx| app.run_confirm(window, cx));
        d.act(|app, _, cx| {
            assert!(app.is_closing(owner));
            assert_eq!(app.editors[&file].read(cx).text(cx), "saved");
            assert!(app.workspace.instance(diff).is_none());
        });
    });
}

#[test]
fn close_opened_left_keeps_the_right_tabs_only_for_that_request() {
    with_opened(false, |d, pid, owner, resources, _| {
        d.act(|app, window, cx| app.close_tabs_side(resources[0], false, window, cx));
        d.act(|app, window, cx| app.run_confirm(window, cx));
        d.act(|app, window, cx| {
            assert!(app.is_closing(owner));
            assert_eq!(app.workspace.project(pid).unwrap().instances(), resources);
            app.undo_latest_close(window, cx);
            app.settings.confirm_close_terminal = false;
            app.request_close_instance(owner, cx);
        });
        d.act(|app, _, _| {
            assert!(app.is_closing(owner));
            assert!(
                resources
                    .iter()
                    .all(|&id| app.workspace.instance(id).is_none())
            );
        });
    });
}

#[test]
fn close_opened_undo_reports_a_missing_file_and_continues() {
    with_opened(false, |d, pid, owner, [file, _, _], path| {
        d.act(|app, _, cx| {
            app.settings.confirm_close_terminal = false;
            app.request_close_instance(owner, cx);
        });
        d.act(|app, window, cx| {
            assert!(app.workspace.instance(file).is_none());
            std::fs::remove_file(&path).unwrap();
            app.undo_latest_close(window, cx);
        });
        d.act(|app, _, cx| {
            assert!(app.find_open_editor(pid, &path, cx).is_none());
            assert!(
                app.dev_log
                    .iter()
                    .any(|e| e.kind == NotifKind::Error && e.detail == path.display().to_string())
            );
            assert!(
                app.workspace
                    .instances
                    .iter()
                    .any(|p| p.browser_url.is_some())
            );
        });
    });
}
