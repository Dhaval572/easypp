//! Target toolchains and optional SDKs, with QEMU user mode for Linux.
use crate::{source::Lang, toolchain, ui};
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

/// A compiler target and its external SDK, if one is available.
#[derive(Debug)]
pub struct Target {
    pub triple: String,
    pub sysroot: Option<PathBuf>,
    pub mxe: Option<Mxe>,
}

#[derive(Debug)]
pub struct Mxe {
    /// Only an explicit MXE_ROOT authorizes building recipes in a checkout.
    pub checkout: Option<PathBuf>,
    pub pkg_config: PathBuf,
    cc: toolchain::Compiler,
    cxx: toolchain::Compiler,
}

impl Mxe {
    fn target(triple: &str, path: Option<PathBuf>) -> Result<Target, String> {
        let checkout = std::env::var_os("MXE_ROOT")
            .filter(|p| !p.is_empty())
            .map(|p| {
                Path::new(&p)
                    .canonicalize()
                    .map_err(|e| format!("cannot open MXE_ROOT: {e}"))
            })
            .transpose()?;
        let prefix = if let Some(path) = path {
            let sdk = path
                .canonicalize()
                .map_err(|e| format!("cannot open MXE sysroot: {e}"))?;
            if !sdk.ends_with(triple) || !sdk.is_dir() {
                return Err(format!(
                    "MXE --sysroot must point to the {triple} directory"
                ));
            }
            sdk.parent().unwrap().to_owned()
        } else if let Some(root) = &checkout {
            root.join("usr")
        } else {
            crate::process::executable_in_path(&format!("{triple}-gcc"))
                .and_then(|path| path.parent()?.parent().map(Path::to_owned))
                .ok_or_else(|| {
                    format!("set MXE_ROOT to an MXE checkout or put {triple}-gcc on PATH")
                })?
        };
        let bin = prefix.join("bin");
        let driver = |name| {
            toolchain::Compiler::new(&bin.join(format!("{triple}-{name}")).to_string_lossy())
        };
        let mxe = Self {
            checkout: checkout.filter(|dir| dir.join("usr") == prefix),
            pkg_config: bin.join(format!("{triple}-pkg-config")),
            cc: driver("gcc"),
            cxx: driver("g++"),
        };
        Ok(Target {
            sysroot: Some(prefix.join(triple)),
            triple: triple.into(),
            mxe: Some(mxe),
        })
    }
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

/// A compiler resource directory often contains only built-in headers.
/// Use it as an SDK only when it also contains a libc and library layout.
fn compiler_sysroot(triple: &str) -> Option<PathBuf> {
    for lang in [Lang::C, Lang::Cpp] {
        let driver = toolchain::cross_driver(lang);
        let query = |flag: &str| {
            let out = driver
                .command()
                .args(driver.target_args(triple))
                .arg(flag)
                .output()
                .ok()?;
            let path = Path::new(std::str::from_utf8(&out.stdout).ok()?.trim());
            if !out.status.success() || !path.is_absolute() {
                return None;
            }
            path.canonicalize()
                .ok()
                .filter(|dir| dir.is_dir() && dir != Path::new("/"))
        };
        if let Some(root) = query("-print-sysroot") {
            return Some(root);
        }
        if let Some(resource) = query("-print-resource-dir") {
            for root in [resource.join(triple), resource.join("sysroot"), resource] {
                if (root.join("usr/include/stdlib.h").is_file()
                    || root.join("include/stdlib.h").is_file())
                    && ["lib", "lib64", "usr/lib", "usr/lib64"]
                        .iter()
                        .any(|dir| root.join(dir).is_dir())
                    && let Ok(root) = root.canonicalize()
                    && root != Path::new("/")
                {
                    return Some(root);
                }
            }
        }
    }
    None
}

impl Target {
    pub fn new(triple: String, path: Option<PathBuf>, kernel_build: bool) -> Result<Self, String> {
        validate_triple(&triple)?;
        if let Some((arch, linkage)) = triple.split_once("-w64-mingw32.")
            && matches!(arch, "i686" | "x86_64")
            && matches!(linkage, "static" | "shared")
        {
            return Mxe::target(&triple, path);
        }
        let default = Path::new("/usr").join(&triple);
        let sysroot = if let Some(dir) = path.or_else(|| default.is_dir().then_some(default)) {
            let root = dir
                .canonicalize()
                .ok()
                .filter(|p| p.is_dir())
                .ok_or_else(|| {
                    format!(
                        "{triple} sysroot {} is unavailable. Pass --sysroot DIR.",
                        dir.display()
                    )
                })?;
            if root == Path::new("/") {
                return Err(format!(
                    "The {triple} sysroot must be a separate target directory. Pass --sysroot DIR."
                ));
            }
            Some(root)
        } else {
            compiler_sysroot(&triple)
        };
        if sysroot.is_none() && !kernel_build {
            ui::warn(&format!(
                "No external sysroot found for {triple}. Using compiler defaults. Install the target SDK or pass --sysroot DIR if headers or libraries are missing."
            ));
        }
        Ok(Self {
            triple,
            sysroot,
            mxe: None,
        })
    }

    pub fn description(&self) -> String {
        match &self.sysroot {
            Some(root) => format!("{} (sysroot {})", self.triple, root.display()),
            None => format!("{} (compiler defaults)", self.triple),
        }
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

    pub fn require_sysroot(&self) -> Result<&Path, String> {
        self.sysroot.as_deref().ok_or_else(|| {
            format!(
                "Kernel tests need the {} Linux SDK. Install it or pass --sysroot DIR.",
                self.triple
            )
        })
    }

    pub fn driver(&self, lang: Lang) -> &toolchain::Compiler {
        match (&self.mxe, lang) {
            (Some(mxe), Lang::C) => &mxe.cc,
            (Some(mxe), Lang::Cpp) => &mxe.cxx,
            _ => toolchain::cross_driver(lang),
        }
    }

    pub fn flags(&self, lang: Lang) -> Vec<String> {
        let mut flags = self.driver(lang).target_args(&self.triple);
        if let Some(root) = &self.sysroot {
            flags.push(format!("--sysroot={}", root.display()));
        }
        flags
    }

    pub fn build_dir(&self) -> PathBuf {
        let mut hash = DefaultHasher::new();
        if let Some(root) = &self.sysroot {
            root.hash(&mut hash);
        }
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
        let Some(root) = &self.sysroot else {
            return Vec::new();
        };
        self.lib_dirs()
            .chain(["usr/share", "share"].map(PathBuf::from))
            .map(|dir| root.join(dir).join("pkgconfig"))
            .collect()
    }

    pub fn link_flags(&self, lang: Lang) -> Vec<String> {
        let mut flags = self.flags(lang);
        // Zig applies --sysroot to absolute -L paths itself.
        if let Some(root) = &self.sysroot
            && !toolchain::is_zig(lang)
        {
            for dir in self
                .lib_dirs()
                .map(|dir| root.join(dir))
                .filter(|dir| dir.is_dir())
            {
                flags.push(format!("-L{}", dir.display()));
            }
        }
        flags
    }

    pub fn pkg_config(&self, dirs: &[PathBuf]) -> Command {
        if let Some(mxe) = &self.mxe {
            // MXE owns its search paths and adds --static for static SDKs.
            return Command::new(&mxe.pkg_config);
        }
        let mut command = Command::new("pkg-config");
        command
            .env_remove("PKG_CONFIG_PATH")
            .env(
                "PKG_CONFIG_LIBDIR",
                std::env::join_paths(dirs).unwrap_or_default(),
            )
            .env(
                "PKG_CONFIG_SYSROOT_DIR",
                self.sysroot.as_deref().unwrap_or(Path::new("")),
            );
        command
    }

    pub fn emulator(&self) -> Result<PathBuf, String> {
        if self.mxe.is_some() {
            return Err(
                "MXE builds Windows executables. Run the .exe on Windows or with Wine.".into(),
            );
        }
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
            if let Some(root) = &target.sysroot {
                command.arg("-L").arg(root);
            }
            command.arg(exe);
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
            sysroot: Some(PathBuf::from("/nonexistent")),
            mxe: None,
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
