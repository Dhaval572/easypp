//! Linux kernel modules, bare-metal firmware, and their QEMU runners.

pub mod firmware;

#[cfg(target_os = "linux")]
#[path = "kernel.rs"]
mod linux_kernel;

pub mod kernel {
    pub const SOURCE_DIR: &str = "src/kernel-module";

    #[cfg(target_os = "linux")]
    pub use super::linux_kernel::{build, test};
}
