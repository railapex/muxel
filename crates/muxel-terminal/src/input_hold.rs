//! Launch-local input cancellation and bounded OSC 133 shell evidence.

use muxel_core::prompt_marks::{BUSY_MARK, IDLE_MARK};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(windows)]
use std::time::Instant;

#[derive(Default)]
pub(crate) struct InputGate(AtomicU64);

impl InputGate {
    pub fn epoch(&self) -> u64 {
        self.0.load(Ordering::Acquire) >> 1
    }

    pub fn accepts(&self, epoch: u64) -> bool {
        self.0.load(Ordering::Acquire) == epoch << 1
    }

    pub fn hold(&self) {
        self.0
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                Some(state.wrapping_add(2) | 1)
            })
            .expect("input gate update always succeeds");
    }

    pub fn resume(&self) {
        self.0.fetch_and(!1, Ordering::AcqRel);
    }
}

/// A coherent prompt observation and revision for close admission and expiry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShellCloseReading {
    pub idle: bool,
    pub marks: u64,
    #[cfg(windows)]
    pub(crate) observed: Option<Instant>,
}

#[derive(Default)]
pub(super) struct ShellPrompt {
    reading: Mutex<ShellCloseReading>,
    wrapped_powershell: bool,
}

impl ShellPrompt {
    pub fn new(wrapped_powershell: bool) -> Self {
        Self {
            wrapped_powershell,
            ..Self::default()
        }
    }

    pub fn at_prompt(&self) -> bool {
        self.reading().idle
    }

    pub fn reading(&self) -> ShellCloseReading {
        *self.reading.lock()
    }

    /// Queue the input before publishing the submission, while excluding a
    /// racing output mark. `send` must queue bytes without doing PTY I/O.
    pub fn write(
        &self,
        bytes: &[u8],
        send: impl FnOnce() -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        if !bytes.iter().any(|&byte| matches!(byte, b'\r' | b'\n')) {
            return send();
        }
        let mut reading = self.reading.lock();
        send()?;
        Self::set_idle(&mut reading, false);
        Ok(())
    }

    #[cfg(test)]
    fn submitted(&self, bytes: &[u8]) {
        self.write(bytes, || Ok(())).unwrap();
    }

    fn observe(&self, mark: Option<PromptMark>, marks: u64, partial: bool) {
        let partial = partial && self.wrapped_powershell;
        if mark.is_none() && !partial {
            return;
        }
        let mut reading = self.reading.lock();
        let idle = !partial
            && match mark {
                Some(PromptMark::WrappedIdle) => true,
                Some(PromptMark::Prompt) => !self.wrapped_powershell,
                Some(PromptMark::WrappedBusy | PromptMark::Other) | None => false,
            };
        Self::set_idle(&mut reading, idle);
        reading.marks = reading.marks.wrapping_add(marks);
    }

    fn set_idle(reading: &mut ShellCloseReading, idle: bool) {
        reading.idle = idle;
        #[cfg(windows)]
        {
            reading.observed = Some(Instant::now());
        }
    }
}

enum PromptMark {
    Prompt,
    WrappedIdle,
    WrappedBusy,
    Other,
}

const MARK_PREFIX_LEN: usize = if BUSY_MARK.len() > IDLE_MARK.len() {
    BUSY_MARK.len()
} else {
    IDLE_MARK.len()
};

#[derive(Default)]
enum State {
    #[default]
    Ground,
    Escape,
    Osc {
        prefix: [u8; MARK_PREFIX_LEN],
        len: usize,
        escaped: bool,
    },
    String {
        escaped: bool,
    },
}

/// Keeps only the bytes needed to recognize the wrapper's final prompt marks.
#[derive(Default)]
pub(super) struct ShellMarks {
    state: State,
}

impl ShellMarks {
    pub fn advance(&mut self, bytes: &[u8], prompt: &ShellPrompt) {
        let mut marks = 0u64;
        let mut last = None;
        for &byte in bytes {
            let state = std::mem::take(&mut self.state);
            self.state = match state {
                State::Ground => {
                    if byte == 0x1b {
                        State::Escape
                    } else {
                        State::Ground
                    }
                }
                State::Escape => Self::escape(byte),
                State::String { escaped } => {
                    if matches!(byte, 0x18 | 0x1a) || (escaped && byte == b'\\') {
                        State::Ground
                    } else {
                        State::String {
                            escaped: byte == 0x1b,
                        }
                    }
                }
                State::Osc {
                    mut prefix,
                    mut len,
                    escaped,
                } => {
                    if matches!(byte, 0x18 | 0x1a) {
                        State::Ground
                    } else if (!escaped && byte == 0x07) || (escaped && byte == b'\\') {
                        if len >= 5 && &prefix[..4] == b"133;" {
                            let valid = len == 5 || prefix[5] == b';';
                            let mark = if len == IDLE_MARK.len()
                                && prefix.starts_with(IDLE_MARK.as_bytes())
                            {
                                PromptMark::WrappedIdle
                            } else if len == BUSY_MARK.len()
                                && prefix.starts_with(BUSY_MARK.as_bytes())
                            {
                                PromptMark::WrappedBusy
                            } else if valid && matches!(prefix[4], b'A' | b'B') {
                                PromptMark::Prompt
                            } else {
                                PromptMark::Other
                            };
                            last = Some(mark);
                            marks = marks.wrapping_add(1);
                        }
                        State::Ground
                    } else if escaped {
                        Self::escape(byte)
                    } else if byte == 0x1b {
                        State::Osc {
                            prefix,
                            len,
                            escaped: true,
                        }
                    } else {
                        if len < prefix.len() {
                            prefix[len] = byte;
                        }
                        len = len.saturating_add(1);
                        State::Osc {
                            prefix,
                            len,
                            escaped: false,
                        }
                    }
                }
            };
        }
        // A split read can end in the command-start mark while PowerShell
        // has already begun the command. Withdraw idle without counting a
        // completed mark until its terminator arrives.
        let partial = matches!(
            &self.state,
            State::Osc { prefix, len, .. } if *len >= 4 && &prefix[..4] == b"133;"
        );
        prompt.observe(last, marks, partial);
    }

    fn escape(byte: u8) -> State {
        match byte {
            b']' => State::Osc {
                prefix: [0; MARK_PREFIX_LEN],
                len: 0,
                escaped: false,
            },
            b'P' | b'X' | b'^' | b'_' => State::String { escaped: false },
            0x1b => State::Escape,
            // C0 controls execute without leaving VTE's Escape state.
            0x00..=0x17 | 0x19 | 0x1c..=0x1f | 0x7f..=0xff => State::Escape,
            _ => State::Ground,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{InputGate, ShellMarks, ShellPrompt};

    #[test]
    fn hold_changes_the_epoch_and_resume_only_clears_the_hold() {
        let gate = InputGate::default();
        let queued = gate.epoch();
        assert!(gate.accepts(queued));
        gate.hold();
        assert!(!gate.accepts(queued));
        assert!(!gate.accepts(gate.epoch()));
        gate.resume();
        assert!(!gate.accepts(queued));
        assert!(gate.accepts(gate.epoch()));
    }

    #[test]
    fn windows_shell_without_osc133_asks() {
        let prompt = ShellPrompt::default();
        let mut marks = ShellMarks::default();
        marks.advance(b"PS C:\\> ", &prompt);
        assert!(!prompt.at_prompt());
    }

    #[test]
    fn shell_marks_survive_every_read_split_and_both_terminators() {
        for bytes in [b"\x1b]133;A\x07".as_slice(), b"\x1b]133;B;aid=1\x1b\\"] {
            for split in 0..=bytes.len() {
                let prompt = ShellPrompt::default();
                let mut marks = ShellMarks::default();
                marks.advance(&bytes[..split], &prompt);
                marks.advance(&bytes[split..], &prompt);
                assert!(prompt.at_prompt(), "split {split}");
                assert_eq!(prompt.reading().marks, 1, "one complete mark per split");
                prompt.submitted(b"command\r");
                assert!(!prompt.at_prompt());
                marks.advance(bytes, &prompt);
                assert!(prompt.at_prompt());
                marks.advance(b"\x1b]133;C\x07", &prompt);
                assert!(!prompt.at_prompt());
                marks.advance(bytes, &prompt);
                marks.advance(b"\x1b]133;D;0\x07", &prompt);
                assert!(!prompt.at_prompt());
            }
        }
    }

    #[test]
    fn wrapped_powershell_waits_for_its_final_mark_and_revokes_partial_command_start() {
        let prompt = ShellPrompt::new(true);
        let mut marks = ShellMarks::default();
        marks.advance(b"\x1b]133;A\x1b\\PS> \x1b]133;B;aid=profile\x07", &prompt);
        assert!(
            !prompt.reading().idle,
            "a theme's end mark precedes the wrapper's checks"
        );
        marks.advance(b"\x1b]133;B;muxel=busy\x1b\\", &prompt);
        assert!(
            !prompt.reading().idle,
            "the wrapper found work in the shell"
        );

        marks.advance(b"\x1b]133;A\x07\x1b]133;B;muxel=idle\x1b", &prompt);
        assert!(!prompt.reading().idle, "the wrapper's mark is incomplete");
        marks.advance(b"\\", &prompt);
        let ready = prompt.reading();
        assert!(ready.idle, "the wrapper finished its idle checks");

        marks.advance(b"\x1b]133;C", &prompt);
        assert!(!prompt.reading().idle, "a command can start across reads");
        assert_eq!(prompt.reading().marks, ready.marks);
        marks.advance(b"\x07", &prompt);
        assert!(!prompt.reading().idle);
        assert_eq!(prompt.reading().marks, ready.marks + 1);
    }

    #[test]
    fn shell_marks_reject_lookalikes_cancellation_and_nested_strings() {
        for bytes in [
            b"\x1b]133;Afoo\x07".as_slice(),
            b"\x1b]133;Z\x07",
            b"\x1b]133;A\x18\x07",
            b"\x1b]133;A\x1a\x07",
            b"\x1b]133;A\x1b\x07",
            b"\x1b]1333;A\x07",
            b"\x1b]2;133;A\x07",
            b"133;A",
            b"\x1bP\x1b]133;A\x07\x1b\\",
            b"\x1b_\x1b]133;A\x07\x1b\\",
        ] {
            let prompt = ShellPrompt::default();
            let mut marks = ShellMarks::default();
            marks.advance(bytes, &prompt);
            assert!(!prompt.at_prompt(), "{bytes:?}");
        }
    }

    #[test]
    fn shell_prompt_observation_ignores_paint_synchronization_and_bounds_payloads() {
        let prompt = ShellPrompt::default();
        let mut marks = ShellMarks::default();
        marks.advance(b"\x1b[?2026h\x1b]133;A\x07", &prompt);
        assert!(prompt.at_prompt());
        prompt.submitted(b"draft");
        assert!(prompt.at_prompt());
        marks.advance(b"\x1b]133;C;", &prompt);
        for _ in 0..100_000 {
            marks.advance(b"x", &prompt);
        }
        marks.advance(b"\x07", &prompt);
        assert!(!prompt.at_prompt());
        marks.advance(b"\x1b]133;B\x1b\\\x1b[?2026l", &prompt);
        assert!(prompt.at_prompt());
        assert!(
            !ShellPrompt::default().at_prompt(),
            "a new launch has no shell evidence"
        );
    }
}
