//! Progress sampling: a 5 s sliding average for speed, and at most 4 progress
//! events per task per second. State changes are sent by the actor at once.

use std::collections::VecDeque;
use std::time::Duration;

use sluice_core::{TaskState, TaskView};
use tokio::time::Instant;

/// Window of the speed average.
pub(crate) const SPEED_WINDOW: Duration = Duration::from_secs(5);
/// Fastest progress event rate: one every 250 ms, so 4 per second at most.
pub(crate) const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

/// Sliding window used for the speed shown in `TaskView::bytes_per_sec`.
#[derive(Debug, Default)]
pub(crate) struct SpeedWindow {
    /// `(instant, done)` points, oldest first.
    points: VecDeque<(Instant, u64)>,
}

impl SpeedWindow {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Records a fresh `done` count at `now`. Only changes of `done` become
    /// samples, so a stalled download's speed decays as the window passes its
    /// last progress.
    pub(crate) fn push(&mut self, now: Instant, done: u64) {
        match self.points.back_mut() {
            Some((t, d)) if *d == done => {
                // Same value: no new sample. A repeated push only advances time
                // when the caller re-reports the count, which is not progress.
                let _ = t;
                return;
            }
            Some((t, d)) if *t == now => {
                // Two different values in the same instant: keep the latest.
                *d = done;
            }
            Some((_, d)) if done < *d => {
                // The count went backwards (a new run); forget the old run.
                self.points.clear();
                self.points.push_back((now, done));
            }
            _ => self.points.push_back((now, done)),
        }
        if let Some(cutoff) = now.checked_sub(SPEED_WINDOW) {
            // Keep the newest sample at or before the cutoff as the baseline.
            while self.points.len() >= 2 && self.points[1].0 <= cutoff {
                self.points.pop_front();
            }
        }
    }

    /// Bytes per second over the last 5 s; 0 when not measurable.
    pub(crate) fn speed(&self, now: Instant) -> u64 {
        if self.points.len() < 2 {
            return 0;
        }
        let Some(&(first_t, first_done)) = self.points.front() else {
            return 0;
        };
        let Some(&(last_t, last_done)) = self.points.back() else {
            return 0;
        };
        if last_done <= first_done || last_t <= first_t {
            return 0;
        }
        let cutoff = now.checked_sub(SPEED_WINDOW);
        // Baseline: the newest sample not newer than `now - 5 s`, else the oldest.
        let base = match cutoff {
            Some(c) => self
                .points
                .iter()
                .rev()
                .find(|(t, _)| *t <= c)
                .copied()
                .unwrap_or((first_t, first_done)),
            None => (first_t, first_done),
        };
        if last_done <= base.1 || last_t <= base.0 {
            return 0;
        }
        // The average spans from the baseline to now, which is at least 5 s.
        let span = now.saturating_duration_since(base.0).as_secs_f64();
        if span <= 0.0 {
            return 0;
        }
        let rate = (last_done - base.1) as f64 / span;
        rate.round().min(u64::MAX as f64) as u64
    }
}

/// How large a video will probably be, once enough of its pieces are there. Of each
/// connection one piece may be counted by its bytes alone, which must not matter much.
pub(crate) fn likely_total(done: u64, pieces: Option<(u32, u32)>, connections: u8) -> Option<u64> {
    let (ready, all) = pieces?;
    if ready < 3 || ready < u32::from(connections) * 2 {
        return None;
    }
    let total = u128::from(done) * u128::from(all) / u128::from(ready);
    u64::try_from(total).ok()
}

/// Estimated seconds left; unknown when total or speed is unknown.
pub(crate) fn eta_secs(done: u64, total: Option<u64>, speed: u64) -> Option<u64> {
    let total = total?;
    if speed == 0 {
        return None;
    }
    let remaining = total.saturating_sub(done);
    if remaining == 0 {
        return Some(0);
    }
    Some(remaining.div_ceil(speed))
}

/// What went out on the events channel for a task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Emitted {
    /// State changed: always sent, immediately.
    State(TaskView),
    /// Progress only: rate limited to 4 per second per task.
    Progress(TaskView),
}

impl Emitted {
    pub(crate) fn into_view(self) -> TaskView {
        match self {
            Emitted::State(view) | Emitted::Progress(view) => view,
        }
    }
}

/// Decides which task events go out and keeps the 4-per-second progress budget.
#[derive(Debug, Default)]
pub(crate) struct EventGate {
    last_state: Option<TaskState>,
    last_view: Option<TaskView>,
    last_sent_at: Option<Instant>,
}

impl EventGate {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Offers the current view at `now`. Returns what to emit, if anything.
    /// A state change is always emitted; an unchanged view is never emitted;
    /// a progress-only change waits until 250 ms after the previous event.
    pub(crate) fn offer(&mut self, now: Instant, view: TaskView) -> Option<Emitted> {
        let state_changed = self.last_state.as_ref() != Some(&view.state);
        if state_changed {
            self.last_state = Some(view.state.clone());
            self.last_view = Some(view.clone());
            self.last_sent_at = Some(now);
            return Some(Emitted::State(view));
        }
        if self.last_view.as_ref() == Some(&view) {
            return None;
        }
        let due = match self.last_sent_at {
            None => true,
            Some(t) => now.saturating_duration_since(t) >= PROGRESS_INTERVAL,
        };
        if due {
            self.last_sent_at = Some(now);
            self.last_view = Some(view.clone());
            Some(Emitted::Progress(view))
        } else {
            None
        }
    }

    /// Sends a view immediately (a discrete change such as probe data arriving
    /// or a finished task), ignoring the progress interval.
    pub(crate) fn force(&mut self, now: Instant, view: TaskView) -> Emitted {
        self.last_state = Some(view.state.clone());
        self.last_view = Some(view.clone());
        self.last_sent_at = Some(now);
        Emitted::State(view)
    }

    #[cfg(test)]
    pub(crate) fn last_view(&self) -> Option<&TaskView> {
        self.last_view.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sluice_core::{TaskId, TaskKind};
    use std::path::PathBuf;

    fn view(state: TaskState, done: u64) -> TaskView {
        TaskView {
            id: TaskId(1),
            kind: TaskKind::Http,
            url: "https://x.test/f".into(),
            dir: PathBuf::from("C:/d"),
            file_name: "f.bin".into(),
            state,
            total: Some(1000),
            done,
            pieces_done: None,
            bytes_per_sec: 0,
            eta_secs: None,
            connections: 4,
            speed_limit: 0,
            resumable: true,
            pieces: Vec::new(),
            variants: Vec::new(),
            created_unix: 0,
            finished_unix: None,
            retry: None,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn speed_is_a_five_second_average() {
        let t0 = Instant::now();
        let mut w = SpeedWindow::new();
        // 100 B every 200 ms for 10 s: 500 B/s, and the window holds the last 5 s.
        for i in 0..=50u64 {
            w.push(t0 + Duration::from_millis(200 * i), 100 * i);
        }
        assert_eq!(w.speed(t0 + Duration::from_secs(10)), 500);

        // Once data stops, the window drains and speed falls to zero.
        let t1 = t0 + Duration::from_secs(15) + Duration::from_millis(1);
        w.push(t1, 5000);
        assert_eq!(w.speed(t1), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn speed_uses_recent_samples_only() {
        let t0 = Instant::now();
        let mut w = SpeedWindow::new();
        // Fast first second: 1000 B/s.
        for i in 0..=5u64 {
            w.push(t0 + Duration::from_millis(200 * i), 200 * i);
        }
        // Then slow: 20 B every 200 ms = 100 B/s for 6 more seconds.
        let mut done = 1000;
        for i in 1..=30u64 {
            done += 20;
            w.push(
                t0 + Duration::from_secs(1) + Duration::from_millis(200 * i),
                done,
            );
        }
        // The last 5 s contain 25 intervals of 20 B = 500 B over 5 s.
        assert_eq!(w.speed(t0 + Duration::from_secs(7)), 100);
    }

    #[tokio::test(start_paused = true)]
    async fn speed_single_sample_is_zero() {
        let t0 = Instant::now();
        let mut w = SpeedWindow::new();
        assert_eq!(w.speed(t0), 0);
        w.push(t0, 500);
        assert_eq!(w.speed(t0), 0);
        // A repeated identical value adds no sample.
        w.push(t0 + Duration::from_millis(200), 500);
        assert_eq!(w.speed(t0 + Duration::from_millis(200)), 0);
        // 400 more bytes one second after the first sample is 400 B/s.
        w.push(t0 + Duration::from_secs(1), 900);
        assert_eq!(w.speed(t0 + Duration::from_secs(1)), 400);
        // Stalling for 2 s after that halves the average over the elapsed span.
        w.push(t0 + Duration::from_secs(3), 900);
        assert_eq!(w.speed(t0 + Duration::from_secs(3)), 133);
    }

    #[test]
    fn a_video_gets_an_estimate_from_its_pieces() {
        assert_eq!(likely_total(1000, None, 1), None);
        assert_eq!(likely_total(200, Some((2, 10)), 1), None);
        assert_eq!(likely_total(1000, Some((10, 100)), 8), None);
        assert_eq!(likely_total(2000, Some((20, 100)), 8), Some(10_000));
    }

    #[test]
    fn eta_table() {
        assert_eq!(eta_secs(0, Some(1000), 100), Some(10));
        assert_eq!(eta_secs(999, Some(1000), 100), Some(1));
        assert_eq!(eta_secs(1000, Some(1000), 100), Some(0));
        assert_eq!(eta_secs(0, Some(1000), 0), None);
        assert_eq!(eta_secs(0, None, 100), None);
    }

    #[tokio::test(start_paused = true)]
    async fn event_gate_limits_progress_to_four_per_second() {
        let t0 = Instant::now();
        let mut gate = EventGate::new();
        // State change is immediate.
        let mut v = view(TaskState::Running, 0);
        assert!(matches!(gate.offer(t0, v.clone()), Some(Emitted::State(_))));

        // One second of updates every 10 ms: at most 4 progress events.
        let mut sent = 0;
        for step in 1..=100u64 {
            let now = t0 + Duration::from_millis(step * 10);
            let mut next = v.clone();
            next.done = 10 + step;
            if gate.offer(now, next).is_some() {
                sent += 1;
            }
        }
        assert_eq!(sent, 4, "one progress event per 250 ms");

        // The last one went out at +1000 ms, so +1100 ms is too soon.
        v.done = 998;
        assert!(
            gate.offer(t0 + Duration::from_millis(1100), v.clone())
                .is_none()
        );
        // A full interval later it goes out at once.
        v.done = 999;
        assert!(matches!(
            gate.offer(t0 + Duration::from_millis(1250), v),
            Some(Emitted::Progress(_))
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn event_gate_sends_nothing_when_unchanged() {
        let t0 = Instant::now();
        let mut gate = EventGate::new();
        let v = view(TaskState::Running, 5);
        assert!(gate.offer(t0, v.clone()).is_some());
        assert!(gate.offer(t0 + Duration::from_secs(1), v.clone()).is_none());
        assert!(gate.offer(t0 + Duration::from_secs(10), v).is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn event_gate_state_change_ignores_rate_limit() {
        let t0 = Instant::now();
        let mut gate = EventGate::new();
        let mut v = view(TaskState::Running, 5);
        assert!(matches!(gate.offer(t0, v.clone()), Some(Emitted::State(_))));
        v.done = 6;
        assert!(gate.offer(t0 + Duration::from_millis(5), v).is_none());
        // Pause arrives before the progress event could be sent: still immediate.
        let paused = view(TaskState::Paused, 6);
        let out = gate.offer(t0 + Duration::from_millis(20), paused);
        assert!(matches!(&out, Some(Emitted::State(v)) if v.state == TaskState::Paused));
        assert_eq!(gate.last_view().map(|v| v.done), Some(6));
    }
}
