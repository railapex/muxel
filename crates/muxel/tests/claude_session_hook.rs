//! Claude Code's `SessionStart` hook, through the real binary: which starts leave
//! a record for the pane. No window opens: the hook exits before the app starts.

use serde_json::{Value, json};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

struct Root(PathBuf);

impl Drop for Root {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Run the hook as Claude does when `session` starts, in the background session
/// `job` or in a pane's own process. Returns the session the pane's record names.
fn start(root: &Path, session: &str, source: &str, job: Option<&Path>) -> Option<String> {
    let pane = uuid::Uuid::new_v4().to_string();
    let mut command = Command::new(env!("CARGO_BIN_EXE_muxel"));
    // This test may itself run in a muxel pane, or in a background session.
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("MUXEL_") {
            command.env_remove(key);
        }
    }
    command
        .arg("--claude-session-hook")
        .env("MUXEL_USER_DATA_DIR", root)
        .env("MUXEL_INSTANCE_ID", &pane)
        .env_remove("CLAUDE_JOB_DIR")
        .stdin(Stdio::piped());
    if let Some(job) = job {
        command.env("CLAUDE_JOB_DIR", job);
    }
    let mut hook = command.spawn().expect("run the hook");
    let event = json!({
        "hook_event_name": "SessionStart",
        "source": source,
        "session_id": session,
        "cwd": root,
        "transcript_path": root.join(format!("{session}.jsonl")),
    });
    hook.stdin
        .take()
        .expect("hook input")
        .write_all(event.to_string().as_bytes())
        .expect("send the event");
    assert!(hook.wait().expect("hook status").success());
    let record = root
        .join("data/provider-session-bindings/claude")
        .join(format!("{pane}.json"));
    let record: Value = serde_json::from_slice(&std::fs::read(record).ok()?).expect("a record");
    Some(record["session_id"].as_str()?.to_owned())
}

/// A `/fork` copy starts in a background session and the person stays in the
/// original. `/branch` forks too, in the pane's own process, and moves there.
#[test]
fn a_fork_into_a_background_session_leaves_the_pane_alone() {
    let name = format!("muxel-claude-hook-{}", uuid::Uuid::new_v4());
    let root = Root(std::env::temp_dir().join(name));
    std::fs::create_dir_all(&root.0).unwrap();
    let job = root.0.join("jobs/1a2b3c4d");
    let session = uuid::Uuid::new_v4().to_string();
    let recorded = |source, job| start(&root.0, &session, source, job);
    assert_eq!(recorded("fork", Some(job.as_path())), None);
    assert_eq!(recorded("fork", None), Some(session.clone()));
    assert_eq!(
        recorded("clear", Some(job.as_path())),
        Some(session.clone())
    );
}
