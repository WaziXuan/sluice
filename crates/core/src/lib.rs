//! Shared vocabulary of Sluice: types, errors, engine traits and the IPC protocol.
//! This crate is FROZEN for workers. Needing a change here means writing a
//! `STRUCTURE-REQUEST:` in the report, not editing it.

pub mod engine;
pub mod error;
pub mod headers;
pub mod home;
pub mod limiter;
pub mod local;
pub mod logo;
pub mod motw;
pub mod names;
pub mod note;
pub mod portable;
pub mod protocol;
pub mod regrow;
pub mod types;

pub use engine::{BoxFuture, CheckpointSink, Engine, Job, JobContext, Outcome};
pub use error::{Error, ErrorKind, Result};
pub use limiter::RateLimiter;
pub use note::{note, set_note_sink};
pub use regrow::Regrow;
pub use types::*;

/// Who may talk to `sluice-host`: the unpacked extension (the `key` in
/// `extension/manifest.json`) and the one in the Chrome Web Store.
pub const EXTENSION_IDS: [&str; 2] = [
    "lbccoeajhedfilhindjbnkmnjecnhfhl",
    "mjgnbhdfpodkooapecjkbahcgipidmpf",
];
