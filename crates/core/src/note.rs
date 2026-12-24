//! Lets the crates below the service write a line to its log.

use std::sync::OnceLock;

type Sink = Box<dyn Fn(&str) + Send + Sync>;

static SINK: OnceLock<Sink> = OnceLock::new();

/// Where `note` goes from now on. Only the first call counts.
pub fn set_note_sink(sink: impl Fn(&str) + Send + Sync + 'static) {
    let _ = SINK.set(Box::new(sink));
}

/// Something worth knowing afterwards. Never with cookies, Authorization values or the
/// query of a link.
pub fn note(message: &str) {
    match SINK.get() {
        Some(sink) => sink(message),
        None => eprintln!("sluice: {message}"),
    }
}
