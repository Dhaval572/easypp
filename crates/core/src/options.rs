//! Build options and the process state shared by one invocation.

use crate::compiler_cache::{CompilerCaches, Launcher};
use crate::cross;
use crate::layout::{self, BUILD_DIR};
use std::ffi::OsStr;
use std::fs::File;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

pub struct Options {
    pub environment: Option<String>,
    pub release: bool,
    pub jobs: usize,
    pub verbose: bool,
    pub explain: bool,
    /// Use `build/easypp.db` to skip re-detection and re-scanning.
    pub cache: bool,
    /// Allow easypp to install missing dependencies.
    pub provision: bool,
    /// AddressSanitizer + UndefinedBehaviorSanitizer in debug builds.
    pub sanitize: bool,
    pub shared: bool,
    pub cross: Option<cross::Target>,
    pub kernel_build: Option<PathBuf>,
    pub board: Option<String>,
    project_lock: Option<Arc<layout::ProjectLock>>,
    compiler_caches: OnceLock<CompilerCaches>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            environment: None,
            release: false,
            jobs: std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get),
            verbose: false,
            explain: false,
            cache: cfg!(unix),
            provision: true,
            sanitize: cfg!(target_os = "linux"),
            shared: false,
            cross: None,
            kernel_build: None,
            board: None,
            project_lock: None,
            compiler_caches: OnceLock::new(),
        }
    }
}

impl Options {
    pub fn explain_rebuild(&self, output: &Path, reason: impl std::fmt::Display) {
        if self.explain {
            crate::ui::status("Rebuilding", &format!("{} ({reason})", output.display()));
        }
    }

    pub fn lock_project(&mut self, root: &Path) -> Result<(), String> {
        self.project_lock = Some(Arc::new(layout::lock_project(root)?));
        Ok(())
    }

    pub fn project_lock(&self) -> Option<&File> {
        self.project_lock.as_ref().map(|lock| &lock.file)
    }

    pub fn release_project(&mut self) {
        self.project_lock = None;
    }

    pub fn compiler_launcher(&self, command: &[impl AsRef<OsStr>]) -> Option<&Launcher> {
        self.compiler_caches
            .get_or_init(CompilerCaches::detect)
            .launcher(command)
    }

    /// A writer must hold the project lock until it exits, even if easypp dies.
    pub fn build_command(&self, program: impl AsRef<OsStr>) -> Command {
        let mut command = Command::new(program);
        let Some(lock) = &self.project_lock else {
            return command;
        };
        command.env(layout::LOCKED_PROJECTS, &lock.ancestors);
        #[cfg(unix)]
        {
            let lock = Arc::clone(lock);
            // SAFETY: The child only calls fcntl on the live lock descriptor.
            // Changing its close-on-exec flag here leaves the parent's flag intact.
            unsafe {
                command.pre_exec(move || {
                    rustix::io::fcntl_setfd(&lock.file, rustix::io::FdFlags::empty())
                        .map_err(Into::into)
                });
            }
        }
        command
    }

    pub fn sanitizers(&self) -> bool {
        !self.release && self.sanitize && self.cross.is_none()
    }

    pub fn profile(&self) -> &'static str {
        if self.release { "release" } else { "debug" }
    }

    pub fn dir(&self) -> PathBuf {
        self.cache_dir().join(self.profile())
    }

    pub fn named_environment(&self) -> Option<&str> {
        self.environment.as_deref().filter(|name| *name != "local")
    }

    pub fn environment_dir(&self) -> PathBuf {
        match self.named_environment() {
            Some(name) => Path::new(BUILD_DIR).join("environment").join(name),
            None => BUILD_DIR.into(),
        }
    }

    pub fn cache_dir(&self) -> PathBuf {
        let dir = self
            .cross
            .as_ref()
            .map_or_else(|| self.environment_dir(), cross::Target::build_dir);
        if self.shared {
            Path::new(BUILD_DIR)
                .join("shared")
                .join(dir.strip_prefix(BUILD_DIR).unwrap())
        } else {
            dir
        }
    }
}
