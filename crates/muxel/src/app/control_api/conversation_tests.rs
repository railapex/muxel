//! Which conversation `status` names for an agent, and what a send pinned to one
//! does when the agent leaves it.

use super::super::popout_lifecycle_tests::with_app_drawing;
use super::super::{MuxelApp, claude_test_home};
use super::pending_input_tests::add_terminal;
use super::request_tests::{ask, ask_during};
use super::{AfterHook, Answer};
use crate::session_binding;
use gpui::{TestAppContext, WindowHandle};
use muxel_core::control::{Command, ErrorCode};
use muxel_core::session_discovery::SessionProvider;
use muxel_terminal::{CommandSpec, TerminalSession, TmuxInputRoute};
use serde_json::{Value, json};
use std::cell::Cell;
use std::os::windows::process::ExitStatusExt as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

const A: &str = "01a1543c-9700-7000-8000-00000000000a";
const B: &str = "01a1543c-9700-7000-8000-00000000000b";

/// A pane over a program that echoes its input, which muxel takes for `program`
/// with `A` stored as its conversation.
struct Agent {
    pane: Uuid,
    session: Arc<TerminalSession>,
    data: PathBuf,
}

impl Agent {
    fn new(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, program: &str) -> Self {
        Self::over(cx, window, program, |spec| spec)
    }

    fn over(
        cx: &mut TestAppContext,
        window: WindowHandle<MuxelApp>,
        program: &str,
        spec: impl FnOnce(CommandSpec) -> CommandSpec,
    ) -> Self {
        let more = ["/D", "/Q", "/C", "more"].map(String::from).to_vec();
        let echo = CommandSpec::program("cmd.exe", more).with_status_program(Some(program.into()));
        let (pane, session) = add_terminal(cx, window, spec(echo));
        // ConPTY writes one title of its own as it starts. Let it by, so that it
        // can't replace one a test writes.
        let deadline = Instant::now() + Duration::from_secs(15);
        while session.title().is_none() {
            assert!(Instant::now() < deadline, "the terminal wrote no title");
            cx.run_until_parked();
            cx.executor().advance_clock(Duration::from_millis(250));
            std::thread::sleep(Duration::from_millis(5));
        }
        window
            .update(cx, |app, _, _| {
                // Discovery runs when a test wakes it, not when a file changes.
                app.provider_watches.insert(SessionProvider::Claude, None);
                app.session_discoveries
                    .set_watched(SessionProvider::Claude, true);
                app.terminal_launches.insert(pane, (Instant::now(), false));
                let instance = app.workspace.instance_mut(pane).unwrap();
                instance.program = Some(program.into());
                instance.session_id = Some(A.into());
                instance.session_started = true;
            })
            .unwrap();
        let data = muxel_store::data_dir().unwrap();
        std::fs::create_dir_all(data.join("home/.claude/projects/fixture")).unwrap();
        Self {
            pane,
            session,
            data,
        }
    }

    /// Codex's title for `thread`.
    fn title(&self, thread: &str) {
        self.session
            .process_probe_output(format!("\x1b]0;{thread} | Ready\x07").as_bytes());
    }

    /// Claude's `SessionStart` hook.
    fn hook(&self, source: &str, session_id: &str) {
        let project = self.data.join("home/.claude/projects/fixture");
        let event = json!({
            "hook_event_name": "SessionStart",
            "source": source,
            "session_id": session_id,
            "cwd": project,
            "transcript_path": project.join(format!("{session_id}.jsonl")),
        });
        session_binding::write_claude_binding_from_reader(
            &self.data,
            self.pane,
            event.to_string().as_bytes(),
        )
        .unwrap();
    }

    /// muxel learns which conversation the agent is in now: from Claude's hook
    /// record, or as it finds the thread Codex's title names.
    fn learn(&self, cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, session_id: &str) {
        window
            .update(cx, |app, _, cx| {
                if app.control_hook(self.pane, cx).is_some() {
                    app.session_discoveries
                        .wake(SessionProvider::Claude, self.pane);
                    app.sync_provider_session_ids(cx);
                } else {
                    app.workspace.instance_mut(self.pane).unwrap().session_id =
                        Some(session_id.into());
                }
            })
            .unwrap();
        cx.run_until_parked();
        let stored = window
            .read_with(cx, |app, _| {
                app.workspace
                    .instance(self.pane)
                    .unwrap()
                    .session_id
                    .clone()
            })
            .unwrap();
        assert_eq!(stored.as_deref(), Some(session_id));
    }

    /// The agent says it's in `session_id`, in its own way.
    fn enter(&self, program: &str, session_id: &str) {
        match program {
            "codex" => self.title(session_id),
            _ => self.hook("clear", session_id),
        }
    }

    /// The pane's `session_id`, which every reply that describes it agrees on.
    fn reported(&self, cx: &mut TestAppContext, window: WindowHandle<MuxelApp>) -> Value {
        let mut ask = |command: Value| ask(cx, window, 1, command)["result"].take();
        let one = ask(json!({"cmd":"status","agent":self.pane}));
        let every = ask(json!({"cmd":"status"}));
        let panes = ask(json!({"cmd":"panes"}));
        let show = ask(json!({"cmd":"show","agent":self.pane}));
        let mine = |agents: &Value| {
            let agents = agents.as_array().unwrap();
            agents
                .iter()
                .find(|agent| agent["uuid"] == json!(self.pane))
                .cloned()
                .unwrap()
        };
        let projects = panes["projects"].as_array().unwrap();
        let project = projects
            .iter()
            .find(|project| !project["agents"].as_array().unwrap().is_empty())
            .unwrap();
        for info in [
            mine(&every["agents"]),
            mine(&project["agents"]),
            show["agent"].clone(),
        ] {
            assert_eq!(info["session_id"], one["session_id"], "{info}");
        }
        one["session_id"].clone()
    }

    fn send(&self, session_id: &str) -> Value {
        json!({
            "cmd":"send","agent":self.pane,"text":"for this conversation","force":true,
            "session_id":session_id,
        })
    }

    /// A send pinned to `session_id` types nothing and gives `reason`.
    fn refuses(
        &self,
        cx: &mut TestAppContext,
        window: WindowHandle<MuxelApp>,
        session_id: &str,
        reason: &str,
    ) {
        let before = self.session.input_rev();
        let reply = ask(cx, window, 5, self.send(session_id));
        assert_eq!(self.session.input_rev(), before, "it typed: {reply}");
        assert_eq!(reply["code"], "launch_mismatch", "{reply}");
        assert_eq!(reply["reason"], reason, "{reply}");
        assert!(reply.get("pasted").is_none(), "{reply}");
    }

    fn accepts(&self, cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, session_id: &str) {
        let before = self.session.input_rev();
        let reply = ask(cx, window, 5, self.send(session_id));
        assert_eq!(reply["result"]["pasted"], true, "{reply}");
        assert_eq!(
            self.session.input_rev(),
            before + 2,
            "a paste and its Enter"
        );
    }
}

fn with_agent(program: &str, test: impl Fn(&mut TestAppContext, WindowHandle<MuxelApp>, Agent)) {
    with_app_drawing(false, |cx, window| {
        let _home = claude_test_home(Some(muxel_store::data_dir().unwrap().join("home")));
        let agent = Agent::new(cx, window, program);
        let session = agent.session.clone();
        test(cx, window, agent);
        session.kill();
    });
}

/// Put the agent in `A`, with muxel sure of it.
fn start(cx: &mut TestAppContext, window: WindowHandle<MuxelApp>, agent: &Agent, program: &str) {
    match program {
        "codex" => agent.title(A),
        _ => agent.hook("startup", A),
    }
    assert_eq!(agent.reported(cx, window), A);
}

#[test]
fn an_agent_is_in_the_conversation_it_names_not_the_one_muxel_stored() {
    for program in ["codex", "claude"] {
        with_agent(program, |cx, window, agent| {
            // Stored, but this launch has shown nothing yet. For Claude, that's
            // also how it stays when its hooks are turned off.
            assert_eq!(agent.reported(cx, window), Value::Null, "{program}");
            agent.refuses(cx, window, A, "conversation_unconfirmed");

            start(cx, window, &agent, program);
            agent.accepts(cx, window, A);
            agent.refuses(cx, window, B, "conversation_changed");

            // It says it's in B before muxel has learned what B is.
            agent.enter(program, B);
            assert_eq!(agent.reported(cx, window), Value::Null, "{program}");
            agent.refuses(cx, window, A, "conversation_unconfirmed");
            agent.refuses(cx, window, B, "conversation_unconfirmed");

            agent.learn(cx, window, B);
            assert_eq!(agent.reported(cx, window), B, "{program}");
            agent.refuses(cx, window, A, "conversation_changed");
            agent.accepts(cx, window, B);
        });
    }
}

/// `launch_id` holds through a change of conversation, which is why there's a
/// second guard. With both, either one stops the send.
#[test]
fn each_guard_refuses_whatever_the_other_says() {
    for program in ["codex", "claude"] {
        with_agent(program, |cx, window, agent| {
            start(cx, window, &agent, program);
            let launch = agent.session.id;
            let guarded = |launch: Uuid, session_id: &str| {
                let mut send = agent.send(session_id);
                send["launch_id"] = json!(launch);
                send
            };
            let before = agent.session.input_rev();
            let replaced = ask(cx, window, 5, guarded(Uuid::new_v4(), A));
            assert_eq!(replaced["code"], "launch_mismatch", "{replaced}");
            assert!(replaced.get("reason").is_none(), "{replaced}");
            assert_eq!(agent.session.input_rev(), before);
            let sent = ask(cx, window, 5, guarded(launch, A));
            assert_eq!(sent["result"]["pasted"], true, "{sent}");

            agent.enter(program, B);
            agent.learn(cx, window, B);
            let before = agent.session.input_rev();
            let left = ask(cx, window, 5, guarded(launch, A));
            assert_eq!(left["reason"], "conversation_changed", "{left}");
            assert_eq!(agent.session.input_rev(), before);
            let mut unpinned = guarded(launch, A);
            unpinned["session_id"] = Value::Null;
            let sent = ask(cx, window, 2, unpinned);
            assert_eq!(sent["result"]["pasted"], true, "{sent}");
        });
    }
}

/// The checks as the request comes in passed. The agent changes conversation
/// before the text is typed.
#[test]
fn a_change_between_the_request_and_the_paste_types_nothing() {
    let send = |agent: &Agent| Command::Send {
        agent: agent.pane.to_string(),
        text: "for this conversation".into(),
        force: true,
        launch_id: None,
        session_id: Some(A.into()),
    };
    with_agent("codex", |cx, window, agent| {
        start(cx, window, &agent, "codex");
        let before = agent.session.input_rev();
        for (learned, reason) in [
            (false, "conversation_unconfirmed"),
            (true, "conversation_changed"),
        ] {
            agent.title(A);
            agent.learn(cx, window, A);
            let answer = window
                .update(cx, |app, _, cx| {
                    app.control_command(send(&agent), None, None, cx)
                })
                .unwrap();
            let Answer::Type(typing) = answer else {
                panic!("the send was refused in its own conversation");
            };
            agent.title(B);
            if learned {
                agent.learn(cx, window, B);
            }
            let (tx, rx) = std::sync::mpsc::channel();
            window
                .update(cx, |app, _, cx| {
                    let pressed = app.control_press(*typing, None, None, cx);
                    cx.spawn(async move |_, _| tx.send(pressed.await).unwrap())
                        .detach();
                })
                .unwrap();
            cx.run_until_parked();
            let error = rx.try_recv().expect("it was typed").unwrap_err();
            assert_eq!(error.code, Some(ErrorCode::LaunchMismatch));
            assert_eq!(error.reason.as_deref(), Some(reason));
            assert_eq!(error.pasted, None);
            assert_eq!(agent.session.input_rev(), before);
        }
    });
    with_agent("claude", |cx, window, agent| {
        start(cx, window, &agent, "claude");
        let before = agent.session.input_rev();
        let answer = window
            .update(cx, |app, _, cx| {
                app.control_command(send(&agent), None, None, cx)
            })
            .unwrap();
        let Answer::AfterHook(AfterHook { hook, then }) = answer else {
            panic!("a Claude's conversation was settled without its hook");
        };
        // The files bear A out, and then muxel takes a record of B.
        let read = hook.read();
        agent.hook("clear", B);
        agent.learn(cx, window, B);
        let answer = window.update(cx, |app, _, cx| then(app, read, cx)).unwrap();
        let Answer::Now(Err(error)) = answer else {
            panic!("the send went ahead on what the hook had said before");
        };
        assert_eq!(error.reason.as_deref(), Some("conversation_changed"));
        assert_eq!(agent.session.input_rev(), before);
    });
}

/// The text is in the agent's box, so the reply can't read as a plain refusal.
#[test]
fn a_change_between_the_paste_and_enter_withholds_enter() {
    // Leaving for B, and leaving and coming back: the paste may be in B's box.
    for (program, visits) in [
        ("codex", &[B][..]),
        ("codex", &[B, A]),
        ("claude", &[B]),
        ("claude", &[B, A]),
    ] {
        with_agent(program, |cx, window, agent| {
            start(cx, window, &agent, program);
            let before = agent.session.input_rev();
            let left = Cell::new(false);
            let reply = ask_during(cx, window, 5, agent.send(A), |_| {
                if agent.session.input_rev() == before + 1 && !left.replace(true) {
                    for visit in visits {
                        agent.enter(program, visit);
                    }
                }
            });
            assert!(left.get(), "nothing was pasted: {reply}");
            assert_eq!(agent.session.input_rev(), before + 1, "Enter: {reply}");
            assert_eq!(reply["code"], "launch_mismatch", "{program}: {reply}");
            assert_eq!(reply["reason"], "conversation_changed", "{reply}");
            assert_eq!(reply["pasted"], true, "{reply}");
            assert!(reply["error"].as_str().unwrap().contains("`screen`"));
        });
    }
}

#[test]
fn no_conversation_is_confirmed_where_a_change_would_go_unseen() {
    // An agent that never says it has changed conversation, and a shell.
    for program in ["gemini", "cmd.exe"] {
        with_agent(program, |cx, window, agent| {
            agent.title(A);
            assert_eq!(agent.reported(cx, window), Value::Null, "{program}");
            agent.refuses(cx, window, A, "conversation_unconfirmed");
        });
    }
    // A Codex that names A itself, but on another host or as a bare command.
    for remote in [true, false] {
        with_agent("codex", |cx, window, agent| {
            start(cx, window, &agent, "codex");
            window
                .update(cx, |app, _, _| {
                    let instance = app.workspace.instance_mut(agent.pane).unwrap();
                    instance.literal_argv = !remote;
                    let project = instance.project_id;
                    if remote {
                        app.workspace.project_mut(project).unwrap().remote =
                            Some(muxel_core::RemoteRef {
                                host_id: Uuid::new_v4(),
                                remote_root: "/srv/fixture".into(),
                            });
                    }
                })
                .unwrap();
            assert_eq!(agent.reported(cx, window), Value::Null, "remote: {remote}");
            agent.refuses(cx, window, A, "conversation_unconfirmed");
        });
    }
}

#[test]
fn an_agent_kept_in_tmux_refuses_a_pinned_send() {
    with_app_drawing(false, |cx, window| {
        let route = TmuxInputRoute::new("muxel_fixture", true, |args, _| {
            let stdout = match args[0].as_str() {
                "list-panes" => "muxel_fixture:%7:1::3.4\n",
                "display-message" => "%7\n",
                _ => "",
            };
            Ok(std::process::Output {
                status: std::process::ExitStatus::from_raw(0),
                stdout: stdout.as_bytes().to_vec(),
                stderr: Vec::new(),
            })
        });
        let agent = Agent::over(cx, window, "codex", |spec| spec.with_tmux_input(route));
        agent.title(A);
        assert_eq!(agent.reported(cx, window), Value::Null);
        let before = agent.session.input_rev();
        let reply = ask(cx, window, 5, agent.send(A));
        assert_eq!(reply["code"], "parameter_unsupported", "{reply}");
        assert_eq!(reply["reason"], "tmux_delivery", "{reply}");
        assert_eq!(agent.session.input_rev(), before);
        agent.session.kill();
    });
}
