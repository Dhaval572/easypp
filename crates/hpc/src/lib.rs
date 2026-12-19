//! Resolves cluster dependencies and runs programs in Slurm allocations.

#![cfg(target_os = "linux")]

mod config;
mod discovery;
mod easybuild;
mod environment;
mod hpc;
pub mod objects;
mod progress;
pub mod slurm;

/// Private subprocess entry point for testing candidate module environments.
pub const PROBE: &str = "--easypp-hpc-probe";

pub use discovery::probe_headers;
pub use hpc::{discover, record, replay};
