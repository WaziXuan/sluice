//! Shared vocabulary of Sluice: types, errors, engine traits and the IPC protocol.
//! This crate is FROZEN for workers. Needing a change here means writing a
//! `STRUCTURE-REQUEST:` in the report, not editing it.

pub mod engine;
pub mod error;
pub mod limiter;
pub mod logo;
pub mod protocol;
pub mod types;

pub use engine::{BoxFuture, CheckpointSink, Engine, Job, JobContext, Outcome};
pub use error::{Error, ErrorKind, Result};
pub use limiter::RateLimiter;
pub use types::*;
