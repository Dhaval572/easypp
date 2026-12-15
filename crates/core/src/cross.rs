//! Linux cross toolchains driven by clang `--target`, run under QEMU user mode.
use crate::toolchain;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;

/// How to build modules for, and boot, a target architecture's Linux kernel.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Kernel {
    /// Kbuild `ARCH=` value.
    pub arch: String,
    /// `include/config/auto.conf` line that confirms the kernel tree's architecture.
    pub config: String,
    /// Bootable image relative to the kernel build tree.
    pub image: String,
    /// QEMU system emulator and its board arguments.
    pub qemu: String,
    #[serde(default)]
    pub machine: Vec<String>,
    pub console: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Arch {
    #[serde(default)]
    aliases: Vec<String>,
    qemu: Option<String>,
    kernel: Option<Kernel>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    arch: BTreeMap<String, Arch>,
}

static CATALOG: LazyLock<Catalog> = LazyLock::new(|| {
    toml::from_str(include_str!("targets.toml")).expect("valid built-in target catalog")
});

fn arch_entry(arch: &str) -> Option<&'static Arch> {
    CATALOG.arch.get(arch).or_else(|| {
        CATALOG
            .arch
            .values()
            .find(|entry| entry.aliases.iter().any(|alias| alias == arch))
    })
}

/// A Linux target named by its GNU triple, such as `aarch64-linux-gnu`,
/// `arm-linux-gnueabihf`, or `riscv64-linux-gnu`.
#[derive(Debug)]
pub struct Target {
    pub triple: String,
    pub sysroot: PathBuf,
}

/// A basic spelling check only. The selected compiler validates the target
/// itself, so each toolchain family keeps its own target grammar; easypp
/// forwards the string unchanged.
fn validate_triple(triple: &str) -> Result<(), String> {
    let valid_chars = triple
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'));
    let mut parts = triple.split('-');
    let arch = parts.next().unwrap_or_default();
    if !valid_chars || arch.is_empty() || parts.next().is_none() {
        return Err(format!(
            "unsupported target {triple:?}. Use a target triple such as aarch64-linux-gnu, x86_64-windows-gnu, or aarch64-apple-darwin."
        ));
    }
    Ok(())
}

impl Target {
    pub fn new(triple: String, path: Option<PathBuf>, kernel_build: bool) -> Result<Self, String> {
        validate_triple(&triple)?;
        // Zig carries its own libc and headers, so a zig cross build has no
        // sysroot to check even when the user passes --sysroot.
        let allow_missing = (kernel_build && path.is_none()) || toolchain::zig_cross();
        let requested = path.unwrap_or_else(|| Path::new("/usr").join(&triple));
        let sysroot = requested.canonicalize().unwrap_or(requested);
        if sysroot == Path::new("/") {
            return Err(format!(
                "The {triple} sysroot must be a separate target directory. Pass --sysroot DIR."
            ));
        }
        let target = Self { triple, sysroot };
        if !allow_missing {
            target.check_sysroot()?;
        }
        Ok(target)
    }

    /// The architecture component of the triple, such as `aarch64`.
    pub fn arch(&self) -> &str {
        self.triple.split('-').next().unwrap_or_default()
    }

    /// Kernel module support for architectures with a known QEMU board.
    pub fn kernel(&self) -> Option<&'static Kernel> {
        arch_entry(self.arch()).and_then(|entry| entry.kernel.as_ref())
    }

    /// QEMU user-mode emulator name for this architecture.
    fn qemu_user(&self) -> &str {
        arch_entry(self.arch())
            .and_then(|entry| entry.qemu.as_deref())
            .unwrap_or_else(|| self.arch())
    }

    /// Architectures with kernel-module support, for error messages.
    pub fn kernel_arches() -> Vec<&'static str> {
        CATALOG
            .arch
            .iter()
            .filter(|(_, entry)| entry.kernel.is_some())
            .map(|(name, _)| name.as_str())
            .collect()
    }

    pub fn check_sysroot(&self) -> Result<(), String> {
        if !self.sysroot.is_dir() {
            return Err(format!(
                "{} sysroot {} is unavailable. Install the {} Linux SDK or pass --sysroot DIR.",
                self.triple,
                self.sysroot.display(),
                self.triple
            ));
        }
        Ok(())
    }

    pub fn flags(&self) -> [String; 2] {
        [
            format!("--target={}", self.triple),
            format!("--sysroot={}", self.sysroot.display()),
        ]
    }

    pub fn build_dir(&self) -> PathBuf {
        let mut hash = DefaultHasher::new();
        self.sysroot.hash(&mut hash);
        Path::new(crate::layout::BUILD_DIR)
            .join(&self.triple)
            .join(format!("{:016x}", hash.finish()))
    }

    fn lib_dirs(&self) -> impl Iterator<Item = PathBuf> + '_ {
        [
            Path::new("lib").join(&self.triple),
            Path::new("usr/lib").join(&self.triple),
        ]
        .into_iter()
        .chain(["lib64", "usr/lib64", "lib", "usr/lib"].map(PathBuf::from))
    }

    pub fn pkg_config_dirs(&self) -> Vec<PathBuf> {
        self.lib_dirs()
            .chain(["usr/share", "share"].map(PathBuf::from))
            .map(|dir| self.sysroot.join(dir).join("pkgconfig"))
            .collect()
    }

    /// `-L` entries for the sysroot library directories that exist.
    pub fn search_dirs(&self) -> Vec<String> {
        self.lib_dirs()
            .map(|dir| self.sysroot.join(dir))
            .filter(|dir| dir.is_dir())
            .map(|dir| format!("-L{}", dir.display()))
            .collect()
    }

    pub fn link_flags(&self) -> impl Iterator<Item = String> + '_ {
        self.flags().into_iter().chain(self.search_dirs())
    }

    pub fn pkg_config(&self, dirs: &[PathBuf]) -> Command {
        let mut command = Command::new("pkg-config");
        command
            .env_remove("PKG_CONFIG_PATH")
            .env(
                "PKG_CONFIG_LIBDIR",
                std::env::join_paths(dirs).unwrap_or_default(),
            )
            .env("PKG_CONFIG_SYSROOT_DIR", &self.sysroot);
        command
    }

    pub fn emulator(&self) -> Result<PathBuf, String> {
        let qemu = format!("qemu-{}", self.qemu_user());
        [qemu.clone(), format!("{qemu}-static")]
            .iter()
            .find_map(|name| crate::process::find_in_path(name))
            .ok_or_else(|| {
                format!(
                    "{} programs need {qemu} on PATH. Install QEMU user-mode tools to run or test this target.",
                    self.triple
                )
            })
    }
}

pub fn command(target: Option<&Target>, exe: &Path) -> Result<Command, String> {
    match target {
        Some(target) => {
            let mut command = Command::new(target.emulator()?);
            command.arg("-L").arg(&target.sysroot).arg(exe);
            Ok(command)
        }
        None => Ok(Command::new(exe)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(triple: &str) -> Target {
        Target {
            triple: triple.into(),
            sysroot: PathBuf::from("/nonexistent"),
        }
    }

    #[test]
    fn accepts_well_spelled_triples() {
        for triple in [
            "aarch64-linux-gnu",
            "arm-linux-gnueabihf",
            "riscv64-unknown-linux-gnu",
            "x86_64-linux-musl",
            "x86_64-windows-gnu",
            "aarch64-apple-darwin",
        ] {
            assert!(validate_triple(triple).is_ok(), "{triple}");
        }
        for triple in ["", "aarch64", "x86_64-linux gnu", "../linux"] {
            assert!(validate_triple(triple).is_err(), "{triple}");
        }
    }

    #[test]
    fn maps_architectures_to_qemu_and_kernel() {
        assert_eq!(target("aarch64-linux-gnu").qemu_user(), "aarch64");
        assert_eq!(target("armv7l-linux-gnueabihf").qemu_user(), "arm");
        assert_eq!(target("i686-linux-gnu").qemu_user(), "i386");
        assert_eq!(target("powerpc64le-linux-gnu").qemu_user(), "ppc64le");
        assert_eq!(target("riscv64-linux-gnu").qemu_user(), "riscv64");
        assert_eq!(target("aarch64-linux-gnu").kernel().unwrap().arch, "arm64");
        assert_eq!(
            Target::kernel_arches(),
            ["aarch64", "arm", "riscv64", "x86_64"]
        );
        assert_eq!(target("arm-linux-gnueabihf").kernel().unwrap().arch, "arm");
        assert!(target("s390x-linux-gnu").kernel().is_none());
        assert_eq!(target("s390x-linux-gnu").qemu_user(), "s390x");
    }

    #[test]
    fn library_dirs_follow_the_triple() {
        let dirs = target("riscv64-linux-gnu").pkg_config_dirs();
        assert_eq!(
            dirs[1],
            Path::new("/nonexistent/usr/lib/riscv64-linux-gnu/pkgconfig")
        );
    }
}
