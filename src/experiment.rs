//! Project-local batch jobs. Only the supervisor that spawned a process may signal it.
mod array;
mod history;
mod local;
mod snapshot;

pub use history::status;

use self::array::Array;
use crate::cli::Backend;
use easypp_core::{generated, layout, process};
use easypp_hpc::slurm;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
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
    backend: String,
    git_commit: Option<String>,
    target: Option<String>,
    run_args: Vec<Value>,
    easypp_version: String,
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
    #[serde(default)]
    usage: Option<Value>,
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
    target: Option<String>,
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
    Array::parse(array.as_deref()).map_err(|e| e.to_string())?;
    if !cluster {
        args.splice(0..0, ["--backend".into(), "local".into()]);
    }
    let history = root.join(HISTORY);
    let cwd = cwd.strip_prefix(&root).unwrap().to_path_buf();
    let (dir, mut job) = (|| -> io::Result<_> {
        generated::ensure_directory(&history)?;
        let ignore = history.join(".gitignore");
        if let Err(e) = generated::publish(&ignore, "*\n", false)
            && e.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(e);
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
            backend: if cluster { "slurm" } else { "local" }.into(),
            target: target.or_else(|| {
                let entries =
                    layout::sorted_entries(&dir.path().join("source").join(layout::BIN_DIR));
                let mut names = entries
                    .iter()
                    .filter_map(|path| easypp_core::source::executable_name(path));
                let name = names.next()?;
                names.next().is_none().then_some(name)
            }),
            easypp_version: env!("CARGO_PKG_VERSION").into(),
            run_args: args
                .iter()
                .map(|s| {
                    s.to_str()
                        .map_or_else(|| json!({"bytes":s.as_encoded_bytes()}), |s| json!(s))
                })
                .collect(),
            git_commit: std::process::Command::new("git")
                .current_dir(&root)
                .args(["rev-parse", "--verify", "HEAD"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned()),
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
        let dir = dir.keep();
        let Some(id) = id else {
            return Err(format!(
                "sbatch succeeded but returned an unexpected job ID. Snapshot retained at {}. Check squeue before resubmitting.",
                dir.display()
            ));
        };
        job.id = id.to_string();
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
    for (dir, job, index) in history::records(root, id)? {
        if job.backend != "local" {
            continue;
        }
        for task in history::tasks(&job, index)? {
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

pub fn work(root: &Path) -> Option<PathBuf> {
    let work = PathBuf::from(env::var_os("EASYPP_EXPERIMENT_ROOT")?);
    let history = root.parent()?.parent()?;
    (root.parent()?.ends_with("builds")
        && history.ends_with(HISTORY)
        && work.parent()?.parent()? == history
        && work.extension()? == "work")
        .then_some(work)
}

pub fn record_build(
    work: &Path,
    project: &crate::Project,
    opts: &crate::Options,
    target: &crate::Target,
    exe: &Path,
) -> Result<(), String> {
    let root = &project.root;
    let mut report =
        crate::report::snapshot(project, opts, &[target], crate::TargetKind::Programs)?;
    report["executable_sha256"] =
        json!(crate::report::digest(&root.join(exe)).map_err(|e| e.to_string())?);
    report["available_cpus"] = json!(std::thread::available_parallelism().ok());
    report["cpu"] = json!(fs::read_to_string("/proc/cpuinfo").ok().and_then(|info| {
        info.lines()
            .filter_map(|s| s.split_once(':'))
            .find(|(k, _)| k.trim() == "model name")
            .map(|(_, v)| v.trim().to_owned())
    }));
    for name in [
        "SLURM_CLUSTER_NAME",
        "SLURM_JOB_ID",
        "SLURM_ARRAY_JOB_ID",
        "SLURM_ARRAY_TASK_ID",
        "SLURM_JOB_NODELIST",
        "SLURM_NTASKS",
        "SLURM_CPUS_PER_TASK",
        "SLURM_JOB_GPUS",
        "SLURM_MEM_PER_NODE",
    ] {
        if let Ok(value) = env::var(name) {
            report["allocation"][name] = json!(value);
        }
    }
    write(&work.with_extension("build.json"), &report).map_err(|e| e.to_string())
}
