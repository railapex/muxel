//! Follow one session through the desktop and socket paths. Drain background
//! reads between actions, just as a person waiting for each question would.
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

#[test]
fn close_opened_checks_disk_again_after_the_terminal_question() {
    with_opened(false, |d, _, owner, [file, diff, page], path| {
        d.act(|app, _, cx| app.request_close_instance(owner, cx));
        d.act(|app, window, cx| {
            assert!(matches!(
                app.confirm.as_ref().map(|c| &c.action),
                Some(ConfirmAction::CloseBatch(_))
            ));
            std::fs::write(&path, "other").unwrap();
            app.run_confirm(window, cx);
        });
        d.act(|app, _, cx| {
            assert!(app.is_closing(owner));
            assert_eq!(app.editors[&file].read(cx).text(cx), "saved");
            assert!(
                app.workspace.instance(diff).is_none() && app.workspace.instance(page).is_none()
            );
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
fn close_opened_reports_the_web_panel_and_leaves_its_drafts_alone() {
    with_opened(false, |d, _, owner, resources, _| {
        let _browser = d.act(|app, _, _| app.web.connect_for_test());
        let reply = d.close(&[owner], false);
        assert_eq!(
            reply["result"]["opened_kept"], "web_panel_connected",
            "{reply}"
        );
        assert_eq!(reply["result"]["panes"].as_array().unwrap().len(), 1);
        d.act(|app, _, _| {
            assert!(app.is_closing(owner));
            assert!(
                resources
                    .iter()
                    .all(|&id| app.workspace.instance(id).is_some() && !app.is_closing(id))
            );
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
