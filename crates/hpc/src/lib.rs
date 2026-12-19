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

pub use discovery::probe_headers;
pub use hpc::{discover, record, replay};
