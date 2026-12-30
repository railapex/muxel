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
pub(super) fn ask(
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

#[test]
fn saved_label_routes_after_a_title_change_and_a_failed_edit() {
    with_app_drawing(false, |cx, window| {
        let (pane, _session) = add_shell(cx, window);
        let label = |text: &str| json!({"cmd":"label", "agent":pane, "text":text});
        let set = ask(cx, window, 14, label("build review"));
        assert_eq!(set["result"]["label"], "build review", "{set}");
        assert_eq!(set["result"]["name"], "Input fixture");
        let doc = window
            .update(cx, |app, _, _| {
                let inst = app.workspace.instance_mut(pane).unwrap();
                inst.custom_name = Some("Renamed".into());
                muxel_store::workspace_doc_path(app.current_workspace.unwrap()).unwrap()
            })
            .unwrap();
        let saved: Value = serde_json::from_slice(&std::fs::read(&doc).unwrap()).unwrap();
        assert_eq!(saved["instances"][0]["label"], "build review");
        // A directory at the document path makes the next atomic save fail.
        let backup = doc.with_extension("saved");
        std::fs::rename(&doc, &backup).unwrap();
        std::fs::create_dir(&doc).unwrap();
        let refused = ask(cx, window, 14, label("other"));
        std::fs::remove_dir(&doc).unwrap();
        std::fs::rename(backup, doc).unwrap();
        assert_eq!(refused["ok"], false, "{refused}");
        let status = ask(
            cx,
            window,
            1,
            json!({"cmd":"status","agent":"build review"}),
        );
        assert_eq!(status["result"]["uuid"], pane.to_string(), "{status}");
        assert_eq!(status["result"]["name"], "Renamed");
        assert_eq!(status["result"]["label"], "build review");
        let panes = ask(cx, window, 1, json!({"cmd":"panes"}));
        assert_eq!(
            panes["result"]["projects"][0]["agents"][0]["label"],
            "build review"
        );
        let cleared = ask(cx, window, 14, label(""));
        assert_eq!(cleared["ok"], true, "{cleared}");
        assert!(cleared["result"]["label"].is_null());
        let missing = ask(
            cx,
            window,
            1,
            json!({"cmd":"status","agent":"build review"}),
        );
        assert_eq!(missing["ok"], false, "{missing}");
    });
}

#[test]
fn status_remembers_an_unread_question_during_the_next_turn() {
    use muxel_core::AgentActivityState::{Blocked, Done, Working};

    with_app_drawing(false, |cx, window| {
        let (pane, _session) = add_shell(cx, window);
        let status = |cx: &mut TestAppContext| {
            ask(cx, window, 1, json!({"cmd":"status", "agent":pane}))["result"].clone()
        };
        window
            .update(cx, |app, _, _| {
                let activity = &mut app.workspace.instance_mut(pane).unwrap().activity;
                activity.observe(None, Done, 100);
                activity.attend(110);
                activity.observe(Some(Done), Blocked, 120);
                activity.observe(Some(Blocked), Working, 130);
            })
            .unwrap();
        let before = status(cx);
        assert_eq!(before["last_spoke_at"], 120, "{before}");
        assert_eq!(before["is_unread"], true);
        window
            .update(cx, |app, _, _| {
                let activity = &mut app.workspace.instance_mut(pane).unwrap().activity;
                activity.attend(140);
            })
            .unwrap();
        let after = status(cx);
        assert_eq!(after["last_spoke_at"], 120);
        assert_eq!(after["is_unread"], false);
    });
}

#[test]
fn focus_keeps_the_users_tab_and_only_reveals_a_tab_in_another_group() {
    use muxel_core::{Instance, SplitDirection, add_tab, set_active_tab, split};

    with_app_drawing(false, |cx, window| {
        let (here, _session) = add_shell(cx, window);
        let (behind, beside) = window
            .update(cx, |app, _, _| {
                app.main_window = Some(window.into());
                app.active_instance = Some(here);
                let pid = app.workspace.active_project.unwrap();
                let [behind, beside, front] = std::array::from_fn(|_| {
                    let instance = Instance::shell(pid);
                    let id = instance.id;
                    app.workspace.add_instance(instance);
                    id
                });
                let seen = &mut app.workspace.instance_mut(behind).unwrap().activity;
                seen.completed_at = Some(100);
                seen.attend(110);
                let layout = &mut app.workspace.project_mut(pid).unwrap().layout;
                add_tab(layout, here, behind);
                set_active_tab(layout, here);
                split(layout, here, SplitDirection::Horizontal, beside);
                add_tab(layout, beside, front);
                set_active_tab(layout, front);
                (behind, beside)
            })
            .unwrap();
        let focus = |cx: &mut TestAppContext, pane: Uuid| {
            ask(cx, window, 1, json!({"cmd":"focus","agent":pane}))["result"].clone()
        };
        let same = focus(cx, behind);
        assert_eq!(same["reason"], "same_group", "{same}");
        assert_eq!(same["shown"], false);
        assert_eq!(same["marked"], true);
        let other = focus(cx, beside);
        assert_eq!(other["shown"], true, "{other}");
        assert_eq!(other["focused"], false);
        window
            .update(cx, |app, window, cx| {
                let layout = app.workspace.projects[0].layout.as_ref().unwrap();
                assert_eq!(app.active_instance, Some(here));
                for id in [here, beside] {
                    let muxel_core::PaneNode::Leaf(group) = layout.leaf_containing(id).unwrap()
                    else {
                        panic!("missing tab group");
                    };
                    assert_eq!(group.tabs[group.active], id);
                }
                // A read reply and a pane that never spoke both get a visit
                // mark. Neither has an unread reply.
                for id in [behind, beside] {
                    let activity = &app.workspace.instance(id).unwrap().activity;
                    assert!(activity.summoned());
                    assert!(!activity.is_unread());
                }
                app.focus_instance(behind, window, cx);
                assert!(!app.workspace.instance(behind).unwrap().activity.summoned());
                assert!(!app.workspace.instance(behind).unwrap().activity.is_unread());
            })
            .unwrap();
    });
}

#[test]
fn attention_lists_each_pending_creation_without_deciding_it() {
    with_app_drawing(false, |cx, window| {
        let (_pane, _session) = add_shell(cx, window);
        window
            .update(cx, |app, _, _| {
                app.settings.control_allow_new = muxel_core::control::CreationPolicy::Ask;
                app.presets = vec![muxel_core::AgentPreset::codex()];
            })
            .unwrap();
        let mut ids = Vec::new();
        for name in ["first", "second"] {
            let reply = ask(
                cx,
                window,
                2,
                json!({
                    "cmd":"new","project":"control","preset":"Codex","name":name
                }),
            );
            let id = reply["result"]["request_id"].clone();
            assert!(id.is_string(), "{reply}");
            ids.push(id);
        }
        let response = ask(cx, window, 12, json!({"cmd":"attention"}));
        let waiting = response["result"]["attention"].as_array().unwrap();
        assert_eq!(waiting.len(), 2, "{response}");
        for (entry, id) in waiting.iter().zip(ids) {
            assert_eq!(entry["kind"], "creation_approval");
            assert_eq!(entry["request_id"], id);
        }
        assert_eq!(
            window
                .read_with(cx, |app, _| app.control_approvals.len())
                .unwrap(),
            2
        );
    });
}

#[test]
fn capabilities_needs_outside_control_but_no_workspace_and_no_pane() {
    let supported = json!({"ok":true,"result":{"operations":[
        {"name":"attention","version":12},
        {"name":"focus","version":1},
        {"name":"new","version":2},
        {"name":"new.model","version":3},
        {"name":"new.effort","version":3},
        {"name":"new.name_fixed","version":2},
        {"name":"new.top_level","version":2},
        {"name":"new_status","version":2},
        {"name":"label","version":14},
        {"name":"send.launch_id","version":2},
        {"name":"send.session_id","version":5},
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
