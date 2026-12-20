//! Plugins that find the files behind a link, in the format of Gopeed extensions.
//!
//! A plugin is JavaScript from someone else. It runs in a process of its own without
//! files or network (`child`), gets only the pages of sites the user approved (`run`,
//! `pattern`), and is installed exactly as it was shown (`registry`).

mod child;
mod manifest;
mod pattern;
mod registry;
mod run;
mod source;

pub use child::main as run_child;
pub use manifest::{Manifest, Package};
pub use registry::{Registry, Tried};
pub use run::{CHILD_FLAG, Job, Run, resolve};
pub use source::read as read_source;
