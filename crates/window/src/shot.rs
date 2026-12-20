//! Screenshot output for `--play … shot FILE` and `--shot <dir>`: catches egui's
//! screenshot replies and writes PNGs on a worker thread.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};

use eframe::egui::ColorImage;

struct Writer {
    tx: Sender<(PathBuf, ColorImage)>,
    pending: Arc<Mutex<usize>>,
}

/// Screenshot destinations and the writer thread behind them.
pub struct Shots {
    writer: Option<Writer>,
    armed: Arc<Mutex<VecDeque<PathBuf>>>,
}

impl Shots {
    /// `on`: take screenshots at all. Off otherwise.
    pub fn new(on: bool) -> Self {
        let (writer, armed) = if on {
            let (tx, rx) = channel::<(PathBuf, ColorImage)>();
            let pending = Arc::new(Mutex::new(0usize));
            let p2 = Arc::clone(&pending);
            let _ = std::thread::Builder::new()
                .name("sluice-shots".into())
                .spawn(move || {
                    while let Ok((path, img)) = rx.recv() {
                        let w = img.size[0];
                        let h = img.size[1];
                        let rgba: Vec<u8> = img
                            .pixels
                            .iter()
                            .flat_map(|c| c.to_srgba_unmultiplied())
                            .collect();
                        let _ = crate::png::write_png(&path, w, h, &rgba);
                        if let Ok(mut n) = p2.lock() {
                            *n = n.saturating_sub(1);
                        }
                    }
                });
            (
                Some(Writer {
                    tx,
                    pending: Arc::clone(&pending),
                }),
                Arc::new(Mutex::new(VecDeque::new())),
            )
        } else {
            (None, Arc::new(Mutex::new(VecDeque::new())))
        };
        Shots { writer, armed }
    }

    #[cfg(test)]
    pub fn enabled(&self) -> bool {
        self.writer.is_some()
    }

    /// Queue the destination for the next screenshot.
    pub fn arm(&self, path: PathBuf) -> Result<(), ()> {
        let Some(w) = &self.writer else {
            return Err(());
        };
        if let Ok(mut q) = self.armed.lock() {
            q.push_back(path);
            if let Ok(mut n) = w.pending.lock() {
                *n += 1;
            }
            Ok(())
        } else {
            Err(())
        }
    }

    /// Write the image that arrived (if any) to the oldest armed path.
    pub fn take(&self, img: &ColorImage) {
        let Some(w) = &self.writer else {
            return;
        };
        let path = self.armed.lock().ok().and_then(|mut q| q.pop_front());
        if let Some(path) = path {
            let copy = ColorImage {
                size: img.size,
                source_size: img.source_size,
                pixels: img.pixels.clone(),
            };
            if w.tx.send((path, copy)).is_err()
                && let Ok(mut n) = w.pending.lock()
            {
                *n = n.saturating_sub(1);
            }
        }
    }

    pub fn has_pending(&self) -> bool {
        let Some(w) = &self.writer else {
            return false;
        };
        let queued = self.armed.lock().map(|q| !q.is_empty()).unwrap_or(false);
        let busy = w.pending.lock().map(|n| *n > 0).unwrap_or(false);
        queued || busy
    }

    /// Block until every armed screenshot has been written (for clean exit).
    pub fn wait_idle(&self, timeout: std::time::Duration) {
        let start = std::time::Instant::now();
        while self.has_pending() && start.elapsed() < timeout {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_takes_nothing() {
        let s = Shots::new(false);
        assert!(!s.enabled());
        assert!(s.arm(PathBuf::from("x.png")).is_err());
        assert!(!s.has_pending());
    }

    #[test]
    fn writes_an_armed_screenshot() {
        let dir = std::env::temp_dir().join(format!("sluice-shot-{}", std::process::id()));
        let path = dir.join("one.png");
        let s = Shots::new(true);
        s.arm(path.clone()).unwrap();
        assert!(s.has_pending());
        let img = ColorImage::from_rgba_unmultiplied([2, 2], &[255u8; 16]);
        s.take(&img);
        s.wait_idle(std::time::Duration::from_secs(5));
        assert!(!s.has_pending());
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[..4], &[0x89, b'P', b'N', b'G']);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
