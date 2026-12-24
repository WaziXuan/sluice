//! When a download that had to use fewer connections may use more again.

use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

const FIRST_WAIT: Duration = Duration::from_secs(5);
const LONGEST_WAIT: Duration = Duration::from_secs(300);

/// Fewer connections are used after the server refused some. That can be its limit, or
/// just a short outage, so more are tried again while data arrives: quickly at first,
/// one by one and ever more rarely once the server refused them again.
#[derive(Debug)]
pub struct Regrow(Mutex<State>);

#[derive(Debug)]
struct State {
    wanted: usize,
    /// The last refusal or increase.
    since: Instant,
    /// Bytes done at that moment, as soon as it is known.
    done: Option<u64>,
    /// The last change was an increase that has not proved itself yet.
    trying: bool,
    careful: bool,
    wait: Duration,
}

impl Regrow {
    pub fn new(wanted: usize) -> Self {
        Self(Mutex::new(State {
            wanted,
            since: Instant::now(),
            done: None,
            trying: false,
            careful: false,
            wait: FIRST_WAIT,
        }))
    }

    /// The user chose another number, which is used at once.
    pub fn want(&self, wanted: usize) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Self::new(wanted)
            .0
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner);
    }

    /// The server refused a connection.
    pub fn refused(&self) {
        let mut s = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if s.trying && s.since.elapsed() < s.wait {
            s.careful = true;
            s.wait = (s.wait * 2).min(LONGEST_WAIT);
        }
        s.trying = false;
        s.since = Instant::now();
        s.done = None;
    }

    /// To be asked every few seconds: the new number, if there may be more than `now`.
    pub fn next(&self, now: usize, done: u64) -> Option<usize> {
        let mut s = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if now >= s.wanted {
            return None;
        }
        // Without new data the outage is not over.
        let moved = done > *s.done.get_or_insert(done);
        if !moved || s.since.elapsed() < s.wait {
            return None;
        }
        s.since = Instant::now();
        s.done = Some(done);
        s.trying = true;
        let more = if s.careful { now + 1 } else { now * 2 };
        Some(more.clamp(1, s.wanted))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn after_an_outage_all_connections_are_back_soon() {
        let regrow = Regrow::new(16);
        for _ in 0..15 {
            regrow.refused();
        }
        let (mut now, mut done) = (1, 0);
        // Nothing arrives yet: no more connections, however long it takes.
        for _ in 0..60 {
            tokio::time::advance(Duration::from_secs(1)).await;
            assert_eq!(regrow.next(now, done), None);
        }
        let mut secs = 0;
        while now < 16 {
            tokio::time::advance(Duration::from_secs(1)).await;
            secs += 1;
            done += 1;
            now = regrow.next(now, done).unwrap_or(now);
        }
        assert!(secs <= 25, "{secs}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_server_with_a_limit_is_asked_ever_more_rarely() {
        let regrow = Regrow::new(16);
        regrow.refused();
        let (mut now, mut refused) = (2, 0);
        for done in 0..3600 {
            tokio::time::advance(Duration::from_secs(1)).await;
            if let Some(more) = regrow.next(now, done) {
                // Allows two; each one above that is refused.
                for _ in 2..more {
                    regrow.refused();
                    refused += 1;
                }
                now = 2;
            }
        }
        assert!((3..=22).contains(&refused), "{refused}");
    }

    #[tokio::test(start_paused = true)]
    async fn it_never_goes_above_the_choice() {
        let regrow = Regrow::new(16);
        regrow.refused();
        regrow.want(3);
        assert_eq!(regrow.next(3, 1), None);
        regrow.refused();
        assert_eq!(regrow.next(2, 1), None);
        tokio::time::advance(Duration::from_secs(6)).await;
        assert_eq!(regrow.next(2, 2), Some(3));
    }
}
