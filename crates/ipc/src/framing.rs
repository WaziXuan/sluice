//! Length-limited line framing for the pipe protocol.
//! Data is rejected as soon as the pending line exceeds the limit, without
//! waiting for the newline or buffering the whole line.

use sluice_core::protocol::MAX_LINE;

#[derive(Debug)]
pub(crate) struct Framer {
    buf: Vec<u8>,
    limit: usize,
    /// Bytes after the last newline.
    tail: usize,
    /// Bytes at the front that hold no newline, so that a long line is searched once.
    searched: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum FrameError {
    TooLong,
}

impl Framer {
    pub(crate) fn new() -> Self {
        Self::with_limit(MAX_LINE)
    }

    pub(crate) fn with_limit(limit: usize) -> Self {
        Self {
            buf: Vec::new(),
            limit,
            tail: 0,
            searched: 0,
        }
    }

    /// Appends bytes and checks the current unterminated line against the limit.
    pub(crate) fn push(&mut self, data: &[u8]) -> Result<(), FrameError> {
        self.buf.extend_from_slice(data);
        self.tail = match data.iter().rposition(|&b| b == b'\n') {
            Some(i) => data.len() - i - 1,
            None => self.tail + data.len(),
        };
        if self.tail > self.limit {
            return Err(FrameError::TooLong);
        }
        Ok(())
    }

    /// Size of the next read: only what the pending line may still take.
    pub(crate) fn read_capacity(&self) -> usize {
        let remaining = self.limit.saturating_sub(self.buf.len());
        remaining.clamp(1, 64 * 1024)
    }

    /// Removes and returns the next complete line, without `\n` or a trailing `\r`.
    pub(crate) fn pop_line(&mut self) -> Option<Vec<u8>> {
        let rest = &self.buf[self.searched..];
        let Some(i) = rest.iter().position(|&b| b == b'\n') else {
            self.searched = self.buf.len();
            return None;
        };
        let i = self.searched + i;
        self.searched = 0;
        let mut line: Vec<u8> = self.buf.drain(..=i).collect();
        line.pop();
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        Some(line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_lines_and_strips_cr() {
        let mut f = Framer::new();
        f.push(b"one\r\ntwo\nthree").unwrap();
        assert_eq!(f.pop_line().unwrap(), b"one");
        assert_eq!(f.pop_line().unwrap(), b"two");
        assert!(f.pop_line().is_none());
        f.push(b"\n").unwrap();
        assert_eq!(f.pop_line().unwrap(), b"three");
    }

    #[test]
    fn a_line_in_many_parts_stays_whole() {
        let mut f = Framer::with_limit(10);
        for part in ["ab", "cd", "e\nf", "g", "\n\n"] {
            f.push(part.as_bytes()).unwrap();
            if part != "e\nf" && part != "\n\n" {
                let line = f.pop_line();
                assert!(line.is_none_or(|line| line == b"abcde"));
            }
        }
        assert_eq!(f.pop_line().unwrap(), b"fg");
        assert_eq!(f.pop_line().unwrap(), b"");
        assert!(f.pop_line().is_none());
        assert_eq!(f.push(&[b'x'; 11]), Err(FrameError::TooLong));
    }

    #[test]
    fn accepts_exactly_max_line() {
        let mut f = Framer::new();
        let mut line = vec![b'x'; MAX_LINE];
        line.push(b'\n');
        assert!(f.push(&line).is_ok());
        assert_eq!(f.pop_line().unwrap().len(), MAX_LINE);
    }

    #[test]
    fn rejects_overflow_without_waiting_for_newline() {
        let mut f = Framer::new();
        assert!(f.push(&vec![b'x'; MAX_LINE]).is_ok());
        assert_eq!(f.push(b"y"), Err(FrameError::TooLong));
    }

    #[test]
    fn read_capacity_shrinks_to_what_is_left() {
        let mut f = Framer::new();
        assert_eq!(f.read_capacity(), 64 * 1024);
        f.push(&vec![b'x'; MAX_LINE - 10]).unwrap();
        assert_eq!(f.read_capacity(), 10);
    }
}
