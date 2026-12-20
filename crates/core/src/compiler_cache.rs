//! Select a compiler launcher from PATH for compilation jobs.

use crate::process::{executable_in_path, find_in_path};
use crate::toolchain::ENV_FILE_ID;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

const SCCACHE_CACHE_BUSTER: &str = "SCCACHE_C_CUSTOM_CACHE_BUSTER";
const CCACHE_NAMESPACE: &str = "CCACHE_NAMESPACE";

pub(crate) struct CompilerCaches {
    ccache: Option<Launcher>,
    sccache: Option<Launcher>,
}

impl CompilerCaches {
    pub(crate) fn detect() -> Self {
        let ccache = Launcher::detect("ccache");
        let sccache = Launcher::detect("sccache");
        if ccache.is_none() && sccache.is_none() {
            eprintln!("Missing cached build, building from scratch");
        }
        Self { ccache, sccache }
    }

    pub(crate) fn launcher(&self, cmd: &[impl AsRef<OsStr>]) -> Option<&Launcher> {
        // ccache does not support standard C++ modules. sccache can cache
        // Clang modules and defers to the compiler for unsupported options.
        let launcher = if uses_modules(cmd) {
            self.sccache.as_ref()
        } else {
            self.ccache.as_ref().or(self.sccache.as_ref())
        }?;
        if launcher.failed.load(Ordering::Relaxed) {
            return None;
        }
        // Some distributions ship compiler names that already point to a cache.
        if let Some(driver) = cmd[0].as_ref().to_str().and_then(find_in_path)
            && self
                .ccache
                .iter()
                .chain(&self.sccache)
                .any(|cache| cache.executable == driver)
        {
            return None;
        }
        Some(launcher)
    }
}

/// Turn off cache modes that validate only the files opened when an entry was
/// stored. Preprocessing runs again instead, so a header that becomes visible
/// later cannot hit a stale object. ccache calls this the direct mode, and
/// sccache enables its own preprocessor cache mode by default.
///
/// `name` is the cache driver, whether easypp launches it or a masquerade
/// symlink makes it the compiler itself.
pub fn disable_fast_modes(name: &OsStr, command: &mut Command) {
    match name.to_str() {
        Some("ccache") => {
            command.env("CCACHE_NODIRECT", "1");
        }
        Some("sccache") => {
            command.env("SCCACHE_DIRECT", "0");
        }
        _ => {}
    }
}

pub struct Launcher {
    pub path: PathBuf,
    executable: PathBuf,
    name: &'static str,
    failed: AtomicBool,
}

impl Launcher {
    fn detect(name: &'static str) -> Option<Self> {
        let path = executable_in_path(name)?;
        let executable = path.canonicalize().unwrap_or_else(|_| path.clone());
        Some(Self {
            path,
            executable,
            name,
            failed: AtomicBool::new(false),
        })
    }

    pub fn configure(&self, command: &mut Command, args: &[impl AsRef<OsStr>]) -> io::Result<()> {
        disable_fast_modes(OsStr::new(self.name), command);
        let modules = self.name == "sccache" && uses_modules(args);
        let environment = std::env::var_os(ENV_FILE_ID);
        let cluster = crate::toolchain::cluster::identity();
        if !modules && environment.is_none() && cluster.is_none() {
            return Ok(());
        }
        let key = if self.name == "sccache" {
            SCCACHE_CACHE_BUSTER
        } else {
            CCACHE_NAMESPACE
        };
        let inherited = std::env::var_os(key);
        let mut scope = if modules {
            // A Clang BMI can contain absolute references to other BMIs.
            // Keep those cache hits within the checkout that produced them.
            module_cache_key(&std::env::current_dir()?, inherited)
        } else {
            inherited.unwrap_or_default()
        };
        if let Some(environment) = environment {
            scope.push(":easypp-environment:");
            scope.push(environment);
        }
        if let Some(id) = cluster {
            scope.push(":easypp-hpc:");
            scope.push(id);
        }
        command.env(key, scope);
        Ok(())
    }

    pub fn report_error(&self, stderr: &[u8]) -> bool {
        let diagnostics = String::from_utf8_lossy(stderr);
        let error = diagnostics.lines().find_map(|line| {
            line.strip_prefix(self.name)
                .and_then(|line| line.strip_prefix(": error:"))
        });
        if let Some(error) = error {
            self.disable(error.trim_start());
        }
        error.is_some()
    }

    pub fn disable(&self, error: &str) {
        if !self.failed.swap(true, Ordering::Relaxed) {
            crate::ui::warn(&format!(
                "{} failed ({error}). Compiling directly.",
                self.name
            ));
        }
    }
}

fn uses_modules(command: &[impl AsRef<OsStr>]) -> bool {
    command.iter().skip(1).any(|arg| {
        let arg = arg.as_ref().as_encoded_bytes();
        arg == b"--precompile"
            || arg.starts_with(b"-fmodule-file=")
            || arg.starts_with(b"-fmodule-output=")
    })
}

fn module_cache_key(project: &Path, inherited: Option<OsString>) -> OsString {
    let path = project.as_os_str();
    let mut key = inherited.unwrap_or_default();
    key.push(format!("\neasypp-clang-modules:{}:", path.len()));
    key.push(path);
    key
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifies_module_producers_and_consumers() {
        for flag in [
            "--precompile",
            "-fmodule-file=lib=lib.pcm",
            "-fmodule-output=lib.pcm",
        ] {
            assert!(uses_modules(&["clang++", flag].map(String::from)));
        }
        assert!(!uses_modules(
            &["clang++", "-c", "plain.cpp"].map(String::from)
        ));
    }

    #[test]
    fn keeps_module_cache_keys_checkout_specific_and_preserves_user_scope() {
        let first = Path::new("/projects/first");
        let second = Path::new("/projects/second");
        let key = |project, user| module_cache_key(project, Some(OsString::from(user)));
        assert_eq!(key(first, "user"), key(first, "user"));
        assert_ne!(key(first, "user"), key(second, "user"));
        assert_ne!(key(first, "user"), key(first, "other"));
    }
}
