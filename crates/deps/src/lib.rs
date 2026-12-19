//! Discovers installed dependencies and plans framework code generation.

pub use easypp_provision::{conan, dependency};

pub mod codegen;
pub mod gettext;
pub mod glib;
pub mod grammar;
pub mod kde;
pub mod protobuf;
pub mod qt;
pub mod requirements;
pub mod soap;
pub mod system;
