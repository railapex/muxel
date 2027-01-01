//! The timestamp saved in the workspace, including a save before the next status tick.
use super::{MuxelApp, pane, project, with_app};
use gpui::ClipboardItem;
use muxel_terminal::ControlInput;
use uuid::Uuid;

// Start from a known older move so two writes in one millisecond need no sleep.
fn earlier(app: &mut MuxelApp, iid: Uuid) {
    let pane = app.workspace.instance_mut(iid).unwrap();
    let mut record = serde_json::to_value(&*pane).unwrap();
    record["last_move_at"] = 123.into();
    *pane = serde_json::from_value(record).unwrap();
}

fn saved_record(app: &mut MuxelApp, iid: Uuid) -> serde_json::Value {
    assert!(app.try_persist());
    let path = muxel_store::workspace_doc_path(app.current_workspace.unwrap()).unwrap();
    let ws = muxel_store::load_workspace_from(&path).unwrap();
    serde_json::to_value(ws.instance(iid).unwrap()).unwrap()
}

fn saved(app: &mut MuxelApp, iid: Uuid) -> i64 {
    saved_record(app, iid)["last_move_at"]
        .as_i64()
        .expect("saved move")
}

#[test]
fn last_move_follows_admitted_keys_and_pastes_only() {
    with_app(|cx, main| {
        let pid = project(cx, main, "one");
        main.update(cx, |app, window, cx| {
            let iid = pane(app, pid, None);
            app.spawn_terminal(iid, window, cx);
            let session = app.terminals[&iid].read(cx).session().clone();
            earlier(app, iid);
            session.process_probe_output(b"\x1b[?1003h\x1b[?1006h");
            session.report_mouse_button(1, 0, 0, true, false, false, false);
            session.report_mouse_motion(2, 0, None, false, false, false);
            session.scroll_wheel(-40.0, 20.0, 0, 0);
            session.viewer_moused(b"\x1b[<64;1;1M");
            session.try_write_input(b"continue").unwrap();
            session.try_paste("workflow").unwrap();
            let write = session.control_write(ControlInput::Paste("outside".into()));
            write.ready().unwrap().unwrap();
            session.hold_input();
            session.write_user_input(b"x");
            assert!(session.viewer_pasted("held").is_err());
            session.resume_input();
            session.viewer_typed("").unwrap();
            assert_eq!(saved(app, iid), 123);

            session.write_user_input(b"\x1b[A");
            assert!(saved(app, iid) > 123);
            earlier(app, iid);
            session.viewer_pasted("by hand").unwrap();
            assert!(saved(app, iid) > 123);
            earlier(app, iid);
            session.viewer_typed("a").unwrap();
            assert!(saved(app, iid) > 123);
            earlier(app, iid);
            cx.write_to_clipboard(ClipboardItem::new_string("pasted".into()));
            muxel_terminal::paste_clipboard_into_session(&session, cx);
            assert!(saved(app, iid) > 123);
            earlier(app, iid);
            session.paste_path_strings(&["image.png"]).unwrap();
            assert!(saved(app, iid) > 123);
        })
        .unwrap();
    });
}

#[test]
fn last_move_ignores_restore_and_changes_on_an_explicit_restart() {
    with_app(|cx, main| {
        let pid = project(cx, main, "one");
        main.update(cx, |app, window, cx| {
            let iid = pane(app, pid, None);
            app.spawn_terminal(iid, window, cx);
            // An old workspace can be missing both the move and creation time.
            assert!(
                saved_record(app, iid)["last_move_at"].is_null(),
                "restore invented a move"
            );
            earlier(app, iid);
            app.terminals
                .remove(&iid)
                .unwrap()
                .read(cx)
                .session()
                .kill();
            app.spawn_terminal(iid, window, cx);
            app.focus_instance(iid, window, cx);
            assert_eq!(saved(app, iid), 123, "recovery and focus");
            app.restart_agent(iid, window, cx);
            assert!(saved(app, iid) > 123);
            earlier(app, iid);
            app.terminals
                .remove(&iid)
                .unwrap()
                .read(cx)
                .session()
                .kill();
            assert!(app.ensure_instance_running(iid, window, cx));
            assert!(saved(app, iid) > 123, "wake");
        })
        .unwrap();
    });
}
