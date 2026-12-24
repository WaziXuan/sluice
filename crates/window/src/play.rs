//! `--play <file>`: an acted-out script of clicks, keys, waits and screenshots, with
//! made-up data and no daemon connection. Same step language as LogonLoom's self-test:
//!
//!   click X Y · dbl X Y · rclick X Y · move X Y · key NAME · ctrl NAME · text …
//!   shift NAME · wheel DY · wait MS · shot FILE · focus · close
//!
//! The real mouse and keyboard stay out of it, and the window repaints only while
//! steps remain.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use eframe::egui;

pub struct Play {
    steps: VecDeque<Vec<String>>,
    next: Instant,
    at: egui::Pos2,
    shot: Option<String>,
    done: bool,
}

impl Play {
    pub fn load(path: &str) -> Self {
        let mut steps = VecDeque::new();
        let text = std::fs::read_to_string(path).unwrap_or_default();
        for line in text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
        {
            let words: Vec<String> = line.split_whitespace().map(str::to_string).collect();
            let one = |s: &str| vec![s.to_string()];
            let mv = |w: &[String]| {
                vec![
                    "move".to_string(),
                    w.get(1).cloned().unwrap_or_default(),
                    w.get(2).cloned().unwrap_or_default(),
                ]
            };
            match words.first().map(String::as_str) {
                Some("click") => steps.extend([mv(&words), one("down"), one("up")]),
                Some("dbl") => {
                    steps.extend([mv(&words), one("down"), one("up"), one("down"), one("up")])
                }
                Some("rclick") => steps.extend([mv(&words), one("rdown"), one("rup")]),
                Some("text") => steps.push_back(vec!["text".into(), line[4..].trim().into()]),
                _ => steps.push_back(words),
            }
        }
        Play {
            steps,
            // A short beat so the first frame exists before the first action.
            next: Instant::now() + Duration::from_millis(60),
            at: egui::Pos2::ZERO,
            shot: None,
            done: false,
        }
    }

    pub fn finished(&self) -> bool {
        self.done
    }

    /// When the next step is due, so the app can ask for exactly one repaint then.
    pub fn due_in(&self) -> Duration {
        self.next.saturating_duration_since(Instant::now())
    }

    /// Filter and inject events before egui sees them. Also catches screenshot replies.
    pub fn feed(
        &mut self,
        ctx: &egui::Context,
        raw: &mut egui::RawInput,
        shots: &mut crate::shot::Shots,
    ) {
        for e in &raw.events {
            if let egui::Event::Screenshot { image, .. } = e {
                shots.take(image);
            }
        }
        // The real mouse and keyboard stay out of the script.
        raw.events.clear();
        raw.focused = true;
        if self.done || self.shot.is_some() || Instant::now() < self.next {
            return;
        }
        let Some(step) = self.steps.pop_front() else {
            shots.wait_idle(Duration::from_secs(10));
            self.done = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        };
        self.next = Instant::now() + Duration::from_millis(40);
        let num = |i: usize| {
            step.get(i)
                .and_then(|x| x.parse::<f32>().ok())
                .unwrap_or(0.0)
        };
        let button = |pos, button, pressed| egui::Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers: Default::default(),
        };
        match step[0].as_str() {
            "move" => {
                self.at = egui::pos2(num(1), num(2));
                raw.events.push(egui::Event::PointerMoved(self.at));
            }
            "down" => raw
                .events
                .push(button(self.at, egui::PointerButton::Primary, true)),
            "up" => raw
                .events
                .push(button(self.at, egui::PointerButton::Primary, false)),
            "rdown" => raw
                .events
                .push(button(self.at, egui::PointerButton::Secondary, true)),
            "rup" => raw
                .events
                .push(button(self.at, egui::PointerButton::Secondary, false)),
            "text" => raw.events.push(egui::Event::Text(step[1].clone())),
            "wheel" => raw.events.push(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, num(1)),
                phase: egui::TouchPhase::Move,
                modifiers: Default::default(),
            }),
            k @ ("key" | "ctrl" | "shift") => {
                let modifiers = if k == "shift" {
                    egui::Modifiers::SHIFT
                } else if k == "ctrl" {
                    egui::Modifiers {
                        ctrl: true,
                        command: true,
                        ..Default::default()
                    }
                } else {
                    Default::default()
                };
                raw.modifiers = modifiers;
                if let Some(key) = step.get(1).and_then(|n| egui::Key::from_name(n)) {
                    for pressed in [true, false] {
                        raw.events.push(egui::Event::Key {
                            key,
                            physical_key: None,
                            pressed,
                            repeat: false,
                            modifiers,
                        });
                    }
                }
            }
            "focus" => ctx.send_viewport_cmd(egui::ViewportCommand::Focus),
            "close" => {
                shots.wait_idle(Duration::from_secs(10));
                self.done = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            "wait" => self.next = Instant::now() + Duration::from_millis(num(1) as u64),
            "shot" => {
                if let Some(f) = step.get(1) {
                    self.shot = Some(f.clone());
                    let _ = shots.arm(std::path::PathBuf::from(f));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(
                        egui::UserData::default(),
                    ));
                    ctx.request_repaint();
                }
            }
            _ => {}
        }
    }

    /// Called after screenshots were handed to `shots`: clears the pending shot flag.
    pub fn after_frame(&mut self, shots: &crate::shot::Shots) {
        if self.shot.is_some() && !shots.has_pending() {
            self.shot = None;
            self.next = Instant::now() + Duration::from_millis(60);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_steps_and_expands_clicks() {
        let dir = std::env::temp_dir().join(format!("sluice-play-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("play.txt");
        std::fs::write(
            &f,
            "# comment\nclick 10 20\nwait 50\ntext hello world\nshot out.png\n",
        )
        .unwrap();
        let p = Play::load(f.to_str().unwrap());
        assert_eq!(p.steps.len(), 6);
        assert_eq!(p.steps[0], vec!["move", "10", "20"]);
        assert_eq!(p.steps[1], vec!["down"]);
        assert_eq!(p.steps[3], vec!["wait", "50"]);
        assert_eq!(p.steps[4], vec!["text", "hello world"]);
        assert_eq!(p.steps[5], vec!["shot", "out.png"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_script_is_empty_not_a_panic() {
        let p = Play::load("Z:\\no\\such\\script.txt");
        assert!(p.steps.is_empty());
    }
}
