use super::{A, Agent, B, ask, start, with_agent};
use gpui::TestAppContext;
use serde_json::{Value, json};
use std::time::Duration;

fn report(agent: &Agent, kind: &str, text: &str) -> Value {
    json!({"cmd":"stopped","agent":agent.pane,"kind":kind,"text":text,"session_id":A})
}

fn state(cx: &mut TestAppContext, agent: &Agent, status: &str) {
    std::thread::sleep(Duration::from_millis(60));
    agent
        .session
        .process_probe_output(format!("\x1b]7501;state={status}\x07").as_bytes());
    agent.session.clear_bell();
    cx.run_until_parked();
}

#[test]
fn stopped_uses_the_current_conversation_and_never_types() {
    for program in ["codex", "claude"] {
        with_agent(program, |cx, window, agent| {
            let review = || report(&agent, "review", "Check the diff");
            assert_eq!(ask(cx, window, 20, review())["ok"], false);
            start(cx, window, &agent, program);
            state(cx, &agent, "done");
            let before = agent.session.input_rev();
            let reply = ask(cx, window, 20, review());
            assert_eq!(reply["ok"], true, "{reply}");
            for command in agent.described_by() {
                let pane = agent.described(cx, window, command);
                assert_eq!(pane["your_move"], true, "{pane}");
                assert_eq!(pane["decision"]["kind"], "review");
                assert_eq!(pane["decision"]["text"], "Check the diff");
            }
            assert_eq!(agent.session.input_rev(), before);
            agent.enter(program, B);
            assert_eq!(ask(cx, window, 20, review())["ok"], false);
            agent.learn(cx, window, B);
            let attention = ask(cx, window, 12, json!({"cmd":"attention"}));
            assert_eq!(attention["result"]["attention"], json!([]));
        });
    }
}

#[test]
fn a_failed_relaunch_removes_the_previous_review_from_the_sidebar() {
    with_agent("codex", |cx, window, agent| {
        start(cx, window, &agent, "codex");
        state(cx, &agent, "done");
        let review = report(&agent, "review", "Check the diff");
        assert_eq!(ask(cx, window, 20, review)["ok"], true);
        window
            .update(cx, |app, _, cx| {
                assert!(app.reports[&agent.pane].shown);
                app.reset_terminal_runtime(agent.pane);
                app.show_failed_launch(agent.pane, "Launch failed".into(), cx);
                assert!(!app.reports.contains_key(&agent.pane));
            })
            .unwrap();
    });
}

#[test]
fn stopped_appears_after_work_and_a_new_turn_or_accepted_input_clears_it() {
    with_agent("codex", |cx, window, agent| {
        start(cx, window, &agent, "codex");
        let attention = |cx: &mut TestAppContext| {
            ask(cx, window, 12, json!({"cmd":"attention"}))["result"]["attention"].clone()
        };
        let set = |cx: &mut TestAppContext, kind| {
            let answer = ask(cx, window, 20, report(&agent, kind, "Use the branch"));
            assert_eq!(answer["ok"], true, "{answer}");
        };
        state(cx, &agent, "working");
        set(cx, "question");
        assert_eq!(attention(cx), json!([]));
        state(cx, &agent, "done");
        assert_eq!(attention(cx)[0]["kind"], "reported_question");
        set(cx, "waiting");
        assert_eq!(attention(cx), json!([]));
        set(cx, "review");
        assert_eq!(attention(cx)[0]["text"], "Use the branch");
        agent.session.hold_input();
        assert!(agent.session.viewer_pasted("refused").is_err());
        agent.session.resume_input();
        assert_eq!(attention(cx)[0]["kind"], "reported_review");
        agent.session.viewer_pasted("accepted").unwrap();
        assert_eq!(attention(cx), json!([]));
        set(cx, "review");
        state(cx, &agent, "working");
        state(cx, &agent, "done");
        assert_eq!(attention(cx), json!([]));
        set(cx, "review");
        agent
            .session
            .process_probe_output(b"\x1b]7501;state=working\x07");
        state(cx, &agent, "done");
        assert_eq!(attention(cx), json!([]));
        set(cx, "question");
        agent
            .session
            .control_write(muxel_terminal::ControlInput::Paste("next".into()))
            .ready()
            .unwrap()
            .unwrap();
        assert_eq!(attention(cx), json!([]));
    });
}

#[test]
fn stopped_cannot_hide_a_card_or_replace_a_line_on_a_refused_request() {
    with_agent("codex", |cx, window, agent| {
        start(cx, window, &agent, "codex");
        state(cx, &agent, "done");
        let write = |cx: &mut TestAppContext, kind, text: &str| {
            ask(cx, window, 20, report(&agent, kind, text))["ok"].clone()
        };
        assert_eq!(write(cx, "question", "Which change?"), true);
        assert_eq!(write(cx, "done", "one\ntwo"), false);
        assert_eq!(write(cx, "done", &"x".repeat(201)), false);
        let attention = |cx: &mut TestAppContext| {
            ask(cx, window, 12, json!({"cmd":"attention"}))["result"]["attention"].clone()
        };
        assert_eq!(attention(cx)[0]["text"], "Which change?");
        assert_eq!(write(cx, "done", "Finished"), true);
        state(cx, &agent, "blocked:kind=permission");
        assert_eq!(attention(cx)[0]["kind"], "question");
        // No tick has replaced the grey "done" line yet.
        window
            .update(cx, |app, window, cx| {
                app.active_instance = None;
                app.focus_attention(window, cx);
                assert_eq!(app.active_instance, Some(agent.pane));
            })
            .unwrap();
        window
            .update(cx, |app, _, _| app.settings.control_enabled = false)
            .unwrap();
        assert_eq!(write(cx, "review", "No"), false);
    });
}

#[test]
fn waiting_overrides_a_written_question_until_cleared() {
    with_agent("codex", |cx, window, agent| {
        start(cx, window, &agent, "codex");
        agent.session.mark_turn_submitted();
        agent.session.process_probe_output(
            "\x1b[2J\x1b[H\x1b]7501;state=working\x07› Review\r\n• Publish?\r\n\r\n›\r\n  ? for shortcuts".as_bytes(),
        );
        state(cx, &agent, "done");
        let status = |cx: &mut TestAppContext| {
            ask(cx, window, 1, json!({"cmd":"status","agent":agent.pane}))["result"].clone()
        };
        let waiting = |cx: &TestAppContext| {
            window
                .read_with(cx, |app, _| {
                    let pid = app.workspace.instance(agent.pane).unwrap().project_id;
                    app.sidebar_project(pid)
                        .panes
                        .iter()
                        .find(|row| row.id == agent.pane)
                        .unwrap()
                        .waiting
                })
                .unwrap()
        };
        assert_eq!(status(cx)["asks"], "Publish?");
        let reply = ask(
            cx,
            window,
            20,
            report(&agent, "waiting", "Build is running"),
        );
        assert_eq!(reply["ok"], true, "{reply}");
        let pane = status(cx);
        assert_eq!(pane["asks"], "Publish?");
        assert_eq!(pane["your_move"], false);
        assert_eq!(pane["decision"]["source"], "agent");
        assert!(!waiting(cx));
        assert_eq!(ask(cx, window, 20, report(&agent, "clear", ""))["ok"], true);
        assert!(waiting(cx));
        assert_eq!(status(cx)["decision"]["source"], "reply");
    });
}
