//! Length-limited line framing for the pipe protocol.
//! Data is rejected as soon as the pending line exceeds `MAX_LINE`, without
//! waiting for the newline or buffering the whole line.

use sluice_core::protocol::MAX_LINE;

#[derive(Debug)]
pub(crate) struct Framer {
    buf: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum FrameError {
    TooLong,
}

impl Framer {
    pub(crate) fn new() -> Self {
        Self { buf: Vec::new() }
    }

    /// Appends bytes and checks the current unterminated line against `MAX_LINE`.
    pub(crate) fn push(&mut self, data: &[u8]) -> Result<(), FrameError> {
        self.buf.extend_from_slice(data);
        let tail_start = match self.buf.iter().rposition(|&b| b == b'\n') {
            Some(i) => i + 1,
            None => 0,
        };
        if self.buf.len() - tail_start > MAX_LINE {
            return Err(FrameError::TooLong);
        }
        Ok(())
    }

    /// Size of the next read: only what the pending line may still take.
    pub(crate) fn read_capacity(&self) -> usize {
        let remaining = MAX_LINE.saturating_sub(self.buf.len());
        remaining.clamp(1, 64 * 1024)
    }

    /// Removes and returns the next complete line, without `\n` or a trailing `\r`.
    pub(crate) fn pop_line(&mut self) -> Option<Vec<u8>> {
        let i = self.buf.iter().position(|&b| b == b'\n')?;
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
