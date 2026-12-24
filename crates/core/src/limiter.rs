use std::{
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use tokio::{sync::Notify, time::Instant};

/// Timers fire up to this much late. The time lost is made up for, or many short turns one
/// after the other would never reach a high limit.
const LATE: Duration = Duration::from_millis(50);

/// Speed limit shared by all connections. Callers reserve bytes, then wait for their turn.
/// A limiter can have a parent, so one task's own limit also counts towards the global one.
pub struct RateLimiter {
    state: Mutex<State>,
    changed: Notify,
    parent: Option<Arc<RateLimiter>>,
    /// Held while waiting at the parent, so that each child stands there only once:
    /// a task with many connections gets no more than one with few.
    at_parent: tokio::sync::Mutex<()>,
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
            at_parent: tokio::sync::Mutex::default(),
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

    /// The limit in bytes per second; 0 = none.
    pub fn limit(&self) -> u64 {
        self.lock().bytes_per_sec
    }

    /// Takes effect at once, also for callers that are already waiting.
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
        self.wait(n).await;
        let Some(parent) = &self.parent else { return };
        if parent.is_free() {
            return;
        }
        let _turn = self.at_parent.lock().await;
        Box::pin(parent.acquire(n)).await;
    }

    /// No limit here or above.
    fn is_free(&self) -> bool {
        self.limit() == 0 && self.parent.as_ref().is_none_or(|parent| parent.is_free())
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
                let now = Instant::now();
                let start = s.next_free.max(now.checked_sub(LATE).unwrap_or(now));
                s.next_free = start + cost;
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

    /// Real time: timers fire late, and that must not add up.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_high_limit_is_reached() {
        let rate = 100 << 20;
        for parent_rate in [0, rate] {
            let parent = Arc::new(RateLimiter::new(parent_rate));
            let child = Arc::new(RateLimiter::child(parent, rate));
            let t = Instant::now();
            let mut tasks = tokio::task::JoinSet::new();
            for _ in 0..16 {
                let child = child.clone();
                tasks.spawn(async move {
                    for _ in 0..200 {
                        child.acquire(16 << 10).await;
                    }
                });
            }
            while tasks.join_next().await.is_some() {}
            // 50 MiB.
            let secs = t.elapsed().as_secs_f64();
            assert!((0.4..1.5).contains(&secs), "{parent_rate}: {secs}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn children_share_the_parent_equally_however_many_callers_they_have() {
        use std::sync::atomic::{AtomicU64, Ordering};
        let parent = Arc::new(RateLimiter::new(1000));
        let mut children = Vec::new();
        let mut tasks = tokio::task::JoinSet::new();
        for callers in [16, 2] {
            let child = Arc::new(RateLimiter::child(parent.clone(), 0));
            let got = Arc::new(AtomicU64::new(0));
            children.push(got.clone());
            for _ in 0..callers {
                let (child, got) = (child.clone(), got.clone());
                tasks.spawn(async move {
                    loop {
                        child.acquire(10).await;
                        got.fetch_add(10, Ordering::Relaxed);
                    }
                });
            }
        }
        // Callers that give up while waiting must not block the others.
        for _ in 0..50 {
            let child = RateLimiter::child(parent.clone(), 0);
            tokio::select! {
                _ = async { tokio::join!(child.acquire(10), child.acquire(10)) } => {}
                _ = tokio::time::sleep(Duration::from_millis(5)) => {}
            }
        }
        let before: Vec<_> = children.iter().map(|c| c.load(Ordering::Relaxed)).collect();
        tokio::time::sleep(Duration::from_secs(20)).await;
        let got: Vec<_> = children
            .iter()
            .zip(before)
            .map(|(c, before)| c.load(Ordering::Relaxed) - before)
            .collect();
        assert!(got[0].abs_diff(got[1]) <= 500, "{got:?}");
        assert!((19_000..=21_000).contains(&(got[0] + got[1])), "{got:?}");
    }
}
