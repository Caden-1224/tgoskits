//! Bounded UTF-8 line protocol. A completed command borrows the line until consumed.

pub(crate) const LINE_LIMIT: usize = 128;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Command<'a> {
    Help,
    #[cfg(feature = "p4-demo-console")]
    Demo(&'a str),
    #[cfg(all(feature = "p4-demo-console", not(feature = "p4-uart-bench")))]
    DmaTest,
    #[cfg(all(feature = "p4-demo-console", not(feature = "p4-uart-bench")))]
    SdInfo,
    #[cfg(all(feature = "p4-demo-console", not(feature = "p4-uart-bench")))]
    Io {
        mode: IoMode,
        timeout_probe: bool,
    },
    #[cfg(all(feature = "p4-demo-console", not(feature = "p4-uart-bench")))]
    SdRead {
        lba: u64,
        count: u8,
        withhold_irq: bool,
    },
    #[cfg(feature = "p4-demo-console")]
    Watch(u8),
    #[cfg(feature = "p4-demo-console")]
    Alarm(u8),
    #[cfg(all(
        feature = "p4-demo-console",
        feature = "smp",
        not(feature = "p4-uart-bench")
    ))]
    Experiment(&'a str),
    #[cfg(feature = "p4-uart-bench")]
    Bench(&'a str),
    Echo(&'a str),
    Error(&'static str),
}

#[cfg(all(feature = "p4-demo-console", not(feature = "p4-uart-bench")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IoMode {
    Idle,
    Cpu,
    Gdma,
}

#[cfg(all(
    any(target_arch = "riscv32", test),
    feature = "p4-demo-console",
    not(feature = "p4-uart-bench")
))]
impl IoMode {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Cpu => "cpu",
            Self::Gdma => "gdma",
        }
    }
}

pub(crate) struct Line {
    bytes: [u8; LINE_LIMIT],
    len: usize,
    pending_cr: bool,
    overlong: bool,
}

impl Line {
    pub(crate) const fn new() -> Self {
        Self {
            bytes: [0; LINE_LIMIT],
            len: 0,
            pending_cr: false,
            overlong: false,
        }
    }

    pub(crate) fn push(&mut self, byte: u8) -> Option<Command<'_>> {
        if byte == b'\n' {
            self.pending_cr = false;
            let len = core::mem::take(&mut self.len);
            return Some(if core::mem::take(&mut self.overlong) {
                Command::Error("LINE_TOO_LONG")
            } else {
                parse(&self.bytes[..len])
            });
        }

        // Hold a trailing CR out of the buffer until we know whether it is part of CRLF.
        if self.pending_cr {
            self.append(b'\r');
        }
        self.pending_cr = byte == b'\r';
        if !self.pending_cr {
            self.append(byte);
        }
        None
    }

    pub(crate) fn reset(&mut self) {
        self.len = 0;
        self.pending_cr = false;
        self.overlong = false;
    }

    fn append(&mut self, byte: u8) {
        if self.len == self.bytes.len() {
            self.overlong = true;
        } else {
            self.bytes[self.len] = byte;
            self.len += 1;
        }
    }
}

fn parse(bytes: &[u8]) -> Command<'_> {
    let Ok(line) = core::str::from_utf8(bytes) else {
        return Command::Error("INVALID_UTF8");
    };
    let line = line.trim();
    let (verb, arg) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    match (verb, arg.trim()) {
        ("", _) => Command::Error("EMPTY_COMMAND"),
        ("help", "") => Command::Help,
        ("help", _) => Command::Error("UNEXPECTED_ARGUMENT"),
        #[cfg(feature = "p4-demo-console")]
        (verb @ ("status" | "freertos" | "timing" | "timer" | "wake" | "stop"), "") => {
            Command::Demo(verb)
        }
        #[cfg(feature = "p4-demo-console")]
        ("watch", "") => Command::Watch(5),
        #[cfg(all(feature = "p4-demo-console", not(feature = "p4-uart-bench")))]
        ("dma", "test") => Command::DmaTest,
        #[cfg(all(feature = "p4-demo-console", not(feature = "p4-uart-bench")))]
        ("sd", "info") => Command::SdInfo,
        #[cfg(all(feature = "p4-demo-console", not(feature = "p4-uart-bench")))]
        ("sd", arg) => parse_sd_read(arg),
        #[cfg(all(feature = "p4-demo-console", not(feature = "p4-uart-bench")))]
        ("io", arg) => {
            let (mode, timeout_probe) = match arg {
                "run idle" => (IoMode::Idle, false),
                "run cpu" => (IoMode::Cpu, false),
                "run gdma" => (IoMode::Gdma, false),
                "test-timeout" => (IoMode::Gdma, true),
                _ => return Command::Error("USE io run idle|cpu|gdma | io test-timeout"),
            };
            Command::Io {
                mode,
                timeout_probe,
            }
        }
        #[cfg(feature = "p4-demo-console")]
        ("watch", arg) => match arg.parse() {
            Ok(n @ 1..=10) => Command::Watch(n),
            _ => Command::Error("USE watch 1..10"),
        },
        #[cfg(feature = "p4-demo-console")]
        ("timer", arg) => match arg.parse() {
            Ok(n @ 1..=60) => Command::Alarm(n),
            _ => Command::Error("USE timer 1..60"),
        },
        #[cfg(all(
            feature = "p4-demo-console",
            feature = "smp",
            not(feature = "p4-uart-bench")
        ))]
        ("devices" | "tasks", "") | ("exp" | "load", _) => Command::Experiment(line),
        #[cfg(feature = "p4-uart-bench")]
        ("bench", "") => Command::Error("USE_BENCH_START_OR_REPORT"),
        #[cfg(feature = "p4-uart-bench")]
        ("bench", arg) => Command::Bench(arg),
        ("echo", "") => Command::Error("EMPTY_ECHO"),
        ("echo", text) => Command::Echo(text),
        _ => Command::Error("UNKNOWN_COMMAND"),
    }
}

#[cfg(all(feature = "p4-demo-console", not(feature = "p4-uart-bench")))]
fn parse_sd_read(arg: &str) -> Command<'_> {
    let invalid =
        Command::Error("USE sd info | sd read <lba> <count> | sd test-timeout <lba> <count>");
    let mut words = arg.split_ascii_whitespace();
    let withhold_irq = match words.next() {
        Some("read") => false,
        Some("test-timeout") => true,
        _ => return invalid,
    };
    match (
        words.next().and_then(|s| s.parse().ok()),
        words.next().and_then(|s| s.parse().ok()),
        words.next(),
    ) {
        (Some(lba), Some(count @ 1..=4), None) => Command::SdRead {
            lba,
            count,
            withhold_irq,
        },
        _ => invalid,
    }
}

#[cfg(test)]
mod tests {
    #[cfg(all(feature = "p4-demo-console", not(feature = "p4-uart-bench")))]
    #[test]
    fn io_requires_a_known_mode_and_exact_arguments() {
        for mode in [IoMode::Idle, IoMode::Cpu, IoMode::Gdma] {
            let input = format!("io run {}", mode.label());
            assert_eq!(
                parse(input.as_bytes()),
                Command::Io {
                    mode,
                    timeout_probe: false
                }
            );
        }
        assert_eq!(
            parse(b"io test-timeout"),
            Command::Io {
                mode: IoMode::Gdma,
                timeout_probe: true
            }
        );
        assert!(matches!(parse(b"io run gdma extra"), Command::Error(_)));
    }

    use super::*;

    #[test]
    fn pasted_utf8_and_exact_limit_exclude_crlf() {
        let mut line = Line::new();
        let mut input = [b'a'; LINE_LIMIT];
        input[..5].copy_from_slice(b"echo ");
        input[LINE_LIMIT - 4..].copy_from_slice("醒!".as_bytes());
        for byte in input.into_iter().chain([b'\r']) {
            assert_eq!(line.push(byte), None);
        }
        let text = core::str::from_utf8(&input[5..]).unwrap();
        assert_eq!(line.push(b'\n'), Some(Command::Echo(text)));
    }

    #[cfg(feature = "p4-demo-console")]
    #[test]
    fn demo_command_requires_a_whole_line_without_arguments() {
        let mut line = Line::new();
        for &byte in b"freertos\r" {
            assert_eq!(line.push(byte), None);
        }
        assert_eq!(line.push(b'\n'), Some(Command::Demo("freertos")));
        assert_eq!(parse(b"freertos extra"), Command::Error("UNKNOWN_COMMAND"));
        assert_eq!(parse(b"watch"), Command::Watch(5));
        assert_eq!(parse(b"watch 10"), Command::Watch(10));
        assert_eq!(parse(b"timer"), Command::Demo("timer"));
        assert_eq!(parse(b"timer 3"), Command::Alarm(3));
        assert_eq!(parse(b"stop"), Command::Demo("stop"));
        for invalid in ["watch 0", "watch 11", "timer 61", "timer -1", "timer 3 x"] {
            assert!(matches!(parse(invalid.as_bytes()), Command::Error(_)));
        }
    }

    #[test]
    fn overflow_reset_recovers_on_the_next_complete_line() {
        let mut line = Line::new();
        for &byte in b"echo partial" {
            assert_eq!(line.push(byte), None);
        }
        line.reset();
        for &byte in b"help\r\n" {
            if byte == b'\n' {
                assert_eq!(line.push(byte), Some(Command::Help));
            } else {
                assert_eq!(line.push(byte), None);
            }
        }
    }

    #[test]
    fn bad_lines_recover_at_next_newline() {
        let mut line = Line::new();
        for (input, reason) in [
            (&[b'x'; LINE_LIMIT + 1][..], "LINE_TOO_LONG"),
            (&b"echo \xff"[..], "INVALID_UTF8"),
            (&b"echo   "[..], "EMPTY_ECHO"),
            (&b""[..], "EMPTY_COMMAND"),
            (&b"other"[..], "UNKNOWN_COMMAND"),
        ] {
            for &byte in input {
                assert_eq!(line.push(byte), None);
            }
            assert_eq!(line.push(b'\n'), Some(Command::Error(reason)));
            for byte in b"help" {
                assert_eq!(line.push(*byte), None);
            }
            assert_eq!(line.push(b'\n'), Some(Command::Help));
        }
    }

    #[cfg(all(
        feature = "p4-demo-console",
        feature = "smp",
        not(feature = "p4-uart-bench")
    ))]
    #[test]
    fn fragmented_load_and_control_frames_stay_separate() {
        let mut line = Line::new();
        for (fragment, expected) in [
            ("exp start burst\r", None),
            ("\n", Some(Command::Experiment("exp start burst"))),
            ("lo", None),
            ("ad 3 004\n", Some(Command::Experiment("load 3 004"))),
            ("stop\n", Some(Command::Demo("stop"))),
            ("devices extra\n", Some(Command::Error("UNKNOWN_COMMAND"))),
            ("tasks\n", Some(Command::Experiment("tasks"))),
        ] {
            for (i, byte) in fragment.bytes().enumerate() {
                let command = line.push(byte);
                if i + 1 == fragment.len() {
                    assert_eq!(command, expected);
                } else {
                    assert_eq!(command, None);
                }
            }
        }
    }

    #[cfg(all(feature = "p4-demo-console", not(feature = "p4-uart-bench")))]
    #[test]
    fn sd_commands_accept_only_bounded_read_only_operations() {
        assert_eq!(parse(b"sd info"), Command::SdInfo);
        assert_eq!(
            parse(b"sd read 0 1"),
            Command::SdRead {
                lba: 0,
                count: 1,
                withhold_irq: false
            }
        );
        assert_eq!(
            parse(b"sd test-timeout 5 4"),
            Command::SdRead {
                lba: 5,
                count: 4,
                withhold_irq: true
            }
        );
        for line in [
            b"sd info extra".as_slice(),
            b"sd read 0 0",
            b"sd read 0 5",
            b"sd read 18446744073709551616 1",
            b"sd read 0 1 extra",
            b"sd write 0",
            b"sd erase 0",
            b"sd",
        ] {
            assert!(matches!(parse(line), Command::Error(_)));
        }
    }

    #[cfg(feature = "p4-uart-bench")]
    #[test]
    fn bench_commands_keep_start_and_report_arguments() {
        assert_eq!(parse(b"bench start idle"), Command::Bench("start idle"));
        assert_eq!(parse(b"bench start steady"), Command::Bench("start steady"));
        assert_eq!(parse(b"bench start burst"), Command::Bench("start burst"));
        assert_eq!(parse(b"bench report"), Command::Bench("report"));
        assert_eq!(parse(b"bench"), Command::Error("USE_BENCH_START_OR_REPORT"));
    }
}
