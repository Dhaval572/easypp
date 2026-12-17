//! Executable lookup and metadata used to invalidate cached build state.

use std::io::{self, Read, Seek};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::time::{Duration, Instant};
use std::{ffi::OsStr, fs};

pub const PROGRESS_INTERVAL: Duration = Duration::from_secs(10);

/// Wait for a child to exit and report elapsed time at regular intervals.
pub fn wait_with_progress(
    child: &mut Child,
    interval: Duration,
    mut progress: impl FnMut(Duration),
) -> io::Result<ExitStatus> {
    let start = Instant::now();
    let mut next = interval;
    #[cfg(target_os = "linux")]
    if let Some(pid) = rustix::process::Pid::from_raw(i32::try_from(child.id()).unwrap_or_default())
        && let Ok(fd) = rustix::process::pidfd_open(pid, rustix::process::PidfdFlags::empty())
    {
        use rustix::event::{PollFd, PollFlags, Timespec, poll};
        use rustix::io::Errno;

        let mut fds = [PollFd::new(&fd, PollFlags::IN)];
        loop {
            let delay = next.saturating_sub(start.elapsed());
            let Ok(timeout) = Timespec::try_from(delay) else {
                break;
            };
            match poll(&mut fds, Some(&timeout)) {
                Ok(0) => {
                    let elapsed = start.elapsed();
                    progress(elapsed);
                    next = elapsed.saturating_add(interval);
                }
                Ok(_) if fds[0].revents().intersects(PollFlags::IN | PollFlags::HUP) => {
                    return child.wait();
                }
                Err(Errno::INTR) => {}
                _ => break,
            }
        }
    }

    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        let elapsed = start.elapsed();
        if elapsed >= next {
            progress(elapsed);
            next = elapsed + interval;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Capture output while reporting progress. Files keep both output streams
/// separate without filling a pipe while the parent waits.
pub fn output_with_progress(
    command: &mut Command,
    progress: impl FnMut(Duration),
) -> io::Result<Output> {
    let (Ok(mut stdout), Ok(mut stderr)) = (tempfile::tempfile(), tempfile::tempfile()) else {
        return command.output();
    };
    let mut child = command
        .stdin(Stdio::null())
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?)
        .spawn()?;
    let status = wait_with_progress(&mut child, PROGRESS_INTERVAL, progress)?;
    let mut output = Output {
        status,
        stdout: Vec::new(),
        stderr: Vec::new(),
    };
    stdout.rewind()?;
    stderr.rewind()?;
    stdout.read_to_end(&mut output.stdout)?;
    stderr.read_to_end(&mut output.stderr)?;
    Ok(output)
}

pub fn in_path(program: &str) -> bool {
    find_in_path(program).is_some()
}

pub fn find_in_path(program: &str) -> Option<PathBuf> {
    executable_in_path(program).map(|path| fs::canonicalize(&path).unwrap_or(path))
}

pub fn executable_in_path(program: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .find_map(|dir| executable_file(&dir.join(program)))
        .and_then(|path| std::path::absolute(path).ok())
}

/// Resolve a compiler driver without picking a ccache or sccache masquerade.
/// Some distributions put compiler-named cache symlinks earlier on PATH.
pub fn compiler_in_path(program: &str) -> Option<PathBuf> {
    if Path::new(program).components().count() > 1 {
        return Path::new(program).is_file().then(|| PathBuf::from(program));
    }
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths).find_map(|dir| {
        let path = executable_file(&dir.join(program))?;
        let path = std::path::absolute(path).ok()?;
        let canonical = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if matches!(
            canonical.file_name().and_then(OsStr::to_str),
            Some("ccache" | "sccache")
        ) {
            None
        } else {
            Some(path)
        }
    })
}

#[cfg(unix)]
fn executable_file(path: &Path) -> Option<PathBuf> {
    (path.is_file() && rustix::fs::access(path, rustix::fs::Access::EXEC_OK).is_ok())
        .then(|| path.to_path_buf())
}

#[cfg(windows)]
fn executable_file(path: &Path) -> Option<PathBuf> {
    if path.extension().is_none() {
        let path = path.with_extension("exe");
        path.is_file().then_some(path)
    } else {
        path.is_file().then(|| path.to_path_buf())
    }
}

pub fn program_path(program: &OsStr) -> Option<PathBuf> {
    if Path::new(program).components().count() > 1 {
        fs::canonicalize(program).ok()
    } else {
        program.to_str().and_then(find_in_path)
    }
}

pub fn program_identity(program: impl AsRef<OsStr>) -> String {
    let program = program.as_ref();
    let path = program_path(program);
    format!(
        "{} {path:?} {}",
        program.to_string_lossy(),
        file_stamp(path.as_deref())
    )
}

/// "mtime size" of a file or folder, or "missing".
pub fn file_stamp(path: Option<&Path>) -> String {
    let Some(meta) = path.and_then(|p| fs::metadata(p).ok()) else {
        return "missing".into();
    };
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    format!("{mtime} {}", meta.len())
}
