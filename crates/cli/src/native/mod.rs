//! Chrome native messaging framing and command forwarding for `sluice-host`.
//! Only `hello`, `capture`, `get` and `show_window` are forwarded.

mod io;

#[cfg(test)]
mod tests;

pub use io::{
    Host, MAX_INCOMING, MAX_OUTGOING, encode_json, origin_allowed, read_frame, read_frame_from,
    safe_http_url, write_frame,
};

/// What to do after a frame was handled.
pub enum Disposition {
    /// Nothing to send back (notifications, rejected garbage).
    Silent,
    /// JSON body of the reply for Chrome; the caller writes the length prefix.
    Reply(Vec<u8>),
    /// A reply that cannot be sent (over 1 MiB): report and exit.
    Fatal(String),
}
