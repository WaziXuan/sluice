//! Segment planning: pure functions deciding how a download is split into ranges.

/// Smallest piece we create, except from a slow one.
pub(crate) const MIN_SEGMENT: u64 = 1024 * 1024;
/// Pieces that would take long get split further, down to this.
const MIN_SLOW_SEGMENT: u64 = 256 * 1024;
/// What "long" means, in seconds: a new connection has to be worth its start.
const LONG: u64 = 3;
/// Files smaller than this are fetched with one connection.
pub(crate) const MULTI_CONNECT_MIN: u64 = 4 * 1024 * 1024;

/// One byte range of the file and how much of it is confirmed written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Piece {
    pub start: u64,
    /// Exclusive.
    pub end: u64,
    /// Bytes confirmed written by the writer thread, counted from `start`.
    pub done: u64,
    /// Currently claimed by a worker.
    pub active: bool,
    pub finished: bool,
    /// Bytes per second of the current connection, once it is known.
    pub rate: Option<u64>,
}

impl Piece {
    pub(crate) fn fresh(start: u64, end: u64) -> Self {
        Self {
            start,
            end,
            done: 0,
            active: false,
            finished: false,
            rate: None,
        }
    }

    pub(crate) fn len(&self) -> u64 {
        self.end.saturating_sub(self.start)
    }

    pub(crate) fn remaining(&self) -> u64 {
        self.end
            .saturating_sub(self.start)
            .saturating_sub(self.done)
    }

    /// A half has to be big enough to be worth another connection.
    fn can_split(&self) -> bool {
        let left = self.remaining();
        let slow = self.rate.is_some_and(|rate| left / LONG > rate);
        left >= 2 * MIN_SEGMENT || (slow && left >= 2 * MIN_SLOW_SEGMENT)
    }
}

/// Splits `total` bytes into the starting pieces for `connections` workers.
/// Files below 4 MiB or `connections <= 1` stay in a single piece; otherwise the
/// file is divided evenly, never making a piece smaller than 1 MiB.
pub(crate) fn initial_pieces(total: u64, connections: u8) -> Vec<Piece> {
    if total == 0 {
        return Vec::new();
    }
    if total < MULTI_CONNECT_MIN || connections <= 1 {
        return vec![Piece::fresh(0, total)];
    }
    let by_size = total / MIN_SEGMENT;
    let count = (connections as u64).min(by_size).max(1) as usize;
    let base = total / count as u64;
    let extra = total % count as u64;
    let mut pieces = Vec::with_capacity(count);
    let mut pos = 0u64;
    for index in 0..count {
        let len = base + u64::from((index as u64) < extra);
        pieces.push(Piece::fresh(pos, pos + len));
        pos += len;
    }
    pieces
}

/// Cuts the unfinished piece with the most remaining bytes in half and appends the
/// second half. Only pieces with at least 2 MiB remaining (1 MiB per half) are split, and
/// slow ones down to 256 KiB per half.
/// Returns the index of the new piece.
pub(crate) fn split_largest(pieces: &mut Vec<Piece>) -> Option<usize> {
    let mut best: Option<(usize, u64)> = None;
    for (index, piece) in pieces.iter().enumerate() {
        if piece.finished || !piece.can_split() {
            continue;
        }
        let remaining = piece.remaining();
        if best.is_none_or(|(_, most)| remaining > most) {
            best = Some((index, remaining));
        }
    }
    let (index, remaining) = best?;
    let piece = &mut pieces[index];
    let cut = piece.start + piece.done + remaining / 2;
    let old_end = piece.end;
    piece.end = cut;
    let new_index = pieces.len();
    pieces.push(Piece::fresh(cut, old_end));
    Some(new_index)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    fn spans(pieces: &[Piece]) -> Vec<(u64, u64)> {
        pieces.iter().map(|p| (p.start, p.end)).collect()
    }

    #[test]
    fn initial_split_table() {
        // (total, connections) -> expected piece count
        let cases: &[(u64, u8, usize)] = &[
            (0, 16, 0),
            (1, 16, 1),
            (MIB, 16, 1),
            (4 * MIB - 1, 16, 1),
            (4 * MIB, 16, 4),
            (4 * MIB, 1, 1),
            (5 * MIB, 16, 5),
            (64 * MIB, 1, 1),
            (64 * MIB, 4, 4),
            (64 * MIB, 16, 16),
            (100 * MIB, 16, 16),
            (0, 1, 0),
        ];
        for &(total, connections, expected) in cases {
            let pieces = initial_pieces(total, connections);
            assert_eq!(
                pieces.len(),
                expected,
                "total {total} connections {connections}"
            );
            let mut pos = 0;
            for piece in &pieces {
                assert_eq!(piece.start, pos);
                assert!(piece.end > piece.start);
                if expected > 1 {
                    assert!(piece.end - piece.start >= MIN_SEGMENT, "{piece:?}");
                }
                pos = piece.end;
            }
            assert_eq!(pos, total);
        }
    }

    #[test]
    fn split_largest_scales_for_a_large_piece() {
        let mut pieces = vec![Piece::fresh(0, 64 * MIB)];
        assert_eq!(split_largest(&mut pieces), Some(1));
        assert_eq!(spans(&pieces), vec![(0, 32 * MIB), (32 * MIB, 64 * MIB)]);
    }

    #[test]
    fn initial_split_spans_are_even() {
        let pieces = initial_pieces(64 * MIB, 16);
        assert_eq!(spans(&pieces).len(), 16);
        for piece in &pieces {
            assert_eq!(piece.len(), 4 * MIB);
            assert_eq!(piece.remaining(), 4 * MIB);
            assert!(!piece.active && !piece.finished);
        }
        // A total that does not divide evenly still covers everything exactly once.
        let pieces = initial_pieces(9 * MIB + 7, 4);
        assert_eq!(pieces.len(), 4);
        assert_eq!(pieces.iter().map(Piece::len).sum::<u64>(), 9 * MIB + 7);
    }

    #[test]
    fn split_largest_table() {
        // One piece of 4 MiB splits into two 2 MiB pieces.
        let mut pieces = vec![Piece::fresh(0, 4 * MIB)];
        let new_index = split_largest(&mut pieces).expect("split");
        assert_eq!(new_index, 1);
        assert_eq!(spans(&pieces), vec![(0, 2 * MIB), (2 * MIB, 4 * MIB)]);

        // 2 MiB still splits, into the 1 MiB minimum halves.
        let mut pieces = vec![Piece::fresh(0, 2 * MIB)];
        assert_eq!(split_largest(&mut pieces), Some(1));
        assert_eq!(spans(&pieces), vec![(0, MIB), (MIB, 2 * MIB)]);

        // One byte below 2 MiB cannot be split (a half would be below 1 MiB).
        let mut pieces = vec![Piece::fresh(0, 2 * MIB - 1)];
        assert_eq!(split_largest(&mut pieces), None);

        // Progress counts towards what is left: 3 MiB piece with 2 MiB done has 1 MiB left.
        let mut piece = Piece::fresh(0, 3 * MIB);
        piece.done = 2 * MIB;
        let mut pieces = vec![piece];
        assert_eq!(split_largest(&mut pieces), None);

        // A slow connection shares also smaller pieces.
        for (left, rate, splits) in [
            (2 * MIB - 1, 100_000, true),
            (2 * MIB - 1, 1_000_000, false),
            (MIB / 2, 100_000, true),
            (MIB / 2 - 1, 1000, false),
        ] {
            let mut piece = Piece::fresh(0, left);
            piece.rate = Some(rate);
            assert_eq!(split_largest(&mut vec![piece]).is_some(), splits, "{left}");
        }

        // The piece with the most remaining bytes wins, finished pieces are ignored.
        let mut pieces = vec![
            Piece::fresh(0, 4 * MIB),
            Piece::fresh(4 * MIB, 12 * MIB),
            Piece::fresh(12 * MIB, 40 * MIB),
        ];
        pieces[1].done = 5 * MIB;
        pieces[2].done = 28 * MIB;
        pieces[2].finished = true;
        // Remaining: piece 0 = 4 MiB, piece 1 = 3 MiB; piece 0 is largest.
        let new_index = split_largest(&mut pieces).expect("split");
        assert_eq!(new_index, 3);
        assert_eq!(pieces[0].end, 2 * MIB);
        assert_eq!(spans(&pieces)[3], (2 * MIB, 4 * MIB));

        // Split from the middle of remaining work, not the middle of the span.
        let mut piece = Piece::fresh(0, 5 * MIB);
        piece.done = MIB;
        piece.active = true;
        let mut pieces = vec![piece];
        let new_index = split_largest(&mut pieces).expect("split");
        assert_eq!(pieces[0].end, 3 * MIB);
        assert_eq!(pieces[new_index].start, 3 * MIB);
        assert_eq!(pieces[new_index].end, 5 * MIB);
        assert_eq!(pieces[new_index].done, 0);
        assert!(!pieces[new_index].active);
    }
}
