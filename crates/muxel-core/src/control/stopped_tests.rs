use super::{CliCommand, parse_cli, request_version};
use serde_json::json;

#[test]
fn stopped_requires_the_conversation_and_keeps_a_literal_line() {
    let parse = |args: &[&str]| parse_cli(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    let CliCommand::Request(request) = parse(&[
        "stopped",
        "pane",
        "review",
        "--session-id",
        "abc",
        "--",
        "--help",
    ])
    .unwrap() else {
        panic!("missing request")
    };
    assert_eq!(request_version(&request), 20);
    assert_eq!(
        serde_json::to_value(request).unwrap(),
        json!({"cmd":"stopped","agent":"pane","kind":"review","text":"--help","session_id":"abc"})
    );
    assert!(parse(&["stopped", "pane", "done"]).is_err());
    assert!(parse(&["stopped", "pane", "finished", "--session-id", "abc"]).is_err());
    assert!(
        parse(&[
            "stopped",
            "pane",
            "waiting",
            "bad\nline",
            "--session-id",
            "abc"
        ])
        .is_err()
    );
    assert!(
        parse(&[
            "stopped",
            "pane",
            "question",
            &"界".repeat(201),
            "--session-id",
            "abc"
        ])
        .is_err()
    );
}
