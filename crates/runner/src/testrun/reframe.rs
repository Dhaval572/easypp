//! Run already-built tests through the external ReFrame scheduler and launcher.
use super::{OUTPUT_LIMIT, Outcome, Suite, TestResult, Tests, summarize};
use easypp_core::generated;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

// ReFrame expands expressions in paths and its local scheduler splits the
// absolute script name. Prefer a private sibling on the shared filesystem
// over a node-local temporary directory when the project path cannot be used.
fn alternate_stage(stage: &Path) -> Result<Option<tempfile::TempDir>, String> {
    let usable = |path: &Path| {
        let text = path.to_string_lossy();
        !text.contains([' ', '\t', '\r', '\n', '\'', '"', '$', '`'])
            && (cfg!(windows) || !text.contains('\\'))
            && !text.contains("{sessionid}")
    };
    if usable(stage) {
        return Ok(None);
    }
    let mut builder = tempfile::Builder::new();
    builder.prefix(".easypp-reframe-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let temp = std::env::temp_dir();
    for parent in stage
        .ancestors()
        .filter(|p| p.parent().is_some())
        .chain([temp.as_path()])
    {
        if usable(parent)
            && let Ok(dir) = builder.tempdir_in(parent)
        {
            return Ok(Some(dir));
        }
    }
    Err("cannot stage ReFrame jobs. Set TMPDIR to a writable shared directory without spaces or shell delimiters".into())
}

impl Tests {
    pub fn reframe(
        self,
        args: &[String],
        root: &Path,
        timeout: Duration,
        project_checks: &[PathBuf],
        interrupted: impl Fn() -> bool,
    ) -> Result<Suite, String> {
        let stage = self.stage.dir.path();
        let temporary = alternate_stage(stage)?;
        let dir = temporary.as_ref().map_or(stage, |dir| dir.path());
        let checks = dir.join("portable.py");
        let report = dir.join("report.json");
        let mut tests = BTreeMap::new();
        for test in &self.tests {
            let cmd = test.command(root, None)?;
            let env: Vec<_> = cmd
                .get_envs()
                .filter_map(|(key, value)| {
                    value.map(|v| format!("{}={}", key.to_string_lossy(), v.to_string_lossy()))
                })
                .collect();
            let exe = test.exe.to_str().ok_or("ReFrame needs UTF-8 test paths")?;
            tests.insert(test.name.as_str(), json!({"exe":exe, "env":env}));
        }
        let mut command = Command::new("reframe");
        if !tests.is_empty() {
            let manifest =
                json!({"tests":tests, "args":args, "root":root, "timeout":timeout.as_secs()});
            std::fs::write(&checks, include_str!("reframe.py"))
                .and_then(|_| std::fs::write(dir.join("tests.json"), manifest.to_string()))
                .map_err(|e| format!("cannot stage ReFrame checks: {e}"))?;
            command.arg("-c").arg(checks);
        }
        for (i, file) in project_checks.iter().enumerate() {
            if file.to_string_lossy().contains(['$', '`']) {
                // ReFrame expands paths both during discovery and on import.
                let staged = dir.join(format!("project_check_{i}.py"));
                std::fs::copy(file, &staged)
                    .map_err(|e| format!("cannot stage {}: {e}", file.display()))?;
                command.arg("-c").arg(staged);
            } else {
                command.arg("-c").arg(file);
            }
        }
        let start = Instant::now();
        command
            .env("EASYPP_PROJECT_ROOT", root)
            .env("EASYPP_BIN_DIR", stage.join(&self.stage.build).join("bin"))
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .arg("--prefix")
            .arg(dir)
            .arg("--report-file")
            .arg(&report)
            .arg("-r");
        let (status, mut errors) = run(command, &interrupted)?;
        let interrupted = interrupted();
        let report = match generated::read_text(&report) {
            Ok(text) => {
                serde_json::from_str(&text).map_err(|e| format!("invalid ReFrame report: {e}"))?
            }
            // A signal during discovery can arrive before ReFrame opens its report.
            Err(e) if interrupted && e.kind() == io::ErrorKind::NotFound => json!({"runs":[]}),
            Err(e) => {
                errors.push(format!(
                    "ReFrame ({status}) did not produce a readable report: {e}"
                ));
                return Err(errors.join("\n"));
            }
        };
        let cases = final_cases(&report, &mut errors)?;
        let mut results = Vec::with_capacity(cases.len());
        let mut ran_project_check = false;
        for (case, attempts) in cases {
            let name = if let Some(name) = case["easypp_test"].as_str() {
                tests.remove(name);
                name
            } else {
                ran_project_check = true;
                case["name"]
                    .as_str()
                    .ok_or("missing check name in ReFrame report")?
            };
            results.push(result(case, name, attempts, dir)?);
        }
        let selected = results.len() + tests.len();
        if interrupted {
            return Ok(summarize(results, selected, start, timeout, true, errors));
        }
        if !project_checks.is_empty() && !ran_project_check && errors.is_empty() {
            errors.push("ReFrame did not run any checks from easypp/reframe. Check the system, environment and check definitions.".into());
        }
        for name in tests.keys() {
            errors.push(format!(
                "ReFrame did not run {name}. Check the selected system and programming environment."
            ));
        }
        if !status.success()
            && errors.is_empty()
            && results
                .iter()
                .all(|r| matches!(r.outcome, Outcome::Passed(_)))
        {
            errors.push(format!("ReFrame failed with {status}"));
        }
        Ok(summarize(results, selected, start, timeout, false, errors))
    }
}

// Retry runs list only the cases ReFrame retried. Keep the final attempt
// for each parametrized check in each partition and programming environment.
fn final_cases<'a>(
    report: &'a Value,
    errors: &mut Vec<String>,
) -> Result<impl ExactSizeIterator<Item = (&'a Value, usize)> + use<'a>, String> {
    let runs = report["runs"].as_array().ok_or("missing ReFrame runs")?;
    let mut cases = BTreeMap::new();
    for (index, run) in runs.iter().enumerate() {
        let tests = run["testcases"]
            .as_array()
            .ok_or("missing ReFrame test cases")?;
        if let Some(count) = run.get("num_cases")
            && count.as_u64() != Some(tests.len() as u64)
        {
            errors.push(format!(
                "ReFrame run {index} reports {count} cases but contains {}",
                tests.len()
            ));
        }
        for case in tests {
            let field = |key: &str| {
                case[key]
                    .as_str()
                    .ok_or_else(|| format!("missing {key} in ReFrame case"))
            };
            let key = (
                field("unique_name")?,
                field("system")?,
                field("partition")?,
                field("environ")?,
            );
            let entry = cases.entry(key).or_insert((case, 0, None));
            if entry.2 == Some(index) {
                errors.push(format!(
                    "duplicate ReFrame case {} @{}:{}+{} in run {index}",
                    key.0, key.1, key.2, key.3
                ));
                continue;
            }
            *entry = (case, entry.1 + 1, Some(index));
        }
    }
    Ok(cases
        .into_values()
        .map(|(case, attempts, _)| (case, attempts)))
}

// ReFrame 4.7 and 4.11 can exit successfully after a loader error. Only
// the loader warning identifies the missing check. A file absent from the
// JSON report alone is fine, since it may target a different partition.
fn run(
    mut command: Command,
    interrupted: impl Fn() -> bool,
) -> Result<(ExitStatus, Vec<String>), String> {
    // Isolate terminal signals so ReFrame receives one cancellation request.
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command
        .arg("--nocolor")
        .env("PYTHONUNBUFFERED", "1")
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot start ReFrame: {e}"))?;
    let output = forward_output(&mut child, interrupted);
    let status = child
        .wait()
        .map_err(|e| format!("cannot wait for ReFrame: {e}"))?;
    Ok((
        status,
        output.map_err(|e| format!("cannot supervise ReFrame: {e}"))?,
    ))
}

fn forward_output(child: &mut Child, interrupted: impl Fn() -> bool) -> io::Result<Vec<String>> {
    let mut pipe = child.stdout.take().unwrap();
    #[cfg(unix)]
    super::nonblocking(&pipe)?;
    let mut buffer = [0; 8192];
    let mut line = Vec::new();
    let mut errors = Vec::new();
    let mut check_warning = |line: &[u8]| {
        if let Some(reason) = line.strip_prefix(b"WARNING: skipping test ") {
            errors.push(format!(
                "ReFrame skipped test {}",
                String::from_utf8_lossy(reason).trim_end()
            ));
        } else if let Some(reason) = line.strip_prefix(b"WARNING: check path ")
            && reason.trim_ascii_end().ends_with(b" does not exist")
        {
            errors.push(format!(
                "ReFrame check path {}",
                String::from_utf8_lossy(reason).trim_end()
            ));
        }
    };
    let mut cancelled = false;
    loop {
        let done = child.try_wait()?.is_some();
        if !done && !cancelled && interrupted() {
            // Let ReFrame cancel scheduler jobs and write the partial report.
            #[cfg(unix)]
            {
                use super::{Pid, Signal, kill_process_group};
                // On ReFrame 4.7 SIGTERM raises an ordinary Exception, which
                // can be swallowed by a handler during job submission.
                kill_process_group(Pid::from_child(child), Signal::INT)?;
            }
            #[cfg(windows)]
            child.kill()?;
            cancelled = true;
        }
        #[cfg(unix)]
        let read = pipe.read(&mut buffer);
        #[cfg(windows)]
        let read = super::read_pipe(&mut pipe, &mut buffer);
        let n = match read {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => 0,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            other => other?,
        };
        if n == 0 {
            if done {
                check_warning(&line);
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
            continue;
        }
        let _ = io::stdout().write_all(&buffer[..n]);
        for part in buffer[..n].split_inclusive(|&b| b == b'\n') {
            line.extend_from_slice(&part[..part.len().min(OUTPUT_LIMIT - line.len())]);
            if part.ends_with(b"\n") {
                check_warning(&line);
                line.clear();
            }
        }
    }
    Ok(errors)
}

// Older ReFrame reports omit job output. Newer ones include only its tail.
// Only read regular files under this invocation's private stage.
fn job_log(dir: &Path, case: &Value, field: &str) -> Option<std::fs::File> {
    let path = Path::new(case["stagedir"].as_str()?).join(case[field].as_str()?);
    let path = path.canonicalize().ok()?;
    if !path.starts_with(dir.canonicalize().ok()?.join("stage")) {
        return None;
    }
    #[cfg(target_os = "linux")]
    return generated::open_generated(&path).ok();
    #[cfg(not(target_os = "linux"))]
    generated::open_regular(&path).ok()
}

fn result(case: &Value, name: &str, attempts: usize, dir: &Path) -> Result<TestResult, String> {
    let code = case["job_exitcode"]
        .as_i64()
        .or_else(|| case["easypp_exitcode"].as_i64())
        .and_then(|v| v.try_into().ok());
    let reason = case["fail_reason"].as_str();
    let phase = case["fail_phase"].as_str();
    let verdict = case["result"]
        .as_str()
        .ok_or_else(|| format!("missing ReFrame result for {name}"))?;
    let outcome = match (verdict, case["job_state"].as_str()) {
        ("pass" | "xfail", _) => Outcome::Passed(code),
        ("abort" | "fail", Some("CANCELLED")) => Outcome::Interrupted,
        ("abort" | "fail", _) if cancelled(case) => Outcome::Interrupted,
        ("fail", Some("TIMEOUT")) => Outcome::TimedOut,
        // Older project checks can report a timeout without job_state.
        ("fail", None)
            if phase == Some("run") && reason.is_some_and(|s| s.contains("job timed out")) =>
        {
            Outcome::TimedOut
        }
        ("fail", Some(state @ ("OUT_OF_MEMORY" | "NODE_FAIL" | "BOOT_FAIL" | "DEADLINE"))) => {
            Outcome::Error(format!("scheduler reported {state}"))
        }
        ("fail", _)
            if phase == Some("sanity") && case["easypp_test"].is_string() && code.is_none() =>
        {
            Outcome::Error(reason.unwrap_or("missing test exit code").into())
        }
        ("fail", _) if phase == Some("setup") || (phase == Some("run") && code.is_none()) => {
            Outcome::Error(reason.unwrap_or("ReFrame job failed to start").into())
        }
        ("fail" | "xpass", _) => Outcome::Failed { code, signal: None },
        _ => Outcome::Error(format!("ReFrame reported {verdict}")),
    };
    let mut output = Vec::new();
    if !matches!(outcome, Outcome::Passed(_)) {
        if let Some(reason) = reason
            && !matches!(&outcome, Outcome::Error(message) if message == reason)
        {
            output.extend(reason.bytes().take(OUTPUT_LIMIT));
            output.push(b'\n');
        }
        for stream in ["stdout", "stderr"] {
            let field = format!("job_{stream}");
            let mut bytes = Vec::new();
            if let Some(mut file) = job_log(dir, case, &field) {
                let _ = super::capture_stream(&mut bytes, stream, |buf| file.read(buf));
            }
            if bytes.is_empty()
                && let Some(text) = case[format!("{field}_contents")].as_str()
            {
                bytes.extend(text.bytes().take(OUTPUT_LIMIT));
            }
            output.extend(bytes);
            if !output.ends_with(b"\n") && !output.is_empty() {
                output.push(b'\n');
            }
        }
    }
    let elapsed = match (
        case["job_start_time_us"].as_u64(),
        case["job_completion_time_us"].as_u64(),
    ) {
        (Some(start), Some(end)) => Duration::from_micros(end.saturating_sub(start)),
        _ => case["time_run"]
            .as_f64()
            .and_then(|secs| Duration::try_from_secs_f64(secs).ok())
            .unwrap_or_default(),
    };
    Ok(TestResult {
        name: name.into(),
        reframe: Some(json!({
            "attempts": attempts,
            "result": verdict,
            "fail_phase": phase,
            "system": case["system"],
            "partition": case["partition"],
            "environment": case["environ"],
            "job_id": case.get("job_id").unwrap_or(&case["jobid"]),
            "job_state": case["job_state"],
            "perfvalues": case["perfvalues"],
        })),
        outcome,
        output,
        took: elapsed,
    })
}

fn cancelled(case: &Value) -> bool {
    match case["fail_info"]["exc_type"].as_str() {
        Some("ForceExitError" | "KeyboardInterrupt") => true,
        Some("AbortTaskError") => matches!(
            case["fail_reason"].as_str(),
            Some("aborted due to ForceExitError" | "aborted due to KeyboardInterrupt")
        ),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_errors_and_failed_assertions_have_different_outcomes() {
        let check = |phase: &str| {
            let case = json!({"result":"fail", "fail_phase":phase, "fail_reason":"no runtime"});
            result(&case, "Example", 1, Path::new(".")).unwrap()
        };
        let setup = check("setup");
        assert!(matches!(setup.outcome, Outcome::Error(message) if message == "no runtime"));
        assert!(setup.output.is_empty());
        assert_eq!(setup.reframe.unwrap()["fail_phase"], "setup");
        assert!(matches!(check("sanity").outcome, Outcome::Failed { .. }));
    }
}
