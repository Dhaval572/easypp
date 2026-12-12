//! Runs test programs: in parallel, with a time limit each, output shown only
//! for the ones that fail.

use easypp_core::{cross, layout, parallel, ui};
#[cfg(unix)]
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
#[cfg(unix)]
use rustix::process::{Pid, Signal, WaitId, WaitIdOptions, kill_process_group, waitid};
use std::fmt::Write as _;
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::fd::AsFd;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const OUTPUT_LIMIT: usize = 256 * 1024;
const RESULTS_SCHEMA_VERSION: u64 = 1;

pub struct Test {
    pub name: String,
    pub exe: PathBuf,
    /// Links Qt, so it runs with Qt's test defaults.
    pub qt: bool,
}

/// Qt tests run without a display and report Qt's own warnings. Without a
/// platform, Qt aborts before the first test function; without stderr
/// logging, it sends the reason to the system journal. Variables the user
/// set win, so `QT_QPA_PLATFORM=xcb easypp test` shows the windows.
pub const QT_TEST_ENVIRONMENT: [(&str, &str); 2] = [
    ("QT_QPA_PLATFORM", "offscreen"),
    ("QT_FORCE_STDERR_LOGGING", "1"),
];

fn test_environment(command: &mut std::process::Command, test: &Test) {
    if test.qt {
        for (name, value) in QT_TEST_ENVIRONMENT {
            if std::env::var_os(name).is_none() {
                command.env(name, value);
            }
        }
    }
}

/// Keep tests, their shared libraries, and already built project programs
/// available after the project lock is released.
pub fn snapshot(
    root: &Path,
    tests: &mut [Test],
    libraries: impl Iterator<Item = PathBuf>,
    binaries: &Path,
    catalogs: impl Iterator<Item = (PathBuf, PathBuf)>,
) -> std::result::Result<tempfile::TempDir, String> {
    let stage = tempfile::Builder::new()
        .prefix(".easypp-tests-")
        .tempdir_in(root)
        .map_err(|error| format!("cannot prepare test executables: {error}"))?;
    let link = |source: &Path, relative: &Path| {
        let destination = stage.path().join(relative);
        std::fs::create_dir_all(destination.parent().unwrap())
            .and_then(|()| {
                std::fs::hard_link(source, &destination)
                    .or_else(|_| std::fs::copy(source, &destination).map(|_| ()))
            })
            .map_err(|error| format!("cannot stage {} for testing: {error}", source.display()))?;
        Ok::<_, String>(destination)
    };
    for (source, relative) in catalogs {
        link(&source, &relative)?;
    }
    for lib in libraries.filter(|path| path.is_file()) {
        link(&lib, &Path::new("lib").join(lib.file_name().unwrap()))?;
    }
    if std::fs::symlink_metadata(binaries).is_ok_and(|metadata| metadata.is_dir()) {
        for binary in layout::sorted_entries(binaries) {
            if std::fs::symlink_metadata(&binary).is_ok_and(|metadata| metadata.is_file()) {
                link(&binary, &Path::new("bin").join(binary.file_name().unwrap()))?;
            }
        }
    }
    for test in tests {
        test.exe = link(
            &test.exe,
            &Path::new("tests").join(test.exe.file_name().unwrap()),
        )?;
    }
    Ok(stage)
}

enum Outcome {
    Passed,
    Failed(ExitStatus),
    TimedOut,
    Interrupted,
    Error(String),
}

struct Result {
    name: String,
    outcome: Outcome,
    output: Vec<u8>,
    took: Duration,
}

pub struct Suite {
    results: Vec<Result>,
    selected: usize,
    interrupted: bool,
    took: Duration,
}

impl Suite {
    pub fn passed(&self) -> bool {
        !self.interrupted
            && self
                .results
                .iter()
                .all(|result| matches!(result.outcome, Outcome::Passed))
    }

    fn markdown(&self) -> String {
        let mut passed = 0;
        let mut failed = 0;
        let mut timed_out = 0;
        let mut interrupted = 0;
        let mut details = String::new();
        for result in &self.results {
            let outcome = match &result.outcome {
                Outcome::Error(_) => {
                    failed += 1;
                    "Execution error".to_owned()
                }
                Outcome::Passed => {
                    passed += 1;
                    "Passed".to_owned()
                }
                Outcome::Failed(status) => {
                    failed += 1;
                    format!("Failed ({})", describe(*status))
                }
                Outcome::TimedOut => {
                    timed_out += 1;
                    "Timed out".to_owned()
                }
                Outcome::Interrupted => {
                    interrupted += 1;
                    "Interrupted".to_owned()
                }
            };
            let name = markdown_text(&result.name);
            writeln!(
                details,
                "### {name}\n\n{outcome} ({:.2} s)\n",
                result.took.as_secs_f64()
            )
            .unwrap();
            if let Outcome::Error(message) = &result.outcome {
                write_code_block(&mut details, message);
            }
            if !result.output.is_empty() {
                write_code_block(&mut details, &String::from_utf8_lossy(&result.output));
            }
        }
        let not_run = self.selected - self.results.len();
        let status = if self.interrupted {
            "Interrupted"
        } else if self.passed() {
            "Passed"
        } else {
            "Failed"
        };
        format!(
            "# Test results\n\n**{status}** in {:.2} s\n\n{passed} passed, {failed} failed, {timed_out} timed out, {interrupted} interrupted, {not_run} not run.\n\n{details}",
            self.took.as_secs_f64()
        )
    }
}

fn markdown_text(text: &str) -> String {
    let mut escaped = String::new();
    for ch in text.chars() {
        if ch.is_ascii_punctuation() {
            escaped.push('\\');
        }
        escaped.push(if ch.is_control() { ' ' } else { ch });
    }
    escaped
}

fn write_code_block(markdown: &mut String, text: &str) {
    for line in text.lines() {
        writeln!(markdown, "    {line}").unwrap();
    }
    markdown.push('\n');
}

pub enum Phase {
    Setup,
    Build,
    Run,
}

pub struct ResultFile {
    path: PathBuf,
    staged: tempfile::NamedTempFile,
    pub phase: Phase,
}

impl ResultFile {
    pub fn new(path: &Path) -> std::result::Result<Self, String> {
        let path = std::env::current_dir()
            .map_err(|error| error.to_string())?
            .join(path);
        match std::fs::symlink_metadata(&path) {
            Ok(_) => Err(format!(
                "test results file already exists: {}",
                path.display()
            )),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let directory = path.parent().ok_or("test results need a file path")?;
                let mut builder = tempfile::Builder::new();
                #[cfg(unix)]
                builder.permissions(std::fs::Permissions::from_mode(0o666));
                #[cfg(windows)]
                builder.prefix(".easypp-test-results-");
                let staged = builder.tempfile_in(directory).map_err(|error| {
                    format!(
                        "cannot prepare test results file {}: {error}",
                        path.display()
                    )
                })?;
                Ok(Self {
                    path,
                    staged,
                    phase: Phase::Setup,
                })
            }
            Err(error) => Err(format!(
                "cannot access test results file {}: {error}",
                path.display()
            )),
        }
    }

    pub fn write_error(self, message: &str) -> std::result::Result<(), String> {
        let phase = match self.phase {
            Phase::Setup => "setup",
            Phase::Build => "build",
            Phase::Run => "run",
        };
        if self.is_markdown() {
            let mut content = format!("# Test results\n\n**Error during {phase}**\n\n");
            write_code_block(&mut content, message);
            return self.write(&content);
        }
        self.write_json(serde_json::json!({
            "schema_version": RESULTS_SCHEMA_VERSION,
            "status": "error",
            "passed": false,
            "error": { "phase": phase, "message": message },
            "tests": [],
        }))
    }

    pub fn write_suite(self, suite: &Suite) -> std::result::Result<(), String> {
        if self.is_markdown() {
            return self.write(&suite.markdown());
        }
        let mut errors = Vec::new();
        let tests: Vec<_> = suite
            .results
            .iter()
            .map(|result| {
                let (outcome, exit_code, signal) = match &result.outcome {
                    Outcome::Passed => ("passed", Some(0), None),
                    Outcome::Failed(status) => ("failed", status.code(), exit_signal(*status)),
                    Outcome::TimedOut => ("timed_out", None, None),
                    Outcome::Interrupted => ("interrupted", None, None),
                    Outcome::Error(_) => ("error", None, None),
                };
                let mut test = serde_json::json!({
                    "name": result.name,
                    "outcome": outcome,
                    "exit_code": exit_code,
                    "signal": signal,
                    "duration_ms": result.took.as_millis(),
                    "output": String::from_utf8_lossy(&result.output),
                });
                if let Outcome::Error(message) = &result.outcome {
                    errors.push(format!("{}: {message}", result.name));
                    test["error"] = serde_json::json!(message);
                }
                test
            })
            .collect();
        let mut report = serde_json::json!({
            "schema_version": RESULTS_SCHEMA_VERSION,
            "status": "completed",
            "passed": suite.passed(),
            "interrupted": suite.interrupted,
            "not_run": suite.selected - tests.len(),
            "duration_ms": suite.took.as_millis(),
            "tests": tests,
        });
        if !errors.is_empty() {
            report["status"] = serde_json::json!("error");
            report["error"] = serde_json::json!({ "phase": "run", "message": errors.join("\n") });
        }
        self.write_json(report)
    }

    fn is_markdown(&self) -> bool {
        self.path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
    }

    fn write_json(self, report: serde_json::Value) -> std::result::Result<(), String> {
        let mut content =
            serde_json::to_string_pretty(&report).map_err(|error| error.to_string())?;
        content.push('\n');
        self.write(&content)
    }

    fn write(mut self, content: &str) -> std::result::Result<(), String> {
        let error = |error| {
            format!(
                "cannot write test results to {}: {error}",
                self.path.display()
            )
        };
        self.staged.write_all(content.as_bytes()).map_err(error)?;
        self.staged
            .persist_noclobber(&self.path)
            .map_err(|failure| error(failure.error))?;
        ui::status("Wrote", &self.path.display().to_string());
        Ok(())
    }
}

/// Runs every test from `root`, `jobs` at a time.
pub fn run(
    tests: &[Test],
    args: &[String],
    root: &Path,
    jobs: usize,
    timeout: Duration,
    cross: Option<&cross::Target>,
) -> std::result::Result<Suite, String> {
    let s = if tests.len() == 1 { "" } else { "s" };
    eprintln!("\nrunning {} test{s}", tests.len());

    let start = Instant::now();
    let results: Mutex<Vec<Result>> = Mutex::new(Vec::new());
    let interrupted = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&interrupted);
    ctrlc::set_handler(move || flag.store(true, Ordering::Relaxed))
        .map_err(|e| format!("cannot handle test interruption: {e}"))?;

    parallel::for_each_while(
        tests.iter(),
        jobs,
        || !interrupted.load(Ordering::Relaxed),
        |test| {
            let result = run_one(test, args, root, timeout, cross, &interrupted);
            let label = match result.outcome {
                Outcome::Passed => ui::green("ok"),
                Outcome::Failed(_) => ui::red("FAILED"),
                Outcome::TimedOut => ui::red("TIMEOUT"),
                Outcome::Interrupted => ui::red("INTERRUPTED"),
                Outcome::Error(_) => ui::red("ERROR"),
            };
            eprintln!(
                "test {} ... {label} ({:.2}s)",
                result.name,
                result.took.as_secs_f64()
            );
            results.lock().unwrap().push(result);
        },
    );

    let mut results = results.into_inner().unwrap();
    results.sort_by(|a, b| a.name.cmp(&b.name));
    let failed: Vec<&Result> = results
        .iter()
        .filter(|r| !matches!(r.outcome, Outcome::Passed))
        .collect();
    for r in &failed {
        let why = match &r.outcome {
            Outcome::Failed(status) => describe(*status),
            Outcome::Error(message) => message.clone(),
            Outcome::TimedOut => format!("killed after {}s; see --timeout", timeout.as_secs()),
            Outcome::Interrupted => "test run interrupted".into(),
            Outcome::Passed => unreachable!(),
        };
        eprintln!("\n---- {} ({why}) ----", r.name);
        eprint!("{}", String::from_utf8_lossy(&r.output));
    }

    let failed_count = failed.len();
    let suite = Suite {
        selected: tests.len(),
        interrupted: interrupted.load(Ordering::Relaxed),
        took: start.elapsed(),
        results,
    };
    let result = if suite.passed() {
        ui::green("ok")
    } else {
        ui::red("FAILED")
    };
    eprintln!(
        "\ntest result: {result}. {} passed; {} failed; finished in {:.2}s",
        suite.results.len() - failed_count,
        failed_count,
        suite.took.as_secs_f64()
    );
    Ok(suite)
}

#[cfg(unix)]
fn run_one(
    test: &Test,
    args: &[String],
    root: &Path,
    timeout: Duration,
    cross: Option<&cross::Target>,
    interrupted: &AtomicBool,
) -> Result {
    let start = Instant::now();
    let child = cross::command(cross, &test.exe).and_then(|mut command| {
        crate::runtime_data(&mut command, root, &test.exe);
        test_environment(&mut command, test);
        command
            .args(args)
            .current_dir(root)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .map_err(|e| format!("cannot run {}: {e}", test.exe.display()))
    });
    let mut child = match child {
        Ok(child) => child,
        Err(message) => {
            return Result {
                name: test.name.clone(),
                outcome: Outcome::Error(message),
                output: Vec::new(),
                took: start.elapsed(),
            };
        }
    };

    let pid = Pid::from_child(&child);
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let (mut out, mut err) = (Capture::default(), Capture::default());
    let waited = (|| -> io::Result<Option<Outcome>> {
        nonblocking(&stdout)?;
        nonblocking(&stderr)?;
        let options = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
        loop {
            // Leave the child PID allocated until the process group is cleaned up.
            match waitid(WaitId::Pid(pid), options) {
                Ok(Some(_)) => return Ok(None),
                Ok(None) | Err(rustix::io::Errno::INTR) => {}
                Err(e) => return Err(e.into()),
            }
            if interrupted.load(Ordering::Relaxed) {
                return Ok(Some(Outcome::Interrupted));
            }
            if start.elapsed() >= timeout {
                return Ok(Some(Outcome::TimedOut));
            }
            out.drain(&mut stdout)?;
            err.drain(&mut stderr)?;
            std::thread::sleep(Duration::from_millis(5));
        }
    })();

    // A test helper may outlive its parent even when the test exits normally.
    // ECHILD means the PID is no longer ours.
    let cleanup = if waited
        .as_ref()
        .is_err_and(|e| e.raw_os_error() == Some(rustix::io::Errno::CHILD.raw_os_error()))
    {
        Ok(())
    } else {
        kill_process_group(pid, Signal::KILL)
    };
    if cleanup.is_err() {
        let _ = child.kill();
    }
    let status = child.wait();
    let mut outcome = (|| {
        let stopped = waited?;
        let status = status?;
        match cleanup {
            Ok(()) | Err(rustix::io::Errno::SRCH) => {}
            // Darwin can return EPERM when the exited leader still holds the group ID.
            #[cfg(target_os = "macos")]
            Err(rustix::io::Errno::PERM) if stopped.is_none() => {}
            Err(error) => return Err(error.into()),
        }
        Ok(stopped.unwrap_or_else(|| {
            if status.success() {
                Outcome::Passed
            } else {
                Outcome::Failed(status)
            }
        }))
    })();
    let mut output = Vec::new();
    if !matches!(outcome, Ok(Outcome::Passed)) {
        // Drain only after successfully configuring the pipes as nonblocking.
        if outcome.is_ok()
            && let Err(error) = out.drain(&mut stdout).and_then(|()| err.drain(&mut stderr))
        {
            outcome = Err(error);
        }
        out.append_to(&mut output, "stdout");
        err.append_to(&mut output, "stderr");
    }
    Result {
        name: test.name.clone(),
        outcome: outcome.unwrap_or_else(|e: io::Error| {
            Outcome::Error(format!("cannot supervise {}: {e}", test.name))
        }),
        output,
        took: start.elapsed(),
    }
}

#[cfg(windows)]
fn run_one(
    test: &Test,
    args: &[String],
    root: &Path,
    timeout: Duration,
    cross: Option<&cross::Target>,
    interrupted: &AtomicBool,
) -> Result {
    let start = Instant::now();
    let (mut out, mut err) = (Capture::default(), Capture::default());
    let outcome = cross::command(cross, &test.exe)
        .and_then(|mut command| {
            crate::runtime_data(&mut command, root, &test.exe);
            test_environment(&mut command, test);
            let mut child = command
                .args(args)
                .current_dir(root)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|error| format!("cannot run {}: {error}", test.exe.display()))?;
            let mut stdout = child.stdout.take().expect("piped stdout");
            let mut stderr = child.stderr.take().expect("piped stderr");
            let mut drain = || {
                out.drain_with(|buffer| read_pipe(&mut stdout, buffer))?;
                err.drain_with(|buffer| read_pipe(&mut stderr, buffer))
            };
            let outcome = (|| {
                loop {
                    drain()?;
                    if let Some(status) = child.try_wait()? {
                        return Ok(if status.success() {
                            Outcome::Passed
                        } else {
                            Outcome::Failed(status)
                        });
                    }
                    let stopped = if interrupted.load(Ordering::Relaxed) {
                        Some(Outcome::Interrupted)
                    } else if start.elapsed() >= timeout {
                        Some(Outcome::TimedOut)
                    } else {
                        None
                    };
                    if let Some(stopped) = stopped {
                        child
                            .kill()
                            .or_else(|error| child.try_wait()?.map(|_| ()).ok_or(error))?;
                        child.wait()?;
                        return Ok(stopped);
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            })();
            if outcome.is_err() {
                let _ = child.kill();
                let _ = child.wait();
            }
            let outcome = outcome.and_then(|outcome| {
                drain()?;
                Ok(outcome)
            });
            outcome.map_err(|error: io::Error| format!("cannot supervise {}: {error}", test.name))
        })
        .unwrap_or_else(Outcome::Error);
    let mut output = Vec::new();
    if !matches!(outcome, Outcome::Passed) {
        out.append_to(&mut output, "stdout");
        err.append_to(&mut output, "stderr");
    }
    Result {
        name: test.name.clone(),
        outcome,
        output,
        took: start.elapsed(),
    }
}

#[cfg(windows)]
fn read_pipe(
    pipe: &mut (impl Read + std::os::windows::io::AsRawHandle),
    buffer: &mut [u8],
) -> io::Result<usize> {
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::ERROR_BROKEN_PIPE;
    use windows_sys::Win32::System::Pipes::PeekNamedPipe;
    let mut available = 0;
    // SAFETY: The handle belongs to the live pipe. Only the available byte count is requested.
    let ok = unsafe {
        PeekNamedPipe(
            pipe.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            &mut available,
            null_mut(),
        )
    };
    if ok == 0 {
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) {
            Ok(0)
        } else {
            Err(error)
        };
    }
    if available == 0 {
        return Ok(0);
    }
    let count = buffer.len().min(available as usize);
    pipe.read(&mut buffer[..count])
}

#[cfg(unix)]
fn nonblocking(pipe: &impl AsFd) -> io::Result<()> {
    fcntl_setfl(pipe, fcntl_getfl(pipe)? | OFlags::NONBLOCK)?;
    Ok(())
}

#[derive(Default)]
struct Capture {
    bytes: Vec<u8>,
    truncated: bool,
}

impl Capture {
    #[cfg(unix)]
    fn drain(&mut self, pipe: &mut impl Read) -> io::Result<()> {
        self.drain_with(|buffer| pipe.read(buffer))
    }

    fn drain_with(
        &mut self,
        mut read: impl FnMut(&mut [u8]) -> io::Result<usize>,
    ) -> io::Result<()> {
        let mut buffer = [0; 8192];
        // A continuously writing child must leave time for the deadline check.
        for _ in 0..16 {
            match read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => {
                    let keep = n.min(OUTPUT_LIMIT - self.bytes.len());
                    self.bytes.extend_from_slice(&buffer[..keep]);
                    self.truncated |= keep < n;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn append_to(self, output: &mut Vec<u8>, stream: &str) {
        output.extend(self.bytes);
        if self.truncated {
            output.extend(
                format!("\n[easypp: {stream} truncated after {OUTPUT_LIMIT} bytes]\n").bytes(),
            );
        }
    }
}

#[cfg(unix)]
fn exit_signal(status: ExitStatus) -> Option<i32> {
    status.signal()
}

#[cfg(windows)]
fn exit_signal(_: ExitStatus) -> Option<i32> {
    None
}

pub fn describe(status: ExitStatus) -> String {
    if let Some(signal) = exit_signal(status) {
        return format!("killed by signal {signal}");
    }
    match status.code() {
        Some(code) => format!("exit code {code}"),
        None => "abnormal exit".into(),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    #[cfg_attr(miri, ignore = "launches a subprocess and installs a signal handler")]
    fn retains_completed_tests_and_each_execution_error() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let tests = [
            Test {
                name: "missing-b".into(),
                exe: root.join("missing-b"),
                qt: false,
            },
            Test {
                name: "pass".into(),
                exe: PathBuf::from("/bin/true"),
                qt: false,
            },
            Test {
                name: "missing-a".into(),
                exe: root.join("missing-a"),
                qt: false,
            },
        ];
        let suite = run(&tests, &[], root, 3, Duration::from_secs(10), None).unwrap();
        assert!(!suite.passed());
        assert!(suite.markdown().contains("### pass\n\nPassed"));
        assert!(suite.markdown().contains(&format!(
            "### {}\n\nExecution error",
            markdown_text("missing-a")
        )));

        let report = root.join("results.json");
        ResultFile::new(&report)
            .unwrap()
            .write_suite(&suite)
            .unwrap();
        let json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(report).unwrap()).unwrap();
        assert_eq!(json["status"], "error");
        assert_eq!(json["error"]["phase"], "run");
        assert_eq!(json["not_run"], 0);
        let tests = json["tests"].as_array().unwrap();
        assert_eq!(tests.len(), 3);
        for (result, name) in tests.iter().zip(["missing-a", "missing-b"]) {
            assert_eq!(result["name"], name);
            assert_eq!(result["outcome"], "error");
            assert!(result["error"].as_str().unwrap().contains(name));
        }
        assert_eq!(tests[2]["name"], "pass");
        assert_eq!(tests[2]["outcome"], "passed");
    }
}
