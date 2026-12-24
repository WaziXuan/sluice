//! How fast each connection is, to find one that is far slower than the others. At the
//! end of a file such a connection would keep everybody waiting.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use crate::plan::Piece;

/// How often `Pace::look` is meant to be called.
pub(crate) const LOOK_EVERY: Duration = Duration::from_millis(500);
/// The speed counts over this time; also what a connection may take for the rest of its
/// piece before anyone asks whether a new one would be faster.
const WINDOW: Duration = Duration::from_secs(3);
/// Enough to say roughly how long the rest of a piece takes.
const FIRST_LOOK: Duration = Duration::from_secs(1);
/// A connection this much slower than the others is a bad one.
const FAR_SLOWER: f64 = 4.0;
/// How often one piece may get a new connection because the old one was slow.
const MAX_REOPENED: u32 = 3;
/// Reopening that did not help, over the whole download: then it is not the connection.
const MAX_IN_VAIN: u32 = 3;
/// Shorter transfers say little about the speed.
const MIN_BYTES: u64 = 256 * 1024;

#[derive(Default)]
pub(crate) struct Pace {
    tracks: Vec<Track>,
    /// What finished connections reached lately, in bytes per second.
    usual: Option<f64>,
    in_vain: u32,
}

#[derive(Default)]
struct Track {
    /// When the current connection started to deliver, and what was done before.
    open: Option<(Instant, u64)>,
    /// What was done when, since the first bytes came. Covers `WINDOW`.
    marks: VecDeque<(Instant, u64)>,
    reopened: u32,
    /// The speed that was too slow the last time.
    before: Option<f64>,
    reopen: bool,
}

impl Track {
    fn span(&self) -> Duration {
        match (self.marks.front(), self.marks.back()) {
            (Some(first), Some(last)) => last.0.duration_since(first.0),
            _ => Duration::ZERO,
        }
    }

    fn rate(&self) -> Option<f64> {
        let (first, last) = (self.marks.front()?, self.marks.back()?);
        let span = self.span();
        (span >= FIRST_LOOK).then(|| (last.1 - first.1) as f64 / span.as_secs_f64())
    }
}

impl Pace {
    fn track(&mut self, index: usize) -> &mut Track {
        if self.tracks.len() <= index {
            self.tracks.resize_with(index + 1, Track::default);
        }
        &mut self.tracks[index]
    }

    /// A new connection starts to deliver piece `index`.
    pub(crate) fn opened(&mut self, index: usize, done: u64, now: Instant) {
        let track = self.track(index);
        track.open = Some((now, done));
        track.marks.clear();
        track.reopen = false;
    }

    pub(crate) fn closed(&mut self, index: usize, done: u64, now: Instant) {
        let track = self.track(index);
        track.marks.clear();
        let Some((since, before)) = track.open.take() else {
            return;
        };
        let bytes = done.saturating_sub(before);
        let time = now.duration_since(since).as_secs_f64();
        if bytes >= MIN_BYTES && time > 0.0 {
            let rate = bytes as f64 / time;
            self.usual = Some(self.usual.map_or(rate, |usual| usual * 0.7 + rate * 0.3));
        }
    }

    /// Whether the connection of piece `index` is to be replaced; asks only once.
    pub(crate) fn take_reopen(&mut self, index: usize) -> bool {
        std::mem::take(&mut self.track(index).reopen)
    }

    /// Notes the speeds. With `idle` workers around, bad connections are marked for
    /// replacement; a server that is slow for everyone is left alone.
    pub(crate) fn look(&mut self, pieces: &mut [Piece], idle: bool, now: Instant) {
        for (index, piece) in pieces.iter_mut().enumerate() {
            let track = self.track(index);
            // Before the first bytes a connection is not slow, only new.
            if let Some((_, before)) = track.open
                && (piece.done > before || !track.marks.is_empty())
            {
                track.marks.push_back((now, piece.done));
                while track.marks.len() > 2 && now.duration_since(track.marks[1].0) >= WINDOW {
                    track.marks.pop_front();
                }
            }
            piece.rate = track.rate().map(|rate| rate as u64);
        }
        if !idle {
            return;
        }
        let rates: Vec<Option<f64>> = self.tracks.iter().map(Track::rate).collect();
        let (sum, count) = rates
            .iter()
            .flatten()
            .fold((0.0, 0u32), |(sum, count), rate| (sum + rate, count + 1));
        for (index, piece) in pieces.iter().enumerate() {
            let track = &mut self.tracks[index];
            let Some(rate) = rates[index].filter(|_| track.span() >= WINDOW) else {
                continue;
            };
            let others = match count {
                0 | 1 => 0.0,
                _ => (sum - rate) / f64::from(count - 1),
            };
            let normal = others.max(self.usual.unwrap_or(0.0));
            let bad = rate * FAR_SLOWER < normal
                && piece.remaining() as f64 > rate * WINDOW.as_secs_f64();
            if !bad || track.reopen {
                continue;
            }
            if track
                .before
                .take()
                .is_some_and(|before| rate < before * 2.0)
            {
                self.in_vain += 1;
            }
            if track.reopened < MAX_REOPENED && self.in_vain < MAX_IN_VAIN {
                track.reopened += 1;
                track.before = Some(rate);
                track.reopen = true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KIB: u64 = 1024;

    /// Runs `secs` seconds with these speeds; a replaced connection gets `after`.
    /// Returns how often each piece was reopened.
    fn run(mut speeds: Vec<u64>, after: u64, usual: Option<f64>, secs: u32) -> Vec<u32> {
        let mut pace = Pace {
            usual,
            ..Pace::default()
        };
        let mut now = Instant::now();
        let mut pieces: Vec<Piece> = (0..speeds.len() as u64)
            .map(|i| Piece::fresh(i << 40, (i + 1) << 40))
            .collect();
        for index in 0..pieces.len() {
            pace.opened(index, 0, now);
        }
        let mut reopened = vec![0; pieces.len()];
        for _ in 0..secs * 2 {
            now += LOOK_EVERY;
            for (piece, speed) in pieces.iter_mut().zip(&speeds) {
                piece.done += speed / 2;
            }
            pace.look(&mut pieces, true, now);
            for index in 0..pieces.len() {
                if pace.take_reopen(index) {
                    reopened[index] += 1;
                    speeds[index] = after;
                    pace.closed(index, pieces[index].done, now);
                    pace.opened(index, pieces[index].done, now);
                }
            }
        }
        reopened
    }

    #[test]
    fn one_bad_connection_is_replaced() {
        let fast = 4096 * KIB;
        assert_eq!(run(vec![fast, 30 * KIB, fast], fast, None, 30), [0, 1, 0]);
        // Also when the others have finished already.
        assert_eq!(run(vec![30 * KIB], fast, Some(fast as f64), 30), [1]);
    }

    #[test]
    fn a_server_that_is_slow_for_everyone_is_left_alone() {
        assert_eq!(run(vec![30 * KIB; 4], 0, None, 60), [0; 4]);
        assert_eq!(run(vec![30 * KIB, 100 * KIB], 0, None, 60), [0; 2]);
        // It was fast before: a few tries show that new connections do not help.
        let slow = 30 * KIB;
        let tries: u32 = run(vec![slow; 8], slow, Some(4e6), 600).iter().sum();
        assert!(tries <= 16, "{tries}");
    }

    #[test]
    fn without_idle_workers_or_with_little_left_nothing_changes() {
        for (idle, end) in [(false, 1 << 30), (true, 300 * KIB)] {
            let mut pace = Pace {
                usual: Some(4e6),
                ..Pace::default()
            };
            let mut now = Instant::now();
            let mut pieces = vec![Piece::fresh(0, end)];
            pace.opened(0, 0, now);
            for _ in 0..12 {
                now += LOOK_EVERY;
                pieces[0].done += 30 * KIB;
                pace.look(&mut pieces, idle, now);
                assert!(!pace.take_reopen(0));
            }
            assert!(pieces[0].rate.is_some_and(|r| r.abs_diff(60 * KIB) < KIB));
        }
    }
}
