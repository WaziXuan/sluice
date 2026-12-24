//! `sluicectl` argument parsing and command execution.

mod parse;
mod run;

#[cfg(test)]
mod tests;

pub use parse::{
    AddOptions, Cli, ClientCommand, Parsed, is_download_url, parse_args, parse_id_text, parse_limit,
};
pub(crate) use run::WAIT_POLL;
pub use run::{EXIT_FAILURE, EXIT_NOT_RUNNING, EXIT_OK, EXIT_PAUSED, EXIT_USAGE, run, usage_text};
