//! Discovers project targets and compiles and links them incrementally.

pub mod builder;
mod cache;
pub mod cuda;
mod hints;
mod modules;
pub mod project;
pub mod report;
pub mod unity;
