//! Bounded UTF-8 line protocol. A completed command borrows the line until consumed.

pub(crate) const LINE_LIMIT: usize = 128;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Command<'a> {
    Help,
    Probe(&'a str),
    Error(&'static str),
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
        ("probe", "") => Command::Error("EMPTY_QUERY"),
        ("probe", text) => Command::Probe(text),
        _ => Command::Error("UNKNOWN_COMMAND"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasted_utf8_and_exact_limit_exclude_crlf() {
        let mut line = Line::new();
        let mut input = [b'a'; LINE_LIMIT];
        input[..6].copy_from_slice(b"probe ");
        input[LINE_LIMIT - 4..].copy_from_slice("醒!".as_bytes());
        for byte in input.into_iter().chain([b'\r']) {
            assert_eq!(line.push(byte), None);
        }
        let text = core::str::from_utf8(&input[6..]).unwrap();
        assert_eq!(line.push(b'\n'), Some(Command::Probe(text)));
    }

    #[test]
    fn bad_lines_recover_at_next_newline() {
        let mut line = Line::new();
        for (input, reason) in [
            (&[b'x'; LINE_LIMIT + 1][..], "LINE_TOO_LONG"),
            (&b"probe \xff"[..], "INVALID_UTF8"),
            (&b"probe   "[..], "EMPTY_QUERY"),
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
}
