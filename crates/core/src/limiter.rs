use std::{
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use tokio::{sync::Notify, time::Instant};

/// Speed limit shared by all connections. Callers reserve bytes, then wait for their turn.
/// A limiter can have a parent, so one task's own limit also counts towards the global one.
pub struct RateLimiter {
    state: Mutex<State>,
    changed: Notify,
    parent: Option<Arc<RateLimiter>>,
}

struct State {
    bytes_per_sec: u64,
    next_free: Instant,
    /// Grows with every `set`, so waiters notice that their reservation is void.
    generation: u64,
}

impl RateLimiter {
    /// 0 = no limit.
    pub fn new(bytes_per_sec: u64) -> Self {
        Self {
            state: Mutex::new(State {
                bytes_per_sec,
                next_free: Instant::now(),
                generation: 0,
            }),
            changed: Notify::new(),
            parent: None,
        }
    }

    /// Both this limit and the parent's apply.
    pub fn child(parent: Arc<RateLimiter>, bytes_per_sec: u64) -> Self {
        Self {
            parent: Some(parent),
            ..Self::new(bytes_per_sec)
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Takes effect at once, also for callers that are already waiting.
    /// The limit in bytes per second; 0 = none.
    pub fn limit(&self) -> u64 {
        self.lock().bytes_per_sec
    }
    pub fn set(&self, bytes_per_sec: u64) {
        {
            let mut s = self.lock();
            s.bytes_per_sec = bytes_per_sec;
            s.next_free = Instant::now();
            s.generation += 1;
        }
        self.changed.notify_waiters();
    }

    /// Call after receiving `n` bytes; returns when the next read may start.
    /// Dropping the future gives the unused part of its turn back.
    pub async fn acquire(&self, n: u64) {
        let mut limiter = self;
        loop {
            limiter.wait(n).await;
            match &limiter.parent {
                Some(parent) => limiter = parent,
                None => return,
            }
        }
    }

    async fn wait(&self, n: u64) {
        let mut left = n as f64;
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let (mut turn, rate) = {
                let mut s = self.lock();
                if s.bytes_per_sec == 0 {
                    return;
                }
                let rate = s.bytes_per_sec as f64;
                let cost = Duration::from_secs_f64(left / rate);
                s.next_free = s.next_free.max(Instant::now()) + cost;
                let turn = Turn {
                    limiter: self,
                    until: s.next_free,
                    cost,
                    generation: s.generation,
                    open: true,
                };
                (turn, rate)
            };
            tokio::select! {
                biased;
                _ = tokio::time::sleep_until(turn.until) => {
                    turn.open = false;
                    return;
                }
                _ = &mut changed => {
                    // Pay only for what is still owed, at the new speed.
                    left = left.min(turn.unused().as_secs_f64() * rate);
                }
            }
        }
    }
}

struct Turn<'a> {
    limiter: &'a RateLimiter,
    until: Instant,
    cost: Duration,
    generation: u64,
    open: bool,
}

impl Turn<'_> {
    fn unused(&self) -> Duration {
        self.until
            .saturating_duration_since(Instant::now())
            .min(self.cost)
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        if self.open {
            let unused = self.unused();
            let mut s = self.limiter.lock();
            if s.generation == self.generation {
                s.next_free = s.next_free.checked_sub(unused).unwrap_or(s.next_free);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn shares_the_limit_between_callers() {
        let l = RateLimiter::new(1000);
        let t = Instant::now();
        tokio::join!(l.acquire(1000), l.acquire(1000));
        assert_eq!(t.elapsed().as_secs(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn zero_means_unlimited() {
        let t = Instant::now();
        RateLimiter::new(0).acquire(u64::MAX).await;
        assert!(t.elapsed().is_zero());
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_limit_wakes_waiting_callers() {
        let l = RateLimiter::new(10);
        let t = Instant::now();
        tokio::join!(l.acquire(1000), async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            l.set(0);
        });
        assert_eq!(t.elapsed().as_secs(), 1);

        let l = RateLimiter::new(100);
        let t = Instant::now();
        tokio::join!(l.acquire(1000), async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            l.set(500);
        });
        // Half was paid in 5 s; the other 500 bytes take 1 s at the new speed.
        assert_eq!(t.elapsed().as_secs(), 6);
    }

    #[tokio::test(start_paused = true)]
    async fn a_dropped_caller_gives_its_turn_back() {
        let l = RateLimiter::new(100);
        let t = Instant::now();
        let _ = tokio::time::timeout(Duration::from_secs(1), l.acquire(100_000)).await;
        l.acquire(100).await;
        assert_eq!(t.elapsed().as_secs(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_child_obeys_both_limits() {
        let parent = Arc::new(RateLimiter::new(100));
        let slow = RateLimiter::child(parent.clone(), 10);
        let fast = RateLimiter::child(parent, 0);
        let t = Instant::now();
        fast.acquire(1000).await;
        assert_eq!(t.elapsed().as_secs(), 10);
        let t = Instant::now();
        slow.acquire(100).await;
        assert!(t.elapsed().as_secs() >= 10);
    }
}
