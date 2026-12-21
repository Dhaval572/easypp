//! Linux kernel modules, bare-metal firmware, and their QEMU runners.

use std::path::{Path, PathBuf};
use std::process::Command;

fn entries(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let error = |e| format!("cannot read {}: {e}", dir.display());
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(error)? {
        let entry = entry.map_err(error)?;
        if !entry.file_name().as_encoded_bytes().starts_with(b".") {
            files.push(entry.path());
        }
    }
    files.sort();
    Ok(files)
}

/// Both guest types run with just a serial console and no virtual network.
fn qemu(emulator: &str, machine: &[String], image: &Path) -> Command {
    let mut command = Command::new(emulator);
    command
        .args(["-nic", "none"])
        .args(machine)
        .args(["-display", "none", "-serial", "stdio", "-monitor", "none"])
        .args(["-no-reboot", "-kernel"])
        .arg(image);
    command
}

pub mod firmware;

#[cfg(target_os = "linux")]
#[path = "kernel.rs"]
mod linux_kernel;

pub mod kernel {
    pub use easypp_core::layout::KERNEL_DIR as SOURCE_DIR;

    #[cfg(target_os = "linux")]
    pub use super::linux_kernel::{
        build, build_tree, lint_headers, module_names, needs_build_tree, test,
    };
}
