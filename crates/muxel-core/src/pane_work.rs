//! Interpret the work that closing a terminal could interrupt.

use crate::AgentActivityState;
use crate::control::AgentState;
use crate::recoverable_close::{CloseEvidence, PromptLine, ShellReading};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Report {
    pub level: AgentActivityState,
    pub source: CloseEvidence,
    pub attributable: bool,
    pub background: bool,
    pub booting: bool,
    pub restoring: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShellFacts {
    pub reading: ShellReading,
    /// A command-start mark or a submission at the wrapper's verified prompt.
    pub command_started: bool,
    /// `None` means the process inspection could not establish an answer.
    pub child: Option<bool>,
    /// Only a direct Unix default shell can establish a prompt by foreground ownership.
    pub prompt_by_foreground: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneFacts {
    NotRunning,
    Failed,
    Starting,
    Exited,
    Job,
    Agent(Report),
    Shell(ShellFacts),
}

/// The status, evidence and attribution shared by close admission and expiry.
pub fn close_reading(facts: &PaneFacts) -> (AgentState, CloseEvidence, bool) {
    use AgentState as State;
    use CloseEvidence as Evidence;
    match *facts {
        PaneFacts::NotRunning => (State::NotRunning, Evidence::Process, true),
        PaneFacts::Failed => (State::Failed, Evidence::Process, true),
        PaneFacts::Starting => (State::Starting, Evidence::Process, true),
        PaneFacts::Exited => (State::Exited, Evidence::Process, true),
        PaneFacts::Job => (State::Working, Evidence::Job, true),
        PaneFacts::Agent(report) => agent_work(report),
        PaneFacts::Shell(shell) => shell_work(shell),
    }
}

fn agent_work(report: Report) -> (AgentState, CloseEvidence, bool) {
    use AgentActivityState as Level;
    use AgentState as State;
    use CloseEvidence as Evidence;
    if !report.attributable {
        let state = match report.level {
            Level::Working => State::Working,
            Level::Blocked => State::Blocked,
            _ => State::Idle,
        };
        return (state, Evidence::Settling, false);
    }
    if report.level == Level::Working && (report.booting || report.restoring) {
        return (State::Idle, Evidence::Quiet, true);
    }
    if report.level != Level::Blocked
        && (report.source == Evidence::Background
            || report.background && matches!(report.level, Level::Idle | Level::Done))
    {
        return (State::Working, Evidence::Background, true);
    }
    let state = match report.level {
        Level::Working => State::Working,
        Level::Blocked => State::Blocked,
        Level::Done => State::Done,
        Level::Idle => State::Idle,
    };
    (state, report.source, true)
}

fn shell_work(shell: ShellFacts) -> (AgentState, CloseEvidence, bool) {
    use AgentState as State;
    use CloseEvidence as Evidence;
    let reading = shell.reading;
    if reading.at_prompt && reading.busy {
        return (State::Working, Evidence::Background, true);
    }
    if shell.command_started && !reading.at_prompt || shell.child == Some(true) {
        return (State::Working, Evidence::Command, true);
    }
    if !(reading.at_prompt || shell.prompt_by_foreground && shell.child == Some(false)) {
        return (State::Idle, Evidence::UnmarkedPrompt, true);
    }
    let evidence = match reading.line {
        PromptLine::Text => Evidence::UnsentLine,
        PromptLine::Unchecked => Evidence::UncheckedLine,
        PromptLine::Empty if shell.child == Some(false) => Evidence::ShellPrompt,
        PromptLine::Empty => Evidence::UncheckedChild,
    };
    (State::Idle, evidence, true)
}

/// A named direct launch that itself runs work. PowerShell still relies on
/// its marks or children because its argument forms can also leave it open.
pub fn is_direct_job(program: Option<&str>, args: &[String]) -> bool {
    let Some(program) = program else { return false };
    let leaf = program
        .trim()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let name = [".exe", ".cmd", ".bat"]
        .iter()
        .find_map(|ext| leaf.strip_suffix(ext))
        .unwrap_or(&leaf);
    match name {
        "" | "pwsh" | "powershell" | "tmux" | "ssh" | "sshpass" | "wsl" => false,
        "cmd" => args
            .iter()
            .find_map(|arg| {
                match arg
                    .strip_prefix('/')
                    .and_then(|flag| flag.chars().next())
                    .map(|letter| letter.to_ascii_lowercase())
                {
                    Some('c' | 'r') => Some(true),
                    Some('k') => Some(false),
                    _ => None,
                }
            })
            .unwrap_or(false),
        "sh" | "bash" | "zsh" | "dash" | "ksh" | "mksh" | "oksh" | "loksh" | "yash" => {
            sh_runs_a_command(args)
        }
        "elvish" => args
            .iter()
            .take_while(|arg| arg.starts_with('-') && arg.as_str() != "--")
            .any(|arg| arg == "-c"),
        "fish" | "nu" | "xonsh" | "csh" | "tcsh" => args
            .iter()
            .take_while(|arg| arg.starts_with('-') && arg.as_str() != "--")
            .any(|arg| {
                matches!(arg.as_str(), "--command" | "--commands")
                    || arg
                        .strip_prefix('-')
                        .is_some_and(|flags| !flags.starts_with('-') && flags.contains('c'))
            }),
        _ => !crate::is_known_agent_program(Some(program)),
    }
}

fn sh_runs_a_command(args: &[String]) -> bool {
    let (mut command, mut stdin) = (false, false);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if matches!(arg.as_str(), "--" | "-") {
            return command || (!stdin && args.next().is_some());
        }
        if let Some(long) = arg.strip_prefix("--") {
            if matches!(long, "rcfile" | "init-file") {
                args.next();
            }
            continue;
        }
        let Some(group) = arg
            .strip_prefix(['-', '+'])
            .filter(|group| !group.is_empty())
        else {
            return command || !stdin;
        };
        if arg.starts_with('-') {
            command |= group.contains('c');
            stdin |= group.contains('s');
        }
        for _ in group.chars().filter(|letter| matches!(letter, 'o' | 'O')) {
            args.next();
        }
    }
    command
}

#[cfg(test)]
mod tests {
    use super::is_direct_job;

    #[test]
    fn other_recognized_posix_shells_distinguish_interactive_and_command_launches() {
        let command = ["-c".to_string(), "exit".to_string()];
        for program in ["mksh", "oksh", "loksh", "yash"] {
            assert!(!is_direct_job(Some(program), &[]), "{program}");
            assert!(is_direct_job(Some(program), &command), "{program} -c");
        }
    }

    #[test]
    fn direct_commands_are_distinguished_from_interactive_shells_and_clients() {
        for (program, args, expected) in [
            (Some("bash"), &["--noprofile", "-lc", "sleep 90"][..], true),
            (Some("/bin/sh"), &["-s", "operand"], false),
            (Some("sh"), &["script.sh"], true),
            (Some("/bin/zsh"), &["-l"], false),
            (Some("pwsh.exe"), &["-Command", "Start-Sleep 90"], false),
            (Some("powershell"), &["-File", "script.ps1"], false),
            (Some("cmd.exe"), &[], false),
            (Some("cmd.exe"), &["/d", "/C", "dir"], true),
            (Some("cmd.exe"), &["/R", "dir"], true),
            (Some("cmd.exe"), &["/K", "echo", "/c"], false),
            (Some("ssh"), &["host"], false),
            (Some("node"), &["server.js"], true),
            (Some("claude"), &[], false),
            (None, &[], false),
        ] {
            let args = args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
            assert_eq!(
                is_direct_job(program, &args),
                expected,
                "{program:?} {args:?}"
            );
        }
    }
}
