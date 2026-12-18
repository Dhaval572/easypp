//! Keep local executables and their relative library and data paths alive
//! across concurrent rebuilds and cleanup. Build commands replace old files
//! before writing, so hard links retain the version selected under the lock.

use easypp_build::{
    builder,
    project::{Project, Target},
};
use easypp_core::{cross, generated, layout, options::Options, process, ui};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

pub struct Stage {
    build: PathBuf,
    dir: tempfile::TempDir,
}

impl Stage {
    /// Create the stable parent before compilation because the project root
    /// can be an include path via -I. Allocate the temporary stage only after
    /// the build succeeds, so an interrupted compiler leaves no stage behind.
    pub fn prepare(project: &Project) -> Result<(), String> {
        generated::ensure_ignored_directory(&project.root.join(layout::RUNTIME_DIR))
            .map_err(|error| format!("cannot prepare runtime directory: {error}"))
    }

    pub fn new(project: &Project, opts: &Options) -> Result<Self, String> {
        let base = project.root.join(layout::RUNTIME_DIR);
        let dir = generated::check_directory(&base, false)
            .and_then(|()| tempfile::tempdir_in(base))
            .map_err(|error| format!("cannot prepare runtime directory: {error}"))?;
        let stage = Self {
            build: opts.dir(),
            dir,
        };
        let generated = builder::generated_share(opts);
        for catalog in &project.gettext {
            stage.link(&generated.join(catalog.destination()))?;
        }
        if opts.shared {
            for name in project.libs.keys() {
                let path = builder::library_path(opts, name);
                if path.is_file() {
                    stage.link(&path)?;
                }
            }
        }
        let binaries = stage.build.join("bin");
        if std::fs::symlink_metadata(&binaries).is_ok_and(|metadata| metadata.is_dir()) {
            for binary in layout::sorted_entries(&binaries) {
                if std::fs::symlink_metadata(&binary).is_ok_and(|metadata| metadata.is_file()) {
                    stage.link(&binary)?;
                }
            }
        }

        Ok(stage)
    }

    pub fn executable(&self, opts: &Options, target: &Target) -> Result<PathBuf, String> {
        self.link(&builder::exe_path(opts, target))
    }

    fn link(&self, source: &Path) -> Result<PathBuf, String> {
        if !source.starts_with(&self.build) {
            return Err(format!(
                "artifact outside build directory: {}",
                source.display()
            ));
        }
        // Preserve the profile and linkage in paths shown by debuggers.
        let destination = self.dir.path().join(source);
        // Binaries can also be helpers for other executables.
        if !destination.exists() {
            std::fs::create_dir_all(destination.parent().unwrap())
                .and_then(|()| {
                    std::fs::hard_link(source, &destination)
                        .or_else(|_| std::fs::copy(source, &destination).map(|_| ()))
                })
                .map_err(|error| format!("cannot stage {}: {error}", source.display()))?;
        }
        Ok(destination)
    }
}

pub mod testrun;

/// Prepare a native or emulated program with its generated and project data.
pub fn command(root: &Path, exe: &Path, target: Option<&cross::Target>) -> Result<Command, String> {
    let mut command = cross::command(target, exe)?;
    runtime_data(&mut command, root, exe);
    Ok(command)
}

/// Prefer lldb to match the clang toolchain, with gdb as a fallback.
pub fn debug(
    root: &Path,
    exe: &Path,
    args: &[std::ffi::OsString],
    invoked_from: &Path,
) -> Result<ExitCode, String> {
    let mut command;
    if process::in_path("lldb") {
        command = Command::new("lldb");
        command.arg("--");
    } else if process::in_path("gdb") {
        command = Command::new("gdb");
        command.args(["-q", "--args"]);
    } else {
        return Err("no debugger found: install lldb (it comes with LLVM)".into());
    };
    ui::status("Debugging", &exe.display().to_string());
    let exe = root.join(exe);
    runtime_data(&mut command, root, &exe);
    let status = command
        .arg(exe)
        .args(args)
        .current_dir(invoked_from)
        // LeakSanitizer cannot run under a debugger (ptrace); abort on errors
        // so the debugger stops at them.
        .env("ASAN_OPTIONS", "abort_on_error=1:detect_leaks=0")
        .env("UBSAN_OPTIONS", "abort_on_error=1:print_stacktrace=1")
        .status()
        .map_err(|e| format!("cannot start the debugger: {e}"))?;
    Ok(process::exit_code(status))
}

/// Make generated shared data and the project's data/ available at runtime.
fn runtime_data(command: &mut Command, root: &Path, exe: &Path) {
    let generated = exe
        .parent()
        .and_then(Path::parent)
        .map(|build| build.join("gen/share"));
    let mut paths: Vec<_> = generated
        .into_iter()
        .chain(std::iter::once(root.join("data")))
        .filter(|path| path.is_dir())
        .collect();
    if !paths.is_empty() {
        paths.extend(std::env::split_paths(
            &std::env::var_os("XDG_DATA_DIRS")
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| "/usr/local/share:/usr/share".into()),
        ));
        if let Ok(value) = std::env::join_paths(paths) {
            command.env("XDG_DATA_DIRS", value);
        }
    }
}
