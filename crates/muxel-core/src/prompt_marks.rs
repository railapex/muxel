//! OSC 133 prompt and command-start marks for interactive Windows PowerShell.

macro_rules! prompt_status {
    ($status:literal) => {
        concat!("muxel=", $status)
    };
}

/// The final prompt mark when PowerShell finds work, unread keys, or cannot
/// complete its checks. This comes after any marks printed by a prompt theme.
pub const BUSY_MARK: &str = concat!("133;B;", prompt_status!("busy"));

/// The wrapper's final prompt mark when all checks found the shell idle.
/// A plain prompt mark can come from the theme before these checks finish.
pub const IDLE_MARK: &str = concat!("133;B;", prompt_status!("idle"));

// This runs after profiles and calls the user's prompt with the original `$?`.
// The A and B marks go around that prompt's result. A running job, event
// subscriber, extra runspace, nested prompt or unread console key keeps B busy.
// Stop turns a nonterminating check failure into a caught error, leaving B busy.
//
// The console check cannot see lines already buffered by PSReadLine, or a
// transient prompt redrawn from Enter. At each prompt, wrap the current line
// reader so it emits C as soon as it returns a line. Capture the reader in a
// closure so another hook can chain it without recursion. With no line-reader
// function, the console check still covers the host's own reader.
const POWERSHELL_WRAP: &str = concat!(
    "$global:__muxel_prompt = $function:prompt; ",
    "function global:prompt { ",
    "$ok = $global:?; $e = [char]27; ",
    "if (-not $ok) { Write-Error muxel -ErrorAction Ignore }; ",
    "$text = & $global:__muxel_prompt; ",
    "$busy = $true; ",
    "try { ",
    "$read = $function:PSConsoleHostReadLine; ",
    "if ($read -and -not [object]::ReferenceEquals($read, $global:__muxel_readline)) { ",
    "Set-Item Function:global:PSConsoleHostReadLine (& { param($line) { ",
    "[System.Diagnostics.DebuggerHidden()] param() ",
    "$ok = $?; if (-not $ok) { Write-Error muxel -ErrorAction Ignore }; ",
    "$typed = & $line; [Console]::Write(\"$([char]27)]133;C$([char]27)\\\"); $typed ",
    "}.GetNewClosure() } $read) -ErrorAction Stop; ",
    "$global:__muxel_readline = $function:PSConsoleHostReadLine }; ",
    "$busy = -not ($NestedPromptLevel -eq 0 -and ",
    "-not (Get-Job -ErrorAction Stop | Where-Object { $_.State -notin 'Completed', 'Failed', 'Stopped' }) -and ",
    "-not (Get-EventSubscriber -Force -ErrorAction Stop) -and ",
    "@(Get-Runspace -ErrorAction Stop).Count -eq 1 -and ",
    "-not [Console]::KeyAvailable) } catch { }; ",
    "\"$e]133;A$e\\\" + $text + \"$e]133;B;$(if ($busy) { '",
    prompt_status!("busy"),
    "' } else { '",
    prompt_status!("idle"),
    "' })$e\\\" }",
);

/// Arguments to append for an interactive PowerShell prompt. Exact argv,
/// script, command and unknown argument forms keep their original arguments.
pub fn for_launch(program: &str, args: &[String], literal_argv: bool) -> Option<Vec<String>> {
    if literal_argv {
        return None;
    }
    let leaf = program
        .trim()
        .rsplit(['/', '\\'])
        .next()?
        .to_ascii_lowercase();
    if !matches!(
        leaf.strip_suffix(".exe").unwrap_or(&leaf),
        "powershell" | "pwsh"
    ) {
        return None;
    }
    let mut rest = args.iter().map(|arg| arg.to_ascii_lowercase());
    let mut no_exit = false;
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "-executionpolicy" | "-ep" | "-ex" | "-exec" => {
                rest.next()?;
            }
            "-noexit" | "-noe" => no_exit = true,
            "-nologo" | "-nol" | "-noprofile" | "-nop" | "-mta" | "-sta" | "-login" | "-l"
            | "-interactive" | "-i" => {}
            _ => return None,
        }
    }
    let mut added = Vec::new();
    if !no_exit {
        added.push("-NoExit".into());
    }
    added.push("-EncodedCommand".into());
    added.push(crate::winshell::encoded_command(POWERSHELL_WRAP));
    Some(added)
}

#[cfg(test)]
mod tests {
    use super::for_launch;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|arg| arg.to_string()).collect()
    }

    #[test]
    fn interactive_powershell_launches_append_prompt_marks() {
        for program in [
            "powershell.exe",
            "pwsh",
            r"C:\Program Files\PowerShell\7\PWSH.EXE",
            "C:/Windows/System32/WindowsPowerShell/v1.0/powershell.exe",
        ] {
            let added = for_launch(program, &[], false).expect("interactive PowerShell");
            assert_eq!(&added[..2], &["-NoExit", "-EncodedCommand"]);
            assert_eq!(added.len(), 3);
        }
        for switch in [
            "-NoLogo",
            "-NoL",
            "-NoProfile",
            "-NoP",
            "-Mta",
            "-Sta",
            "-Login",
            "-L",
            "-Interactive",
            "-I",
        ] {
            let added = for_launch("pwsh", &args(&[switch]), false).expect(switch);
            assert_eq!(&added[..2], &["-NoExit", "-EncodedCommand"]);
        }
        for switch in ["-ExecutionPolicy", "-Ep", "-Ex", "-Exec"] {
            let added =
                for_launch("pwsh", &args(&[switch, "Bypass", "-NoP"]), false).expect(switch);
            assert_eq!(&added[..2], &["-NoExit", "-EncodedCommand"]);
        }
        for switch in ["-NoExit", "-NoE"] {
            let added = for_launch("pwsh", &args(&[switch]), false).expect(switch);
            assert_eq!(added[0], "-EncodedCommand");
            assert_eq!(added.len(), 2);
        }
    }

    #[test]
    fn powershell_scripted_and_exact_launches_keep_their_argv() {
        for scripted in [
            &["-Command", "Get-Date"][..],
            &["-c", "dir"],
            &["-File", "setup.ps1"],
            &["-EncodedCommand", "AAAA"],
            &["script.ps1"],
            &["-NoExit", "-Command", "Import-Module x"],
            &["-NonInteractive"],
            &["-ExecutionPolicy"],
        ] {
            assert_eq!(
                for_launch("pwsh", &args(scripted), false),
                None,
                "{scripted:?}"
            );
        }
        assert_eq!(for_launch("pwsh", &[], true), None);
        assert_eq!(
            for_launch("powershell.exe", &args(&["-NoLogo"]), true),
            None
        );
    }

    #[test]
    fn other_programs_are_not_marked() {
        for program in [
            "cmd.exe",
            "bash.exe",
            "ssh",
            "wsl.exe",
            "codex.cmd",
            "python",
            "",
        ] {
            assert_eq!(for_launch(program, &[], false), None, "{program}");
        }
    }
}
