//! CMake export and native installation share the same package metadata.

mod export;
#[cfg(target_os = "linux")]
pub mod install;
mod package;

pub use export::write as export_cmake;
