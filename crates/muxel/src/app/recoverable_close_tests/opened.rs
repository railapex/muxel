//! Drive the same close through the window and the ctl socket.
use super::*;
use gpui::EntityInputHandler;
use serde_json::json;

fn opened(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    pid: Uuid,
    owner: Uuid,
) -> [Uuid; 3] {
    window
        .update(cx, |app, window, cx| {
            let root = app.workspace.project(pid).unwrap().root_path.clone();
            let path = root.join(format!("notes-{owner}.txt"));
            std::fs::write(&path, "saved").unwrap();
            [
                Instance::editor(pid, Some(path)),
                Instance::diff(pid, root),
                Instance::browser(pid, format!("https://example.test/{owner}")),
            ]
            .map(|mut pane| {
                pane.record_opener(Some(owner), 1);
                let iid = pane.id;
                app.workspace.add_instance(pane);
                assert!(add_tab(
                    &mut app.workspace.project_mut(pid).unwrap().layout,
                    owner,
                    iid
                ));
                app.spawn_project_pane(iid, window, cx);
                iid
            })
        })
        .unwrap()
}

#[test]
fn close_opened_ctl_holds_every_resource_once_and_never_a_child_terminal() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (owner, _, _first) = terminal(cx, window, pid);
        let (child, _, second) = terminal(cx, window, pid);
        let [file, diff, page] = opened(cx, window, pid, owner);
        let address = "https://example.test/redirect";
        window
            .update(cx, |app, window, cx| {
                app.workspace
                    .instance_mut(child)
                    .unwrap()
                    .record_opener(Some(owner), 2);
                app.browsers[&page].update(cx, |v, _| v.commit_for_test(address));
                app.pop_out_instance(file, window, cx);
                window.activate_window();
                app.focus_instance(owner, window, cx);
            })
            .unwrap();
        cx.run_until_parked();
        let before = window
            .read_with(cx, |app, _| {
                assert!(app.popouts.contains_key(&file));
                app.workspace.project(pid).unwrap().instances()
            })
            .unwrap();
        let reply = ask(
            cx,
            window,
            19,
            json!({"cmd":"close","agents":[owner,page],"force":true,"keep_opened":false}),
        );
        let result = &reply["result"];
        assert_eq!(result["closed"], true, "{reply}");
        let panes = result["panes"].as_array().unwrap();
        assert_eq!(panes.len(), 4);
        assert!(result["undo_until"].is_number());
        for id in [file, diff, page] {
            let pane = panes.iter().find(|p| p["uuid"] == json!(id)).unwrap();
            assert_eq!(pane["opened_by"], json!(owner));
            assert_eq!(pane["undo_until"], result["undo_until"]);
        }
        window
            .update(cx, |app, window, cx| {
                assert_eq!(app.close_groups.len(), 1);
                assert_eq!(app.workspace.project(pid).unwrap().instances(), [child]);
                assert!(!app.is_closing(child) && !second.exited());
                assert!(app.popouts.is_empty());
                let path = app
                    .workspace
                    .instance(file)
                    .unwrap()
                    .editor_path
                    .clone()
                    .unwrap();
                app.rename_file_on_disk(&path, "renamed.txt", cx);
                app.undo_latest_close(window, cx);
            })
            .unwrap();
        cx.run_until_parked();
        window
            .read_with(cx, |app, cx| {
                assert_eq!(cx.active_window(), Some(window.into()));
                assert_eq!(app.workspace.project(pid).unwrap().instances(), before);
                assert!(app.popouts.contains_key(&file));
                let editor = app.close_editor(file).unwrap().read(cx);
                assert_eq!(editor.text(cx), "saved");
                assert!(editor.path().unwrap().ends_with("renamed.txt"));
                assert_eq!(app.browsers[&page].read(cx).url(), address);
                assert!(app.editors.contains_key(&diff));
                assert!(!app.terminals.contains_key(&diff));
            })
            .unwrap();
    });
}

#[test]
fn close_opened_ctl_refuses_the_named_dirty_file_even_forced_and_can_leave_it_open() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (one, _, _first) = terminal(cx, window, pid);
        let (two, _, _second) = terminal(cx, window, pid);
        let [file, diff, page] = opened(cx, window, pid, two);
        window
            .update(cx, |app, window, cx| {
                let input = app.editors[&file].read(cx).input_for_test();
                input.update(cx, |input, cx| {
                    input.replace_and_mark_text_in_range(None, "あ", None, window, cx);
                });
            })
            .unwrap();
        let close =
            |keep| json!({"cmd":"close","agents":[one,two],"force":true,"keep_opened":keep});
        let refused = ask(cx, window, 19, close(false));
        let reason = &refused["refused"][0];
        assert_eq!(reason["reason"], "unsaved_text", "{refused}");
        assert_eq!(reason["uuid"], json!(file));
        assert!(
            reason["error"]
                .as_str()
                .unwrap()
                .contains(&format!("notes-{two}.txt"))
        );
        window
            .read_with(cx, |app, _| assert!(app.close_groups.is_empty()))
            .unwrap();
        for (version, command) in [
            (19, close(true)),
            (9, json!({"cmd":"close","agents":[one,two],"force":true})),
        ] {
            let reply = ask(cx, window, version, command);
            assert_eq!(reply["result"]["closed"], true, "{reply}");
            window
                .update(cx, |app, window, cx| {
                    assert!(app.is_closing(one) && app.is_closing(two));
                    for id in [file, diff, page] {
                        assert!(app.workspace.instance(id).is_some() && !app.is_closing(id));
                    }
                    app.undo_latest_close(window, cx);
                })
                .unwrap();
        }
    });
}

#[test]
fn close_opened_idle_only_skips_a_draft_without_restarting_the_close() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (quiet, view, _first) = title_terminal(cx, window, pid, "quiet", "Ready");
        let (busy, _, _second) = terminal(cx, window, pid);
        wait_for_view(cx, window, &view, |v| {
            v.runtime_snapshot().reason == TerminalStatusReason::ProviderTitle
                && v.status() == AgentStatus::Idle
        });
        let [file, diff, page] = opened(cx, window, pid, quiet);
        window
            .update(cx, |app, window, cx| {
                app.request_recoverable_close(vec![quiet, busy], cx);
                assert!(matches!(
                    app.confirm.as_ref().map(|p| &p.action),
                    Some(ConfirmAction::CloseBatch(_))
                ));
                let input = app.editors[&file].read(cx).input_for_test();
                input.update(cx, |input, cx| {
                    input.replace_text_in_range(None, "draft", window, cx)
                });
                app.set_confirm_stop_asking(true, cx);
                app.run_close_alternative(cx);
                assert!(app.confirm.is_none() && !app.is_closing(busy));
                assert!(!app.is_closing(file) && app.has_unsaved_text(file, cx));
                assert!([quiet, diff, page].iter().all(|&id| app.is_closing(id)));
            })
            .unwrap();
    });
}

#[test]
fn close_opened_leaves_the_page_with_the_keyboard_and_another_projects_file() {
    with_app(|cx, window| {
        let other = project(cx, window);
        let (source, _, _first) = terminal(cx, window, other);
        let pid = project(cx, window);
        let (owner, _, _second) = terminal(cx, window, pid);
        let [file, diff, page] = opened(cx, window, pid, owner);
        window
            .update(cx, |app, window, cx| {
                assert!(
                    app.record_reopen(file, muxel_core::placement::ResourceOrigin::Pane(source))
                );
                window.activate_window();
                app.focus_instance(page, window, cx);
            })
            .unwrap();
        cx.run_until_parked();
        let reply = ask(
            cx,
            window,
            19,
            json!({"cmd":"close","agents":[owner],"force":true,"keep_opened":false}),
        );
        assert_eq!(reply["result"]["closed"], true, "{reply}");
        window
            .read_with(cx, |app, _| {
                assert!(app.is_closing(owner) && app.is_closing(diff));
                assert!(!app.is_closing(file) && !app.is_closing(page));
                assert!(app.browsers.contains_key(&page));
            })
            .unwrap();
    });
}

#[test]
fn close_opened_leaves_tabs_the_person_kept_through_confirmation() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (owner, _, _child) = terminal(cx, window, pid);
        let [file, diff, page] = opened(cx, window, pid, owner);
        window
            .update(cx, |app, window, cx| {
                app.close_tabs_side(file, false, window, cx);
                app.run_confirm(window, cx);
                assert!(app.is_closing(owner));
                assert_eq!(
                    app.workspace.project(pid).unwrap().instances(),
                    [file, diff, page]
                );
                app.undo_latest_close(window, cx);
                app.close_other_tabs(page, window, cx);
                app.run_confirm(window, cx);
                assert!(app.is_closing(owner));
                assert!(app.is_closing(file) && app.is_closing(diff));
                assert_eq!(app.workspace.project(pid).unwrap().instances(), [page]);
            })
            .unwrap();
    });
}

#[test]
fn close_opened_rechecks_the_opener_and_returns_late_edits_at_expiry() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (owner, _, _first) = terminal(cx, window, pid);
        let (other, _, _second) = terminal(cx, window, pid);
        let [file, diff, page] = opened(cx, window, pid, owner);
        window
            .update(cx, |app, window, cx| {
                app.request_close_instance(owner, cx);
                assert!(app.confirm.is_some());
                assert!(
                    app.record_reopen(page, muxel_core::placement::ResourceOrigin::Pane(other))
                );
                app.run_confirm(window, cx);
                assert!(app.is_closing(file) && app.is_closing(diff));
                assert!(!app.is_closing(page));
                assert!(
                    app.record_reopen(diff, muxel_core::placement::ResourceOrigin::Pane(other))
                );
                let input = app.editors[&file].read(cx).input_for_test();
                input.update(cx, |input, cx| {
                    input.replace_text_in_range(None, "late", window, cx)
                });
                assert_eq!(app.unsaved_rows(crate::app::Dropped::All, cx).len(), 1);
                app.expire_closes(app.close_groups[0].deadline, cx);
                let visible = app.workspace.project(pid).unwrap().instances();
                assert_eq!(visible, [other, file, diff, page]);
                assert!(app.editors[&file].read(cx).text(cx).contains("late"));
                assert!(app.workspace.instance(owner).is_none());
            })
            .unwrap();
    });
}

#[test]
fn close_opened_an_immediate_close_takes_its_panes_but_automatic_exit_leaves_them() {
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (session, view, child) = terminal(cx, window, pid);
        let (automatic, other_view, other) = terminal(cx, window, pid);
        let panes = opened(cx, window, pid, session);
        let kept = opened(cx, window, pid, automatic);
        window
            .update(cx, |app, _, _| app.settings.close_on_exit = false)
            .unwrap();
        child.terminate(0);
        other.terminate(0);
        wait_for_exit(cx, &child);
        wait_for_exit(cx, &other);
        wait_for_view(cx, window, &view, |view| view.exited());
        wait_for_view(cx, window, &other_view, |view| view.exited());
        window
            .update(cx, |app, _, cx| {
                app.close_ended_pane(automatic, "exit", cx);
                assert!(app.workspace.instance(automatic).is_none());
                app.request_close_instance(session, cx);
                assert!(app.close_groups.is_empty());
                assert!(app.workspace.instance(session).is_none());
                assert!(panes.iter().all(|&id| app.workspace.instance(id).is_none()));
                assert_eq!(app.workspace.project(pid).unwrap().instances(), kept);
            })
            .unwrap();
    });
}

#[test]
fn close_opened_each_session_keeps_its_own_panes_until_its_work_check_passes() {
    use super::super::recoverable_close::CloseAdmission;
    use muxel_core::control::AgentState;
    use muxel_core::recoverable_close::CloseEvidence;
    with_app(|cx, window| {
        let pid = project(cx, window);
        let (quiet, _, _first) = terminal(cx, window, pid);
        let (changed, _, _second) = terminal(cx, window, pid);
        let first = opened(cx, window, pid, quiet);
        let second = opened(cx, window, pid, changed);
        window
            .update(cx, |app, window, cx| {
                app.admit_close_with_facts(
                    vec![quiet, changed],
                    CloseAdmission::Requested,
                    cx,
                    |app, id, cx| {
                        let mut facts = app.close_facts(id, cx);
                        facts.status = AgentState::Idle;
                        facts.evidence = CloseEvidence::ShellPrompt;
                        facts.attributable = true;
                        facts.shell_marks = 2;
                        facts
                    },
                );
                assert_eq!(app.close_groups.len(), 1);
                let gid = app.close_groups[0].id;
                app.finish_close_expiry_with_facts(gid, cx, |app, id, _| {
                    let mut facts = app.closing[&id].facts;
                    if id == changed {
                        facts.shell_marks = 3;
                    }
                    facts
                });
                assert!(first.iter().all(|&id| app.workspace.instance(id).is_none()));
                assert!(second.iter().all(|&id| app.is_closing(id)));
                app.undo_latest_close(window, cx);
                assert!(
                    second.iter().all(|id| app
                        .workspace
                        .project(pid)
                        .unwrap()
                        .instances()
                        .contains(id))
                );
            })
            .unwrap();
    });
}
