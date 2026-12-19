//! Runs test programs: in parallel, with a time limit each, output shown only
//! for the ones that fail.

use easypp_build::project::Target;
use easypp_core::{cross, generated, layout, options::Options, parallel, project_config, ui};
#[cfg(unix)]
use rustix::event::{PollFd, PollFlags, Timespec, poll};
#[cfg(unix)]
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
#[cfg(unix)]
use rustix::process::{Pid, Signal, WaitId, WaitIdOptions, kill_process_group, waitid};
use std::fmt::Write as _;
use std::io::{self, Write};
#[cfg(unix)]
use std::os::fd::AsFd;
#[cfg(unix)]
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

mod reframe;

const OUTPUT_LIMIT: usize = 256 * 1024;
const RESULTS_SCHEMA_VERSION: u64 = 1;

/// Default for an unfiltered test run without a backend override.
pub fn uses_reframe(root: &Path, opts: &Options) -> Result<bool, String> {
    let Some(name) = opts.named_environment() else {
        return Ok(false);
    };
    Ok(project_config::read(root)?
        .environment
        .get(name)
        .and_then(|profile| profile.test_runner)
        == Some(project_config::TestRunner::Reframe))
}

/// Discover project checks without importing Python modules or launching ReFrame.
pub fn reframe_checks(root: &Path) -> Result<Vec<PathBuf>, String> {
    let mut checks = Vec::new();
    let dir = root.join("easypp/reframe");
    if dir.is_dir() {
        for path in layout::walk_checked(&dir) {
            let path = path.map_err(|e| format!("cannot list ReFrame checks: {e}"))?;
            if path.extension().is_some_and(|ext| ext == "py") {
                checks.push(path);
            }
        }
    }
    Ok(checks)
}

struct Test {
    name: String,
    exe: PathBuf,
    /// Links Qt, so it runs with Qt's test defaults.
    qt: bool,
}

/// Keep tests, their shared libraries, and already built project programs
/// available after the project lock is released.
pub struct Tests {
    stage: crate::Stage,
    tests: Vec<Test>,
}

pub fn snapshot(stage: crate::Stage, opts: &Options, targets: &[&Target]) -> Result<Tests, String> {
    let mut tests = Vec::with_capacity(targets.len());
    for target in targets {
        tests.push(Test {
            name: target.name.clone(),
            exe: stage.executable(opts, target)?,
            qt: target.build.system.iter().any(easypp_deps::qt::is_qt),
        });
    }
    Ok(Tests { stage, tests })
}

enum Outcome {
    // ReFrame checks can explicitly expect a nonzero program exit code.
    Passed(Option<i32>),
    Failed {
        code: Option<i32>,
        signal: Option<i32>,
    },
    TimedOut,
    Interrupted,
    Error(String),
}

struct TestResult {
    name: String,
    reframe: Option<serde_json::Value>,
    outcome: Outcome,
    output: Vec<u8>,
    took: Duration,
}

impl TestResult {
    fn expected_failure(&self) -> bool {
        self.reframe
            .as_ref()
            .is_some_and(|r| r["result"] == "xfail")
    }

    fn location(&self) -> Option<(&str, &str, &str)> {
        let site = self.reframe.as_ref()?;
        Some((
            site["system"].as_str()?,
            site["partition"].as_str()?,
            site["environment"].as_str()?,
        ))
    }
}

impl std::fmt::Display for TestResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.name)?;
        if let Some((system, partition, environment)) = self.location() {
            write!(f, " @{system}:{partition}+{environment}")?;
        }
        Ok(())
    }
}

pub struct Suite {
    results: Vec<TestResult>,
    // Failures outside a single test, such as a file ReFrame could not load.
    run_errors: Vec<String>,
    selected: usize,
    passed: usize,
    interrupted: bool,
    took: Duration,
}

impl Suite {
    pub fn passed(&self) -> bool {
        !self.interrupted && self.run_errors.is_empty() && self.passed == self.selected
    }

    fn not_run(&self) -> usize {
        self.selected - self.results.len()
    }

    fn markdown(&self) -> String {
        let mut passed = 0;
        let mut failed = 0;
        let mut timed_out = 0;
        let mut interrupted = 0;
        let mut details = String::new();
        for error in &self.run_errors {
            write_code_block(&mut details, error);
        }
        for result in &self.results {
            let (count, label) = match &result.outcome {
                Outcome::Passed(_) if result.expected_failure() => {
                    (&mut passed, "Passed (expected failure)")
                }
                Outcome::Passed(_) => (&mut passed, "Passed"),
                Outcome::Failed { .. } => (&mut failed, "Failed"),
                Outcome::Error(_) => (&mut failed, "Execution error"),
                Outcome::TimedOut => (&mut timed_out, "Timed out"),
                Outcome::Interrupted => (&mut interrupted, "Interrupted"),
            };
            *count += 1;
            let name = markdown_text(&result.to_string());
            write!(details, "### {name}\n\n{label}").unwrap();
            if let Outcome::Failed { code, signal } = result.outcome {
                write!(details, " ({})", describe(code, signal)).unwrap();
            }
            writeln!(details, " ({:.2} s)\n", result.took.as_secs_f64()).unwrap();
            if let Outcome::Error(message) = &result.outcome {
                write_code_block(&mut details, message);
            }
            if !result.output.is_empty() {
                write_code_block(&mut details, &String::from_utf8_lossy(&result.output));
            }
        }
        let not_run = self.not_run();
        let status = if self.interrupted {
            "Interrupted"
        } else if !self.run_errors.is_empty() {
            "Error during run"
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
    // Markdown also treats a bare carriage return as a line break.
    for line in text.lines().flat_map(|line| line.split('\r')) {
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
    pub phase: Phase,
}

impl ResultFile {
    pub fn new(path: &Path) -> Result<Self, String> {
        let path = std::env::current_dir()
            .map_err(|error| error.to_string())?
            .join(path);
        let display = path.display();
        match std::fs::symlink_metadata(&path) {
            Ok(_) => return Err(format!("test results file already exists: {display}")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "cannot access test results file {display}: {error}"
                ));
            }
        }
        // Check writability now, but don't leave a named file around for
        // build pruning or test cleanup to remove before publication.
        let prepare = |error| format!("cannot prepare test results file {display}: {error}");
        let Some((directory, name)) = path.parent().zip(path.file_name()) else {
            return Err("test results need a file path".into());
        };
        let directory = directory.canonicalize().map_err(prepare)?;
        tempfile::tempfile_in(&directory).map_err(prepare)?;
        Ok(Self {
            path: directory.join(name),
            phase: Phase::Setup,
        })
    }

    pub fn write_error(self, message: &str) -> Result<(), String> {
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

    pub fn write_suite(self, suite: &Suite) -> Result<(), String> {
        if self.is_markdown() {
            return self.write(&suite.markdown());
        }
        let mut errors = suite.run_errors.clone();
        let mut tests = Vec::with_capacity(suite.results.len());
        for result in &suite.results {
            let (outcome, exit_code, signal) = match &result.outcome {
                Outcome::Passed(code) => ("passed", *code, None),
                Outcome::Failed { code, signal } => ("failed", *code, *signal),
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
            if let Some(details) = &result.reframe {
                test["reframe"] = details.clone();
            }
            if let Outcome::Error(message) = &result.outcome {
                errors.push(format!("{result}: {message}"));
                test["error"] = serde_json::json!(message);
            }
            tests.push(test);
        }
        let mut report = serde_json::json!({
            "schema_version": RESULTS_SCHEMA_VERSION,
            "status": "completed",
            "passed": suite.passed(),
            "interrupted": suite.interrupted,
            "not_run": suite.not_run(),
            "duration_ms": suite.took.as_millis(),
        });
        report["tests"] = serde_json::Value::Array(tests);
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

    fn write_json(self, report: serde_json::Value) -> Result<(), String> {
        self.write(&format!("{report:#}\n"))
    }

    fn write(self, content: &str) -> Result<(), String> {
        let path = self.path.display();
        generated::publish(&self.path, content, false)
            .map_err(|error| format!("cannot write test results to {path}: {error}"))?;
        ui::status("Wrote", &path.to_string());
        Ok(())
    }
}

impl Test {
    fn command(
        &self,
        root: &Path,
        cross: Option<&cross::Target>,
    ) -> Result<std::process::Command, String> {
        let mut command = crate::command(root, &self.exe, cross)?;
        if self.qt {
            command.envs(
                easypp_deps::qt::TEST_ENVIRONMENT
                    .into_iter()
                    .filter(|(name, _)| std::env::var_os(name).is_none()),
            );
        }
        Ok(command)
    }
}

impl Tests {
    /// Keep the staged files alive until every supervised process has exited.
    pub fn run(
        self,
        args: &[String],
        root: &Path,
        opts: &Options,
        timeout: Duration,
        interrupted: impl Fn() -> bool + Sync,
    ) -> Suite {
        let selected = self.tests.len();
        let s = if selected == 1 { "" } else { "s" };
        eprintln!("\nrunning {selected} test{s}");

        let start = Instant::now();
        let results = Mutex::new(Vec::with_capacity(selected));

        parallel::for_each_while(
            self.tests.into_iter(),
            opts.jobs,
            || !interrupted(),
            |test| {
                let result = run_one(test, args, root, timeout, opts.cross.as_ref(), &interrupted);
                let label = match result.outcome {
                    Outcome::Passed(_) => ui::green("ok"),
                    Outcome::Failed { .. } => ui::red("FAILED"),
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

        summarize(
            results.into_inner().unwrap(),
            selected,
            start,
            timeout,
            interrupted(),
            Vec::new(),
        )
    }
}

fn summarize(
    mut results: Vec<TestResult>,
    selected: usize,
    start: Instant,
    timeout: Duration,
    interrupted: bool,
    run_errors: Vec<String>,
) -> Suite {
    results.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| a.location().cmp(&b.location()))
    });
    let mut passed = 0;
    let mut cancelled = 0;
    for r in &results {
        let why = match &r.outcome {
            Outcome::Failed { code, signal } => describe(*code, *signal),
            Outcome::Error(message) => message.clone(),
            Outcome::TimedOut if r.reframe.is_some() => "ReFrame job timed out".into(),
            Outcome::TimedOut => format!("killed after {}s; see --timeout", timeout.as_secs()),
            Outcome::Interrupted => {
                cancelled += 1;
                "test run interrupted".into()
            }
            Outcome::Passed(_) => {
                passed += 1;
                continue;
            }
        };
        eprintln!("\n---- {r} ({why}) ----");
        eprint!("{}", String::from_utf8_lossy(&r.output));
    }

    for error in &run_errors {
        eprintln!("error: {error}");
    }
    let suite = Suite {
        run_errors,
        selected,
        passed,
        interrupted: cancelled > 0 || interrupted,
        took: start.elapsed(),
        results,
    };
    let result = if suite.interrupted {
        ui::red("INTERRUPTED")
    } else if !suite.run_errors.is_empty() {
        ui::red("ERROR")
    } else if suite.passed() {
        ui::green("ok")
    } else {
        ui::red("FAILED")
    };
    let extra = if suite.interrupted {
        format!("; {cancelled} interrupted; {} not run", suite.not_run())
    } else {
        String::new()
    };
    eprintln!(
        "\ntest result: {result}. {passed} passed; {} failed{extra}; finished in {:.2}s",
        suite.results.len() - passed - cancelled,
        suite.took.as_secs_f64()
    );
    suite
}

fn run_one(
    test: Test,
    args: &[String],
    root: &Path,
    timeout: Duration,
    cross: Option<&cross::Target>,
    interrupted: &impl Fn() -> bool,
) -> TestResult {
    let start = Instant::now();
    let stopped = || {
        if interrupted() {
            Some(Outcome::Interrupted)
        } else if start.elapsed() >= timeout {
            Some(Outcome::TimedOut)
        } else {
            None
        }
    };
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let outcome = test
        .command(root, cross)
        .and_then(|mut command| {
            #[cfg(unix)]
            command.process_group(0);
            let child = command
                .args(args)
                .current_dir(root)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| format!("cannot run {}: {e}", test.exe.display()))?;
            supervise(child, stopped, &mut out, &mut err)
                .map_err(|e| format!("cannot supervise {}: {e}", test.name))
        })
        .unwrap_or_else(Outcome::Error);
    let output = if matches!(outcome, Outcome::Passed(_)) {
        Vec::new()
    } else {
        out.extend(err);
        out
    };
    TestResult {
        name: test.name,
        reframe: None,
        outcome,
        output,
        took: start.elapsed(),
    }
}

fn exit_outcome(status: ExitStatus) -> Outcome {
    if status.success() {
        Outcome::Passed(status.code())
    } else {
        Outcome::Failed {
            code: status.code(),
            signal: exit_signal(status),
        }
    }
}

fn supervise(
    mut child: std::process::Child,
    stopped: impl Fn() -> Option<Outcome>,
    out: &mut Vec<u8>,
    err: &mut Vec<u8>,
) -> io::Result<Outcome> {
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    #[cfg(unix)]
    let mut drain = || {
        capture_stream(out, "stdout", |buf| Ok(rustix::io::read(&stdout, buf)?))?;
        capture_stream(err, "stderr", |buf| Ok(rustix::io::read(&stderr, buf)?))
    };
    #[cfg(windows)]
    let mut drain = {
        let (mut stdout, mut stderr) = (stdout, stderr);
        move || {
            capture_stream(out, "stdout", |buf| read_pipe(&mut stdout, buf))?;
            capture_stream(err, "stderr", |buf| read_pipe(&mut stderr, buf))
        }
    };
    #[cfg(unix)]
    let outcome = {
        let pid = Pid::from_child(&child);
        let waited = (|| -> io::Result<Option<Outcome>> {
            // Propagate setup failures inside the wait so we always reap the child.
            nonblocking(&stdout)?;
            nonblocking(&stderr)?;
            let options = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
            let mut pipes = vec![
                PollFd::new(&stdout, PollFlags::IN),
                PollFd::new(&stderr, PollFlags::IN),
            ];
            let interval = Timespec::try_from(Duration::from_millis(5)).unwrap();
            loop {
                // Leave the child PID allocated until the process group is cleaned up.
                match waitid(WaitId::Pid(pid), options) {
                    Ok(Some(_)) => return Ok(None),
                    Ok(None) | Err(rustix::io::Errno::INTR) => {}
                    Err(e) => return Err(e.into()),
                }
                if let Some(reason) = stopped() {
                    return Ok(Some(reason));
                }
                drain()?;
                // Wake as soon as the test can make progress. Stop polling
                // pipes closed early so a quiet test cannot cause a busy loop.
                match poll(&mut pipes, Some(&interval)) {
                    Ok(0) | Err(rustix::io::Errno::INTR) => {}
                    Ok(_) => pipes.retain(|pipe| pipe.revents() != PollFlags::HUP),
                    Err(error) => return Err(error.into()),
                }
            }
        })();

        reap_group(&mut child, pid, waited)?
    };
    #[cfg(windows)]
    let outcome = {
        let outcome: io::Result<Outcome> = (|| {
            loop {
                drain()?;
                if let Some(status) = child.try_wait()? {
                    return Ok(exit_outcome(status));
                }
                if let Some(stopped) = stopped() {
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
        outcome?
    };
    if cfg!(windows) || !matches!(outcome, Outcome::Passed(_)) {
        drain()?;
    }
    Ok(outcome)
}

#[cfg(unix)]
fn reap_group(
    child: &mut std::process::Child,
    pid: Pid,
    waited: io::Result<Option<Outcome>>,
) -> io::Result<Outcome> {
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
    let stopped = waited?;
    let status = status?;
    match cleanup {
        Ok(()) | Err(rustix::io::Errno::SRCH) => {}
        // Darwin can return EPERM when the exited leader still holds the group ID.
        #[cfg(target_os = "macos")]
        Err(rustix::io::Errno::PERM) if stopped.is_none() => {}
        Err(error) => return Err(error.into()),
    }
    Ok(stopped.unwrap_or_else(|| exit_outcome(status)))
}

#[cfg(windows)]
fn read_pipe(
    pipe: &mut (impl io::Read + std::os::windows::io::AsRawHandle),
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

fn capture_stream(
    bytes: &mut Vec<u8>,
    stream: &str,
    mut read: impl FnMut(&mut [u8]) -> io::Result<usize>,
) -> io::Result<()> {
    let mut buffer = [0; 8192];
    // Bound work between deadline checks, but allow a final drain to fill
    // the capture buffer and detect truncation even with a large pipe.
    for _ in 0..=OUTPUT_LIMIT / buffer.len() {
        match read(&mut buffer) {
            Ok(0) => break,
            // Once the marker extends past the limit, just drain the pipe.
            Ok(_) if bytes.len() > OUTPUT_LIMIT => continue,
            Ok(n) => {
                let keep = n.min(OUTPUT_LIMIT - bytes.len());
                bytes.extend_from_slice(&buffer[..keep]);
                if keep < n {
                    writeln!(
                        bytes,
                        "\n[easypp: {stream} truncated after {OUTPUT_LIMIT} bytes]"
                    )?;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(unix)]
fn exit_signal(status: ExitStatus) -> Option<i32> {
    status.signal()
}

#[cfg(windows)]
fn exit_signal(_: ExitStatus) -> Option<i32> {
    None
}

fn describe(code: Option<i32>, signal: Option<i32>) -> String {
    if let Some(signal) = signal {
        return format!("killed by signal {signal}");
    }
    match code {
        Some(0) | None => "check failed".into(),
        Some(code) => format!("exit code {code}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_keeps_progress_lines_inside_failure_output() {
        let mut output = String::new();
        write_code_block(&mut output, "progress\r# detail\r\nstep 2\n");
        assert_eq!(output, "    progress\n    # detail\n    step 2\n\n");
    }

    #[cfg(unix)]
    #[test]
    #[cfg_attr(miri, ignore = "launches a subprocess")]
    fn retains_completed_tests_and_each_execution_error() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let tests = [
            ("missing-b", root.join("missing-b")),
            ("pass", PathBuf::from("/bin/true")),
            ("missing-a", root.join("missing-a")),
        ]
        .map(|(name, exe)| Test {
            name: name.into(),
            exe,
            qt: false,
        });
        let suite = Tests {
            stage: crate::Stage {
                build: PathBuf::new(),
                dir: tempfile::tempdir_in(root).unwrap(),
            },
            tests: tests.into(),
        }
        .run(
            &[],
            root,
            &Options::default(),
            Duration::from_secs(10),
            || false,
        );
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
