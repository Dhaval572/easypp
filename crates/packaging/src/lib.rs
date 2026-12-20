//! CMake export and native installation share the same package metadata.

mod export;
pub mod install;
mod package;

pub use export::write as export_cmake;
