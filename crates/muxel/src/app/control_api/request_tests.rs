//! Requests written as JSON, sent through the control socket to the real app.

use super::super::MuxelApp;
use super::super::popout_lifecycle_tests::with_app_drawing;
use super::pending_input_tests::add_shell;
use super::{ControlTurn, SUBMIT_DELAY_MS, SendInFlight};
use gpui::{TestAppContext, WindowHandle};
use serde_json::{Value, json};
use std::io::{BufRead as _, BufReader, Write as _};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Send one request and let the app answer it.
pub(in crate::app) fn ask(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    version: u32,
    command: Value,
) -> Value {
    ask_during(cx, window, version, command, |_| {})
}

/// [`ask`], running `before_wait` each time the app has done all it can and is
/// left to wait, as it is between a paste and its Enter.
pub(super) fn ask_during(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
    version: u32,
    command: Value,
    mut before_wait: impl FnMut(&mut TestAppContext),
) -> Value {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let line = json!({ "version": version, "token": "test", "command": command });
    writeln!(client, "{line}").unwrap();
    let (tx, rx) = async_channel::unbounded();
    let worker = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        crate::control::serve(stream, "test", &tx, || {});
    });
    let deadline = Instant::now() + Duration::from_secs(15);
    while !worker.is_finished() {
        assert!(Instant::now() < deadline, "muxel did not answer {line}");
        if let Ok(incoming) = rx.try_recv() {
            window
                .update(cx, |app, _, cx| app.answer_control(incoming, cx))
                .unwrap();
        }
        cx.run_until_parked();
        before_wait(cx);
        cx.executor()
            .advance_clock(Duration::from_millis(SUBMIT_DELAY_MS));
        std::thread::sleep(Duration::from_millis(5));
    }
    worker.join().unwrap();
    let mut reply = String::new();
    BufReader::new(client).read_line(&mut reply).unwrap();
    serde_json::from_str(&reply).unwrap()
}

/// A guard this muxel doesn't know, beside one it does, at the version the known
/// one needs: nothing but the field's name says the send isn't safe.
#[test]
fn a_send_with_a_guard_muxel_does_not_know_types_nothing() {
    with_app_drawing(false, |cx, window| {
        let (pane, session) = add_shell(cx, window);
        let status = ask(cx, window, 1, json!({"cmd":"status","agent":pane}));
        let launch = status["result"]["launch_id"].clone();
        assert!(launch.is_string(), "{status}");
        let send = |launch: Value| json!({"cmd":"send","agent":pane,"text":"rem typed","force":true,"launch_id":launch});
        let before = session.input_rev();
        for version in [2, 3] {
            let mut guarded = send(launch.clone());
            guarded["only_if_idle"] = json!(true);
            let refused = ask(cx, window, version, guarded);
            assert_eq!(session.input_rev(), before, "typed unguarded: {refused}");
            assert_eq!(refused["code"], "unsupported_request", "{refused}");
            assert_eq!(refused["reason"], "unknown_field", "{refused}");
        }
        // The guard muxel does know still decides by itself.
        let replaced = ask(cx, window, 2, send(json!(Uuid::new_v4())));
        assert_eq!(replaced["code"], "launch_mismatch", "{replaced}");
        assert_eq!(session.input_rev(), before, "typed into a replaced launch");
        let sent = ask(cx, window, 2, send(launch));
        assert_eq!(sent["result"]["pasted"], true, "{sent}");
        assert_ne!(session.input_rev(), before);
    });
}

/// The check for another muxel can outlast the caller, who is told that the send timed out
/// and looks after the agent. Nothing goes in after that.
#[test]
fn a_send_whose_caller_has_given_up_types_nothing() {
    with_app_drawing(false, |cx, window| {
        let (pane, session) = add_shell(cx, window);
        for waiting in [false, true] {
            let before = session.input_rev();
            let (reply, _answer) = std::sync::mpsc::channel();
            let (finished, written) = async_channel::bounded(1);
            let finished = waiting.then_some(finished);
            let send = json!({"cmd":"send","agent":pane,"text":"rem typed","force":true});
            let incoming = crate::control::Incoming {
                dispatch_claimed: Default::default(),
                command: serde_json::from_value(send).unwrap(),
                caller_instance_id: None,
                task_launch_hash: None,
                reply,
                written: Some(written),
            };
            window
                .update(cx, |app, _, cx| app.answer_control(incoming, cx))
                .unwrap();
            cx.run_until_parked();
            assert_eq!(session.input_rev() != before, waiting, "waiting: {waiting}");
            if !waiting {
                SendInFlight::begin(pane, false).expect("the pane is free again");
            }
            drop(finished);
        }
    });
}

pub(in crate::app) fn open_journal(
    cx: &mut TestAppContext,
    window: WindowHandle<MuxelApp>,
) -> std::path::PathBuf {
    let id = window
        .update(cx, |app, _, cx| {
            let id = app.current_workspace.unwrap();
            app.workspace_lock = Some(std::sync::Arc::new(
                muxel_store::try_lock_workspace(id).unwrap(),
            ));
            app.restore_control_sends(id, cx);
            id
        })
        .unwrap();
    cx.run_until_parked();
    muxel_store::workspace_doc_path(id)
        .unwrap()
        .with_file_name("sends.json")
}

#[test]
fn a_failed_enqueue_preserves_other_waits_and_only_holds_its_key_until_saved() {
    with_app_drawing(false, |cx, window| {
        let (first, _) = add_shell(cx, window);
        let (second, _) = add_shell(cx, window);
        let path = open_journal(cx, window);
        let send = |pane: Uuid| json!({"cmd":"send","agent":pane,"text":"rem waiting","once":"key","when_idle":true,"detach":true});
        let status = |pane: Uuid| json!({"cmd":"once_status","agent":pane,"key":"key"});
        let cancel = |pane: Uuid| json!({"cmd":"once_cancel","agent":pane,"key":"key"});
        let queued = ask(cx, window, 7, send(first));
        assert_eq!(queued["result"]["queued"], true, "{queued}");
        let old = path.with_extension("held");
        std::fs::rename(&path, &old).unwrap();
        std::fs::create_dir(&path).unwrap();
        let refused = ask(cx, window, 7, send(second));
        std::fs::remove_dir(&path).unwrap();
        std::fs::rename(&old, &path).unwrap();
        assert_eq!(refused["reason"], "journal_unavailable", "{refused}");
        let failed = ask(cx, window, 4, status(second));
        assert_eq!(failed["result"]["state"], "uncertain", "{failed}");
        assert_eq!(
            ask(cx, window, 7, send(second))["reason"],
            "journal_unavailable"
        );
        assert_eq!(
            ask(cx, window, 4, status(first))["result"]["state"],
            "queued"
        );
        assert_eq!(
            ask(cx, window, 6, cancel(first))["result"]["cancelled"],
            true
        );
        assert_eq!(
            ask(cx, window, 4, status(second))["result"]["state"],
            "dropped"
        );
        assert_eq!(ask(cx, window, 7, send(second))["result"]["queued"], true);
        assert_eq!(
            ask(cx, window, 6, cancel(second))["result"]["cancelled"],
            true
        );
    });
}

#[test]
fn a_workspace_save_retries_a_failed_journal_removal() {
    with_app_drawing(false, |cx, window| {
        let (pane, _) = add_shell(cx, window);
        let path = open_journal(cx, window);
        let send = json!({"cmd":"send","agent":pane,"text":"rem waiting","once":"key","when_idle":true,"detach":true});
        let queued = ask(cx, window, 7, send);
        assert_eq!(queued["result"]["queued"], true, "{queued}");
        let old = path.with_extension("held");
        std::fs::rename(&path, &old).unwrap();
        std::fs::create_dir(&path).unwrap();
        let failed = ask(
            cx,
            window,
            6,
            json!({"cmd":"once_cancel","agent":pane,"key":"key"}),
        );
        std::fs::remove_dir(&path).unwrap();
        std::fs::rename(&old, &path).unwrap();
        assert_eq!(failed["reason"], "journal_unavailable", "{failed}");
        window
            .update(cx, |app, _, _| assert!(app.save_workspace_now()))
            .unwrap();
        cx.run_until_parked();
        let saved: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(saved["keys"][0]["state"], "dropped", "{saved}");
        let status = ask(
            cx,
            window,
            4,
            json!({"cmd":"once_status","agent":pane,"key":"key"}),
        );
        assert_eq!(status["result"]["state"], "dropped", "{status}");
        assert_eq!(status["result"]["result"]["code"], "cancelled");
    });
}

#[test]
fn a_detached_send_without_a_store_refuses_before_reserving_or_typing() {
    with_app_drawing(false, |cx, window| {
        let (pane, session) = add_shell(cx, window);
        let before = session.input_rev();
        let send = json!({"cmd":"send","agent":pane,"text":"rem should not type","once":"key","when_idle":true,"detach":true});
        let refusal = ask(cx, window, 7, send);
        assert_eq!(refusal["reason"], "journal_unavailable", "{refusal}");
        assert_eq!(session.input_rev(), before);
        let status = ask(
            cx,
            window,
            4,
            json!({"cmd":"once_status","agent":pane,"key":"key"}),
        );
        assert_eq!(status["result"]["state"], "unused", "{status}");
    });
}

#[test]
fn a_disconnected_wait_cannot_type_once_the_app_catches_up() {
    with_app_drawing(false, |cx, window| {
        let (pane, session) = add_shell(cx, window);
        let before = session.input_rev();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let line = json!({"version":4,"token":"test","command":{
            "cmd":"send","agent":pane,"text":"rem cancelled","when_idle":true
        }});
        writeln!(client, "{line}").unwrap();
        let (tx, rx) = async_channel::unbounded();
        let worker = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            crate::control::serve(stream, "test", &tx, || {});
        });
        let incoming = rx.recv_blocking().unwrap();
        drop(client);
        let start = Instant::now();
        while !worker.is_finished() {
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(10));
        }
        worker.join().unwrap();
        window
            .update(cx, |app, _, cx| app.answer_control(incoming, cx))
            .unwrap();
        cx.run_until_parked();
        assert_eq!(session.input_rev(), before);
        assert!(
            window
                .read_with(cx, |app, _| app.pending_inputs.pending().is_empty())
                .unwrap()
        );
    });
}

#[test]
fn capabilities_needs_outside_control_but_no_workspace_and_no_pane() {
    let supported = json!({"ok":true,"result":{"operations":[
        {"name":"new","version":2},
        {"name":"new.model","version":3},
        {"name":"new.effort","version":3},
        {"name":"new_status","version":2},
        {"name":"send.launch_id","version":2},
        {"name":"send.once","version":4},
        {"name":"send.when_idle","version":4},
        {"name":"send.timeout_secs","version":4},
        {"name":"send.session_id","version":5},
        {"name":"send.detach","version":7},
        {"name":"once_status","version":4},
        {"name":"once_cancel","version":6},
        {"name":"sends","version":10},
    ]}});
    let capabilities = || json!({"cmd":"capabilities"});
    with_app_drawing(false, |cx, window| {
        window
            .update(cx, |app, _, _| {
                app.settings.control_enabled = true;
                app.current_workspace = None;
            })
            .unwrap();
        assert_eq!(ask(cx, window, 1, capabilities()), supported);
        let status = ask(cx, window, 1, json!({"cmd":"status"}));
        assert_eq!(status["ok"], false, "a workspace was open: {status}");

        // Every request that goes on to the workspace first compares its panes
        // with the turns muxel is following, and forgets the turn of a closed one.
        add_shell(cx, window);
        let closed = Uuid::new_v4();
        let followed = |cx: &mut TestAppContext| {
            window
                .read_with(cx, |app, _| app.control_turns.contains_key(&closed))
                .unwrap()
        };
        window
            .update(cx, |app, _, _| {
                app.control_turns
                    .insert(closed, ControlTurn::startup("task".into()));
            })
            .unwrap();
        assert_eq!(ask(cx, window, 1, capabilities()), supported);
        assert!(followed(cx), "capabilities went through the panes");
        ask(cx, window, 1, json!({"cmd":"projects"}));
        assert!(!followed(cx), "projects left the turn, so it shows nothing");

        window
            .update(cx, |app, _, _| app.settings.control_enabled = false)
            .unwrap();
        let off = ask(cx, window, 1, capabilities());
        assert_eq!(off["code"], "control_disabled", "{off}");
        assert!(off.get("result").is_none(), "{off}");
    });
}
