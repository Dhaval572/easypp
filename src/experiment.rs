//! Project-local batch jobs. Only the supervisor that spawned a process may signal it.
mod array;
mod local;
mod snapshot;
use std::os::unix::fs::PermissionsExt;

use self::array::Array;
use crate::cli::Backend;
use easypp_core::{generated, layout, process};
use easypp_hpc::slurm;
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};
use std::{env, fs, io};

pub const WORKER: &str = "--easypp-worker";
const HISTORY: &str = ".easypp-experiments";
const LOCAL: &str = "local-";

#[derive(Serialize, Deserialize)]
struct Job {
    id: String,
    sha256: String,
    environment: bool,
    submitted: u64,
    cwd: PathBuf,
    array: Option<String>,
}

#[derive(Serialize, Deserialize, Default)]
struct Task {
    state: String,
    started: Option<u64>,
    finished: Option<u64>,
    exit: Option<i32>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn read<T: serde::de::DeserializeOwned>(path: &Path) -> io::Result<T> {
    Ok(serde_json::from_reader(generated::open_regular(path)?)?)
}

fn write(path: &Path, data: &impl Serialize) -> io::Result<()> {
    generated::publish(path, &serde_json::to_string_pretty(data)?, true)
}

fn project() -> Result<PathBuf, String> {
    layout::find_root(&env::current_dir().map_err(|e| e.to_string())?)
}

pub fn submit(
    backend: Option<Backend>,
    array: Option<String>,
    mut args: Vec<OsString>,
    env_file: Option<PathBuf>,
) -> Result<String, String> {
    let cwd = env::current_dir().map_err(|e| e.to_string())?;
    let root = layout::find_root(&cwd)?;
    if !root.join(layout::BIN_DIR).is_dir() {
        return Err("submit requires a native executable under src/bin".into());
    }
    let cluster = match backend {
        Some(backend) => backend == Backend::Slurm,
        None => {
            slurm::configured(&root)?
                || process::in_path("sbatch")
                || env::var_os("SLURM_CLUSTER_NAME").is_some()
                || env::var_os("SLURM_CONF").is_some()
        }
    };
    if !cluster {
        Array::parse(array.as_deref()).map_err(|e| e.to_string())?;
        args.splice(0..0, ["--backend".into(), "local".into()]);
    }
    let history = root.join(HISTORY);
    let cwd = cwd.strip_prefix(&root).unwrap().to_path_buf();
    let (dir, mut job) = (|| -> io::Result<_> {
        generated::ensure_directory(&history)?;
        let ignore = history.join(".gitignore");
        if !ignore.try_exists()? {
            generated::publish(&ignore, "*\n", false)?;
        }
        let dir = tempfile::Builder::new()
            .prefix(if cluster { "slurm-" } else { LOCAL })
            .rand_bytes(12)
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(&history)?;
        let sha256 = snapshot::freeze(&root, dir.path(), env_file.as_deref())?;
        let job = Job {
            id: dir
                .path()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            submitted: now(),
            cwd,
            array,
            sha256,
            environment: env_file.is_some(),
        };
        write(&dir.path().join("job.json"), &job)?;
        Ok((dir, job))
    })()
    .map_err(|e| format!("cannot snapshot project: {e}"))?;
    args.insert(0, WORKER.into());
    if cluster {
        let id = slurm::submit(&root, dir.path(), &args, job.array.as_deref())?;
        job.id = id.to_string();
        let dir = dir.keep();
        if let Err(e) = write(&dir.join("job.json"), &job) {
            eprintln!("Slurm accepted job {id}, but saving the job ID failed: {e}");
        }
    } else {
        local::submit(dir.path(), args).map_err(|e| format!("cannot submit local job: {e}"))?;
        let _ = dir.keep();
    }
    Ok(job.id)
}

pub fn worker(args: Vec<OsString>) -> io::Result<ExitCode> {
    let dir = env::current_dir()?;
    let job: Job = read(&dir.join("job.json"))?;
    if job.id.starts_with(LOCAL) {
        local::worker(&dir, &job, &args)?;
        return Ok(ExitCode::SUCCESS);
    }
    let index = job
        .array
        .as_ref()
        .map(|_| {
            env::var("SLURM_ARRAY_TASK_ID")
                .map_err(io::Error::other)?
                .parse::<u32>()
                .map_err(io::Error::other)
        })
        .transpose()?;
    let base = task_path(&dir, index);
    let mut task = Task {
        started: Some(now()),
        state: "RUNNING".into(),
        ..Task::default()
    };
    let path = base.with_extension("json");
    write(&path, &task)?;
    let result = snapshot::prepare(&job, &base, &args).and_then(|mut cmd| cmd.status());
    task.finish(result.as_ref().ok());
    write(&path, &task)?;
    result.map(crate::exit_code)
}

impl Task {
    fn finish(&mut self, status: Option<&std::process::ExitStatus>) {
        self.finished = Some(now());
        self.exit = status.and_then(|s| s.code());
        self.state = if status.is_some_and(|s| s.success()) {
            "COMPLETED"
        } else {
            "FAILED"
        }
        .into();
    }
}

fn task_path(dir: &Path, index: Option<u32>) -> PathBuf {
    dir.join(index.map_or_else(|| "main".into(), |n| n.to_string()))
}

fn records(root: &Path, filter: Option<&str>) -> io::Result<Vec<(PathBuf, Job, Option<u32>)>> {
    let history = root.join(HISTORY);
    let mut jobs = Vec::new();
    if generated::directory_exists(&history)? {
        for dir in layout::sorted_entries(&history) {
            let Some(name) = dir.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if !name.starts_with(LOCAL) {
                continue;
            }
            let index = match filter {
                Some(id) if id != name => {
                    let Some(task) = id
                        .strip_prefix(name)
                        .and_then(|rest| rest.strip_prefix('_'))
                    else {
                        continue;
                    };
                    Some(task.parse::<u32>().map_err(io::Error::other)?)
                }
                _ => None,
            };
            let job: Job = match read(&dir.join("job.json")) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                other => other?,
            };
            if index.is_some() && !Array::parse(job.array.as_deref())?.tasks.contains(&index) {
                continue;
            }
            jobs.push((dir, job, index));
        }
    }
    if jobs.is_empty() && filter.is_some() {
        return Err(io::Error::other(
            "unknown local job or array task in this project",
        ));
    }
    jobs.sort_by_key(|(_, job, _)| job.submitted);
    Ok(jobs)
}

fn tasks(job: &Job, index: Option<u32>) -> io::Result<Vec<Option<u32>>> {
    if index.is_some() {
        Ok(vec![index])
    } else {
        Ok(Array::parse(job.array.as_deref())?.tasks)
    }
}

pub fn status(id: Option<&str>) -> Result<ExitCode, String> {
    if id.is_none_or(|s| s.starts_with(LOCAL))
        && let Ok(root) = project()
    {
        local::status(&root, id).map_err(|e| e.to_string())?;
        if id.is_some() || !process::in_path("squeue") {
            return Ok(ExitCode::SUCCESS);
        }
    }
    slurm::status(id)?;
    Ok(ExitCode::SUCCESS)
}

pub fn cancel(id: &str) -> Result<ExitCode, String> {
    if !id.starts_with(LOCAL) {
        return slurm::cancel(id).map(crate::exit_code);
    }
    local::cancel(&project()?, id).map_err(|e| e.to_string())?;
    Ok(ExitCode::SUCCESS)
}

pub fn logs(id: Option<&str>) -> Result<ExitCode, String> {
    let root = project()?;
    if id.is_some_and(|s| !s.starts_with(LOCAL)) {
        slurm::logs(&root, id)?;
    } else {
        latest_log(&root, id).map_err(|e| e.to_string())?;
    }
    Ok(ExitCode::SUCCESS)
}

fn latest_log(root: &Path, id: Option<&str>) -> io::Result<()> {
    let mut files = vec![];
    if id.is_none()
        && let Some(path) = slurm::latest_log(root)?
    {
        files.push(path);
    }
    for (dir, job, index) in records(root, id)? {
        for task in tasks(&job, index)? {
            let path = task_path(&dir, task).with_extension("out");
            if path.is_file() {
                files.push(path);
            }
        }
    }
    let path = files
        .into_iter()
        .max_by_key(|p| p.metadata().and_then(|m| m.modified()).ok())
        .ok_or_else(|| io::Error::other("no experiment output available yet"))?;
    io::copy(
        &mut generated::open_regular(&path)?,
        &mut io::stdout().lock(),
    )?;
    Ok(())
}
