//! Run compiler and generator processes and collect their diagnostics.

use super::{prune_outputs, record_outputs, run_command, up_to_date};
use crate::{hints, project::Project};
use easypp_core::{generated, options::Options, parallel, ui};
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A compilation or code generator with one primary output.
pub(super) struct Job {
    pub(super) verb: &'static str,
    pub(super) label: String,
    pub(super) output: PathBuf,
    pub(super) additional_outputs: Vec<PathBuf>,
    pub(super) cmd: Vec<OsString>,
    pub(super) stdout: bool,
    pub(super) track_auxiliary: bool,
}

pub(super) fn outputs_up_to_date(
    opts: &Options,
    output: &Path,
    additional_outputs: &[PathBuf],
    cmd: &[impl AsRef<OsStr>],
    inputs: &[PathBuf],
) -> bool {
    up_to_date(opts, output, cmd, inputs)
        && std::iter::once(output)
            .chain(additional_outputs.iter().map(PathBuf::as_path))
            .all(|path| {
                let regular = fs::symlink_metadata(path).is_ok_and(|info| info.is_file());
                if !regular {
                    opts.explain_rebuild(
                        output,
                        format_args!("missing or irregular output {}", path.display()),
                    );
                }
                regular
            })
}

pub(super) fn run_jobs(
    jobs: Vec<Job>,
    opts: &Options,
    compiling: Option<&Project>,
) -> Result<usize, String> {
    let runner = JobRunner::new(opts, compiling);
    parallel::for_each_while(
        jobs.into_iter(),
        opts.jobs,
        || runner.failures.lock().unwrap().count == 0,
        |job| {
            runner.run(job);
        },
    );
    runner.finish()
}

pub(super) struct JobRunner<'a> {
    opts: &'a Options,
    /// Compiler batches use the project for diagnostic hints.
    compiling: Option<&'a Project>,
    executed: AtomicUsize,
    failures: Mutex<Failures>,
}

#[derive(Default)]
struct Failures {
    count: usize,
    error: Option<String>,
    diagnostics: String,
}

impl<'a> JobRunner<'a> {
    pub(super) fn new(opts: &'a Options, compiling: Option<&'a Project>) -> Self {
        Self {
            opts,
            compiling,
            executed: AtomicUsize::new(0),
            failures: Mutex::default(),
        }
    }

    pub(super) fn run(&self, job: Job) -> bool {
        self.executed.fetch_add(1, Ordering::Relaxed);
        ui::status(job.verb, &job.label);
        self.execute(job).unwrap_or_else(|error| self.fail(error))
    }

    pub(super) fn fail(&self, error: String) -> bool {
        let mut failures = self.failures.lock().unwrap();
        failures.count += 1;
        failures.error.get_or_insert(error);
        false
    }

    fn execute(&self, job: Job) -> Result<bool, String> {
        if job.track_auxiliary {
            prune_outputs(job.output.parent().unwrap(), &HashSet::new());
        }
        let out = run_command(
            &job.output,
            &job.additional_outputs,
            &job.cmd,
            self.opts,
            self.compiling.is_some(),
        )?;
        super::print_diagnostics(&out, job.stdout);
        if !out.status.success() {
            let mut failures = self.failures.lock().unwrap();
            failures.count += 1;
            if self.compiling.is_some() {
                failures
                    .diagnostics
                    .push_str(&String::from_utf8_lossy(&out.stderr));
            }
            return Ok(false);
        }
        if job.stdout {
            let contents = std::str::from_utf8(&out.stdout).map_err(|error| {
                format!(
                    "invalid UTF-8 while generating {}: {error}",
                    job.output.display()
                )
            })?;
            generated::publish(&job.output, contents, false)
                .map_err(|error| format!("cannot write {}: {error}", job.output.display()))?;
        }
        if job.track_auxiliary {
            record_auxiliary(&job.output, &job.additional_outputs)?;
        }
        record_outputs(&job.output, &job.additional_outputs, &job.cmd)?;
        Ok(true)
    }

    pub(super) fn finish(self) -> Result<usize, String> {
        let failures = self.failures.into_inner().unwrap();
        if let Some(error) = failures.error {
            return Err(error);
        }
        if failures.count == 0 {
            return Ok(self.executed.into_inner());
        }
        let what = if let Some(project) = self.compiling {
            let diagnostics = failures.diagnostics;
            if project.cuda.is_some()
                && let Some(hint) = crate::cuda::host_compiler_hint(&diagnostics)
            {
                ui::help(hint);
            }
            for hint in hints::compile(project, &diagnostics) {
                ui::help(&hint);
            }
            "compile"
        } else {
            "be generated"
        };
        match failures.count {
            1 => Err(format!("a file failed to {what}; fix the errors above")),
            n => Err(format!("{n} files failed to {what}; fix the errors above")),
        }
    }
}

pub(super) fn auxiliary_manifest(output: &Path) -> PathBuf {
    output.with_extension("auxiliary.json")
}

pub(super) fn auxiliary_outputs(output: &Path) -> Option<Vec<PathBuf>> {
    let names: Vec<String> = crate::cache::read_json(&auxiliary_manifest(output))?;
    names
        .iter()
        .map(|name| {
            let mut parts = Path::new(name).components();
            match (parts.next(), parts.next()) {
                (Some(Component::Normal(name)), None) => Some(output.with_file_name(name)),
                _ => None,
            }
        })
        .collect()
}

fn record_auxiliary(output: &Path, additional: &[PathBuf]) -> Result<(), String> {
    let directory = output.parent().unwrap();
    let list_files = || -> std::io::Result<Vec<String>> {
        let mut files = Vec::new();
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            if entry.path() != output
                && !additional.contains(&entry.path())
                && entry.file_type()?.is_file()
            {
                files.push(entry.file_name().into_string().map_err(|name| {
                    std::io::Error::other(format!("invalid generated filename {name:?}"))
                })?);
            }
        }
        files.sort();
        Ok(files)
    };
    let files =
        list_files().map_err(|error| format!("cannot list {}: {error}", directory.display()))?;
    let manifest = auxiliary_manifest(output);
    generated::publish(&manifest, &serde_json::to_string(&files).unwrap(), false)
        .map_err(|error| format!("cannot write {}: {error}", manifest.display()))
}
