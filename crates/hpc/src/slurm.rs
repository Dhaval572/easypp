//! Build on one compute task, then launch the chosen program with Slurm.
use crate::config::{Config, Profile};
use crate::hpc::replay_stack;
use crate::{objects, progress};
use easypp_core::{generated, options::Options, ui};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

mod batch;
pub use batch::{
    Submission, Submitted, accounting, cancel, check_job, cluster_name, latest_log, log_path,
    status, submit,
};

const LAUNCHER: &str = "run.slurm";
const SCRIPT: &str = include_str!("run.slurm");
const PLAN_DIR: &str = ".easypp-slurm-";
const PLAN_FILE: &str = "plan.json";
const PLAN: &str = "EASYPP_SLURM_PLAN";
const PHASE: &str = "EASYPP_SLURM_PHASE";
const JOB: &str = "EASYPP_SLURM_LAUNCHED";
const ALLOCATING: &str = "EASYPP_SLURM_ALLOCATING";
const MPI_TYPE: &str = "EASYPP_SLURM_MPI_TYPE";
const EASYBUILD_PREFIX: &str = "EASYPP_SLURM_EASYBUILD_PREFIX";

// Site login scripts may set their own default before the worker starts.
fn preserve_easybuild_prefix(command: &mut Command) {
    command.env_remove(EASYBUILD_PREFIX);
    if let Some(prefix) = env::var_os("EASYBUILD_PREFIX").filter(|prefix| !prefix.is_empty()) {
        command.env(EASYBUILD_PREFIX, prefix);
    }
}

impl Profile {
    fn resources(&self, command: &mut Command) -> Result<(), String> {
        let tasks = self.tasks()?;
        command
            .arg(format!("--nodes={}", self.nodes))
            .arg(format!("--ntasks={tasks}"))
            .arg(format!("--ntasks-per-node={}", self.tasks_per_node))
            .arg(format!("--cpus-per-task={}", self.cpus_per_task));
        if self.gpus_per_node != 0 {
            command.arg(format!("--gres=gpu:{}", self.gpus_per_node));
        } else if self.gpus_per_task != 0 {
            command.arg(format!("--gpus-per-task={}", self.gpus_per_task));
        }
        for (flag, value) in [
            ("account", &self.account),
            ("mem", &self.memory),
            ("partition", &self.partition),
            ("qos", &self.qos),
            ("constraint", &self.constraint),
            ("time", &self.time),
        ] {
            if let Some(value) = value {
                command.arg(format!("--{flag}={value}"));
            }
        }
        ui::status(
            "Allocating",
            &format!(
                "Slurm resources ({} node(s), {tasks} task(s), {} CPU(s) per task)",
                self.nodes, self.cpus_per_task
            ),
        );
        Ok(())
    }

    fn allocate(&self, program: &Path) -> Result<ExitStatus, String> {
        let mut command = Command::new("salloc");
        self.resources(&mut command)?;
        command
            .env(ALLOCATING, "1")
            .arg(program)
            .args(env::args_os().skip(1))
            .status()
            .map_err(|e| format!("cannot request a Slurm allocation with salloc: {e}"))
    }
}

#[derive(Deserialize, Serialize)]
pub struct Prepared {
    pub executable: PathBuf,
    pub qml: bool,
    mpi: bool,
    sha256: BTreeMap<PathBuf, String>,
    modules: Vec<String>,
    module_path: Option<String>,
}

impl Prepared {
    fn read(path: &Path) -> Result<Self, String> {
        let data = generated::read_text(path)
            .map_err(|e| format!("cannot read the Slurm launch plan: {e}"))?;
        serde_json::from_str(&data).map_err(|e| format!("invalid Slurm launch plan: {e}"))
    }

    fn verify(&self, staging: &Path) -> Result<(), String> {
        let exe = self
            .executable
            .strip_prefix(staging)
            .map_err(|_| "executable outside the launch directory")?;
        let mut verified = objects::Verified::load(staging, staging);
        self.verify_files(staging, exe, |file, relative| {
            verified.digest(file, relative).map(|(hash, _)| hash)
        })
        .map_err(|e| e.to_string())?;
        verified
            .save()
            .map_err(|e| format!("cannot record verified launch files: {e}"))
    }

    fn verify_files(
        &self,
        staging: &Path,
        exe: &Path,
        mut digest: impl FnMut(&Path, &Path) -> io::Result<String>,
    ) -> io::Result<()> {
        if exe.parent() != Some(Path::new("bin")) || !self.sha256.contains_key(exe) {
            return Err(io::Error::other("untracked executable in launch plan"));
        }
        // The loader and XDG search these directories. An extra file can
        // change the program even if every recorded hash still matches.
        let mut pending = vec![PathBuf::new()];
        let mut seen = 0;
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(staging.join(&dir))? {
                let entry = entry?;
                let relative = dir.join(entry.file_name());
                if dir.as_os_str().is_empty()
                    && !matches!(relative.to_str(), Some("bin" | "lib" | "gen"))
                {
                    continue;
                }
                if entry.file_type()?.is_dir() {
                    pending.push(relative);
                    continue;
                }
                let expected = self.sha256.get(&relative).ok_or_else(|| {
                    io::Error::other(format!("untracked launch file: {}", relative.display()))
                })?;
                if !digest(&entry.path(), &relative).is_ok_and(|hash| hash == *expected) {
                    return Err(io::Error::other(format!(
                        "launch file failed SHA-256 verification: {}",
                        entry.path().display()
                    )));
                }
                seen += 1;
            }
        }
        if seen != self.sha256.len() {
            return Err(io::Error::other("missing file in launch directory"));
        }
        Ok(())
    }
}

/// Archived plans retain the absolute path from the compute node. Only
/// read files under the supplied directory, ignoring the old digest cache.
pub fn verify_archived_launch(staging: &Path, expected: &str) -> io::Result<()> {
    let plan = Prepared::read(&staging.join(PLAN_FILE)).map_err(io::Error::other)?;
    let name = plan
        .executable
        .file_name()
        .ok_or_else(|| io::Error::other("missing executable name"))?;
    let exe = Path::new("bin").join(name);
    if !plan.executable.ends_with(&exe)
        || plan.sha256.get(&exe).map(String::as_str) != Some(expected)
    {
        return Err(io::Error::other("launch plan disagrees with build report"));
    }
    plan.verify_files(staging, &exe, |path, _| {
        generated::digest_file(generated::open_generated(path)?)
    })
}

// Freeze under the build lock. Never link to mutable linker outputs.
// Keep bin/ and lib/ together for $ORIGIN.
fn snapshot(
    base: &Path,
    staging: &Path,
    store: Option<&Path>,
    source: &Path,
    hashes: &mut BTreeMap<PathBuf, String>,
) -> io::Result<()> {
    let relative = source.strip_prefix(base).map_err(io::Error::other)?;
    let dest = staging.join(relative);
    let meta = fs::symlink_metadata(source)?;
    if meta.is_dir() {
        for entry in fs::read_dir(source)? {
            snapshot(base, staging, store, &entry?.path(), hashes)?;
        }
    } else if meta.is_file() {
        generated::ensure_directory(dest.parent().unwrap())?;
        let hash = if let Some(store) = store {
            // A cancelled preparer can leave read-only files without a published plan.
            if let Err(error) = generated::remove_file(&dest)
                && error.kind() != io::ErrorKind::NotFound
            {
                return Err(error);
            }
            objects::freeze(store, source, &dest)?.0
        } else {
            let (mut input, meta) = generated::open_generated_with_metadata(source)?;
            let mut output = generated::create_output(&dest)?;
            io::copy(&mut input, &mut output)?;
            output.set_permissions(fs::Permissions::from_mode(
                meta.permissions().mode() & 0o500,
            ))?;
            generated::digest_file(generated::open_generated(&dest)?)?
        };
        hashes.insert(relative.to_owned(), hash);
    } else {
        return Err(io::Error::other(format!(
            "unexpected file type: {}",
            source.display()
        )));
    }
    Ok(())
}

#[cfg(test)]
fn test_plan(staging: &Path, sha256: BTreeMap<PathBuf, String>) -> Prepared {
    Prepared {
        executable: staging.join("bin/run"),
        sha256,
        qml: false,
        mpi: false,
        modules: vec![],
        module_path: None,
    }
}

#[test]
fn launch_rejects_untracked_runtime_files() {
    let dir = tempfile::tempdir().unwrap();
    let staging = dir.path();
    let executable = staging.join("bin/run");
    fs::create_dir(staging.join("bin")).unwrap();
    fs::write(&executable, "program").unwrap();
    let hash = generated::digest(&executable).unwrap();
    let plan = test_plan(staging, BTreeMap::from([("bin/run".into(), hash.clone())]));
    fs::write(staging.join(PLAN_FILE), serde_json::to_vec(&plan).unwrap()).unwrap();
    plan.verify(staging).unwrap();
    for extra in ["lib/stale.so", "gen/share/translations/stale.mo"] {
        let file = staging.join(extra);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "left over").unwrap();
        assert!(plan.verify(staging).unwrap_err().contains(extra));
        assert!(verify_archived_launch(staging, &hash).is_err());
        fs::remove_file(file).unwrap();
    }
}

#[test]
fn launch_plan_rejects_a_symlink_to_another_record() {
    let dir = tempfile::tempdir().unwrap();
    let record = dir.path().join("record.json");
    let path = dir.path().join(PLAN_FILE);
    let plan = test_plan(dir.path(), BTreeMap::new());
    fs::write(&record, serde_json::to_vec(&plan).unwrap()).unwrap();
    std::os::unix::fs::symlink(&record, &path).unwrap();
    assert!(Prepared::read(&path).is_err());
}

#[test]
fn shared_runtime_data_is_verified_again_after_replacement() {
    use std::os::unix::fs::MetadataExt;
    let dir = tempfile::tempdir().unwrap();
    let store = objects::open(dir.path()).unwrap();
    let base = dir.path().join("build");
    let data = Path::new("gen/share/large.dat");
    fs::create_dir_all(base.join("gen/share")).unwrap();
    fs::create_dir_all(base.join("bin")).unwrap();
    fs::write(base.join(data), vec![1; 1024 * 1024]).unwrap();
    fs::write(base.join("bin/run"), "program").unwrap();
    let stage = |name| {
        let staging = dir.path().join(name);
        let mut sha256 = BTreeMap::new();
        snapshot(&base, &staging, Some(&store), &base, &mut sha256).unwrap();
        let plan = test_plan(&staging, sha256);
        plan.verify(&staging).unwrap();
        (staging, plan)
    };
    let (a, first) = stage("a");
    let (b, second) = stage("b");
    assert_eq!(
        a.join(data).metadata().unwrap().ino(),
        b.join(data).metadata().unwrap().ino()
    );
    first.verify(&a).unwrap();
    assert!(a.join("verified.json").is_file());
    let replacement = dir.path().join("replacement");
    fs::write(&replacement, vec![2; 1024 * 1024]).unwrap();
    fs::rename(replacement, a.join(data)).unwrap();
    assert!(
        first
            .verify(&a)
            .unwrap_err()
            .contains("gen/share/large.dat")
    );
    second.verify(&b).unwrap();
    // Even an identical file with a cached digest must stay inside the bundle.
    let moved = dir.path().join("moved");
    fs::rename(b.join("gen"), &moved).unwrap();
    std::os::unix::fs::symlink(&moved, b.join("gen")).unwrap();
    assert!(second.verify(&b).is_err());
    assert!(
        snapshot(
            &base,
            &b,
            Some(&store),
            &base.join(data),
            &mut BTreeMap::new()
        )
        .is_err()
    );
}

pub fn save(
    root: &Path,
    executable: &Path,
    libraries: impl Iterator<Item = PathBuf>,
    mpi: bool,
    qml: bool,
    record_build: impl FnOnce(&Path, &str) -> Result<(), String>,
) -> Result<bool, String> {
    let Some(path) = plan_path(root, "prepare")?.or_else(|| local_plan(root)) else {
        return Ok(false);
    };
    let staging = path.parent().unwrap();
    let store = experiment_paths(root)
        .map(|(history, _)| objects::open(history))
        .transpose()
        .map_err(|e| format!("cannot open the experiment file store: {e}"))?;
    let base = executable
        .parent()
        .and_then(Path::parent)
        .ok_or("invalid Slurm executable path")?;
    let share = base.join("gen/share");
    let mut sha256 = BTreeMap::new();
    for file in std::iter::once(executable.to_owned())
        .chain(libraries)
        .chain(share.is_dir().then_some(share))
    {
        snapshot(base, staging, store.as_deref(), &file, &mut sha256)
            .map_err(|e| format!("cannot stage {} for Slurm: {e}", file.display()))?;
    }
    let relative = executable.strip_prefix(base).unwrap();
    if store.is_some() {
        // Publish provenance before the plan makes this bundle available
        // to other tasks. Use the digest of the copy they will run.
        let hash = sha256.get(relative).ok_or("missing staged executable")?;
        record_build(staging, hash)?;
    }
    let plan = Prepared {
        executable: staging.join(relative),
        sha256,
        qml,
        mpi,
        modules: env::var("LOADEDMODULES")
            .unwrap_or_default()
            .split(':')
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect(),
        module_path: env::var("MODULEPATH").ok(),
    };
    let data = serde_json::to_vec(&plan).map_err(|e| e.to_string())?;
    generated::publish_bytes(&path, &data, true)
        .map_err(|e| format!("cannot write the Slurm launch plan: {e}"))?;
    Ok(true)
}

pub fn prepared(root: &Path) -> Result<Option<Prepared>, String> {
    let Some(path) =
        plan_path(root, "launch")?.or_else(|| local_plan(root).filter(|p| p.is_file()))
    else {
        return Ok(None);
    };
    let mut plan = Prepared::read(&path)?;
    if job_id().is_none() {
        plan.verify(path.parent().unwrap())?;
    }
    replay_stack(
        std::mem::take(&mut plan.modules),
        plan.module_path.as_deref(),
    )?;
    Ok(Some(plan))
}

pub fn prepare_command(root: &Path, command: &mut Command) -> Result<(), String> {
    // An inherited LD_LIBRARY_PATH can override the binary's RUNPATH.
    if let Some(path) = plan_path(root, "launch")?.or_else(|| local_plan(root)) {
        let lib = path.with_file_name("lib");
        if lib.is_dir() {
            let inherited = env::var_os("LD_LIBRARY_PATH");
            let paths = std::iter::once(lib).chain(inherited.iter().flat_map(env::split_paths));
            command.env(
                "LD_LIBRARY_PATH",
                env::join_paths(paths).map_err(|e| e.to_string())?,
            );
        }
    }
    for name in [PLAN, PHASE, JOB, ALLOCATING, MPI_TYPE, EASYBUILD_PREFIX] {
        command.env_remove(name);
    }
    Ok(())
}

pub(super) fn easybuild_prefix(root: &Path) -> Result<Option<std::ffi::OsString>, String> {
    Ok(plan_path(root, "prepare")?.and_then(|_| env::var_os(EASYBUILD_PREFIX)))
}

fn cpus_per_task() -> usize {
    env::var("SLURM_CPUS_PER_TASK")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|&value| value > 0)
        .unwrap_or(1)
}

pub(crate) fn cpu_limit() -> Option<usize> {
    job_id()?;
    let available = std::thread::available_parallelism().map_or(1, usize::from);
    Some(available.min(cpus_per_task()))
}

pub fn limit_jobs(jobs: &mut usize, explicit: bool) {
    if let Some(limit) = cpu_limit()
        && *jobs > limit
    {
        if explicit && env::var_os(PHASE).is_none() {
            ui::warn(&format!("limiting --jobs to {limit} for this Slurm task"));
        }
        *jobs = limit;
    }
}

fn job_id() -> Option<std::ffi::OsString> {
    env::var_os("SLURM_JOB_ID").filter(|job| !job.is_empty())
}

fn experiment_paths(root: &Path) -> Option<(&Path, PathBuf)> {
    let work = PathBuf::from(env::var_os("EASYPP_EXPERIMENT_ROOT")?);
    let history = root.parent()?.parent()?;
    (root.parent()?.ends_with("builds")
        && history.ends_with(".easypp-experiments")
        && work.parent()?.parent()? == history
        && work.extension()? == "work")
        .then_some((history, work))
}

pub fn experiment_work(root: &Path) -> Option<PathBuf> {
    experiment_paths(root).map(|(_, work)| work)
}

pub fn build_only(root: &Path) -> bool {
    experiment_work(root).is_some_and(|path| {
        path.file_stem()
            .and_then(OsStr::to_str)
            .is_some_and(|s| s == "prepare" || s.starts_with("prepare-r"))
    })
}

pub fn experiment_bundle(root: &Path) -> Option<PathBuf> {
    Some(
        experiment_work(root)?
            .parent()?
            .join("launches")
            .join(root.file_name()?),
    )
}

fn local_plan(root: &Path) -> Option<PathBuf> {
    if job_id().is_some() {
        return None;
    }
    Some(experiment_bundle(root)?.join(PLAN_FILE))
}

fn plan_path(root: &Path, phase: &str) -> Result<Option<PathBuf>, String> {
    if env::var_os(PHASE).as_deref() != Some(OsStr::new(phase))
        || job_id().is_none_or(|job| env::var_os(JOB).as_ref() != Some(&job))
    {
        return Ok(None);
    }
    let path = env::var_os(PLAN).map(PathBuf::from).filter(|path| {
        path.file_name() == Some(OsStr::new(PLAN_FILE))
            && path.parent().is_some_and(|dir| {
                experiment_bundle(root).as_deref() == Some(dir)
                    || dir.parent() == Some(root)
                        && dir.file_name().is_some_and(|name| {
                            name.as_encoded_bytes().starts_with(PLAN_DIR.as_bytes())
                        })
            })
    });
    path.map(Some)
        .ok_or_else(|| "missing or invalid Slurm launch plan path".into())
}

// Query Slurm without creating a job step. Some versions list PMIx versions
// on a separate line on stderr, alongside the unversioned plugin.
fn mpi_plugin(configured: Option<&str>, environment: Option<&str>) -> Result<String, String> {
    let output = Command::new("srun")
        .arg("--mpi=list")
        .env_remove("SLURM_MPI_TYPE")
        .output()
        .map_err(|e| format!("cannot list Slurm MPI plugins: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "srun --mpi=list failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let listing = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let inherited = env::var("SLURM_MPI_TYPE").ok();
    let requested = configured.filter(|v| *v != "auto").or(inherited
        .as_deref()
        .filter(|v| !v.is_empty() && *v != "auto"));
    choose_plugin(requested, &listing).map_err(|error| {
        let setting = match environment {
            Some(name) if name != "local" => {
                format!("mpi under [environment.{name}.slurm] in easypp.conf")
            }
            _ => "SLURM_MPI_TYPE".to_owned(),
        };
        format!("{error} Choose a plugin from srun --mpi=list and set {setting}.")
    })
}

fn choose_plugin(requested: Option<&str>, listing: &str) -> Result<String, String> {
    let available = |name: &str| {
        listing.lines().any(|line| {
            line.trim() == name
                || (name.starts_with("pmix_v")
                    && line.split([' ', ',', '\t']).any(|word| word == name))
        })
    };
    let plugin = match requested {
        Some(name) if !matches!(name, "none" | "list") && available(name) => name,
        Some(name) => {
            return Err(format!(
                "Slurm MPI plugin {name} is unavailable for MPI launch."
            ));
        }
        None if available("pmix") => "pmix",
        None if available("pmi2") => "pmi2",
        None => return Err("Slurm lists neither pmix nor pmi2.".into()),
    };
    Ok(plugin.to_owned())
}

#[test]
fn selects_available_mpi_plugin() {
    assert_eq!(choose_plugin(None, "none\npmi2\npmix").unwrap(), "pmix");
    assert_eq!(choose_plugin(None, "none\npmi2").unwrap(), "pmi2");
    assert!(choose_plugin(None, "none").is_err());
    assert!(choose_plugin(Some("none"), "none").is_err());
    assert!(choose_plugin(Some("pmix_v1"), "pmix_v10").is_err());
}

pub(super) fn uses_pmix() -> bool {
    job_id().is_some()
        && (env::var_os("PMIX_RANK").is_some()
            || (env::var_os(PHASE).as_deref() == Some(OsStr::new("prepare"))
                && env::var(MPI_TYPE).is_ok_and(|value| value.starts_with("pmix"))))
}

fn in_task_step() -> bool {
    let step = ["SLURM_STEP_ID", "SLURM_STEPID"]
        .into_iter()
        .find_map(|name| env::var(name).ok().filter(|value| !value.is_empty()));
    if let Some(step) = step {
        // Slurm reserves the upper IDs for steps such as batch and interactive.
        const MAX_NORMAL_STEP_ID: u32 = 0xfffffff0;
        return step.parse::<u32>().is_ok_and(|id| id < MAX_NORMAL_STEP_ID);
    }

    // salloc can start a PTY without exporting a step ID. PMI variables
    // inherited by that shell are not proof that we are inside an MPI task.
    env::var_os("SLURM_PTY_PORT").is_none()
        && (env::var_os("PMIX_RANK").is_some() || env::var_os("PMI_RANK").is_some())
}

pub fn configured(root: &Path, environment: Option<&str>) -> Result<bool, String> {
    Ok(job_id().is_some() || Config::read(root, environment)?.slurm.is_some())
}

/// Release the project lock before waiting for a child that must build here.
/// A local build keeps the lock it used to select its environment.
pub fn run(root: &Path, force: bool, opts: &mut Options) -> Result<Option<ExitStatus>, String> {
    let Some(job) = job_id() else {
        if env::var_os(ALLOCATING).is_some() {
            return Err("salloc started easypp without a Slurm job ID".into());
        }
        if let Some(profile) = Config::read(root, opts.environment.as_deref())?
            .slurm
            .or_else(|| force.then(Profile::default))
        {
            opts.release_project();
            return profile.allocate(&current_program()?).map(Some);
        }
        return Ok(None);
    };

    if env::var_os(JOB).as_ref() == Some(&job) || in_task_step() {
        return Ok(None);
    }

    let profile = Config::read(root, opts.environment.as_deref())?
        .slurm
        .unwrap_or_default();
    opts.release_project();
    let environment = opts.environment.as_deref();
    let program = current_program()?;
    let temporary;
    let bundle = experiment_bundle(root);
    let staging = if let Some(dir) = &bundle {
        dir.as_path()
    } else {
        temporary = tempfile::Builder::new()
            .prefix(PLAN_DIR)
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(root)
            .map_err(|e| format!("cannot create the Slurm launch plan directory: {e}"))?;
        temporary.path()
    };
    let plan_path = staging.join(PLAN_FILE);
    let cpus = cpus_per_task();
    // New builds need the plugin for MPI discovery. Array tasks reusing a
    // serial plan can skip srun --mpi=list entirely.
    let mpi_type = std::cell::LazyCell::new(|| mpi_plugin(profile.mpi.as_deref(), environment));
    {
        // Only a new execution class needs a build. Release the lock before
        // launching so independently scheduled array tasks can overlap.
        let _lock = if bundle.is_some() && !plan_path.is_file() {
            Some(easypp_core::layout::lock(staging)?)
        } else {
            None
        };
        if !plan_path.is_file() {
            let status = prepare_step(&job, &plan_path, cpus, &mpi_type, &program)?;
            if !status.success() {
                return Ok(Some(status));
            }
        }
    }
    let plan = Prepared::read(&plan_path)?;
    if build_only(root) {
        use std::os::unix::process::ExitStatusExt;
        return Ok(Some(ExitStatus::from_raw(0)));
    }

    // Verify once for this launch before srun fans out across MPI ranks.
    plan.verify(staging)?;
    let mut launch = launcher(root, bundle.is_some())?;
    let mode = if plan.mpi { "mpi" } else { "single" };
    ui::status("Launching", &format!("Slurm job {}", job.to_string_lossy()));
    let thread_limit = env::var("OMP_THREAD_LIMIT")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|&value| value > 0)
        .unwrap_or(cpus)
        .min(cpus);
    // Use srun's environment interface so existing and edited launchers
    // receive the same defaults and can override them with explicit flags.
    let plugin = if plan.mpi {
        mpi_type.as_deref().map_err(Clone::clone)?
    } else {
        "none"
    };
    launch.env("SLURM_MPI_TYPE", plugin);
    if let Some(binding) = profile.cpu_bind {
        launch.env("SLURM_CPU_BIND", binding);
    }
    if let Some(binding) = profile.gpu_bind {
        launch.env("SLURM_GPU_BIND", binding);
    }
    if profile.gpus_per_task != 0 {
        launch.env("SLURM_GPUS_PER_TASK", profile.gpus_per_task.to_string());
    }
    launch
        .env("OMP_THREAD_LIMIT", thread_limit.to_string())
        .env_remove("BASH_ENV")
        .env_remove("PMI_RANK")
        .env_remove("PMIX_RANK")
        .env(JOB, job)
        .env(PLAN, plan_path)
        .env(PHASE, "launch")
        .env("SLURM_EXPORT_ENV", "ALL")
        .env("SRUN_EXPORT_ENV", "ALL")
        .arg(mode)
        .arg(program)
        .args(env::args_os().skip(1))
        .status()
        .map(Some)
        .map_err(|e| format!("cannot run {LAUNCHER}: {e}"))
}

fn prepare_step(
    job: &OsStr,
    plan_path: &Path,
    cpus: usize,
    mpi_type: &Result<String, String>,
    program: &Path,
) -> Result<ExitStatus, String> {
    ui::status("Preparing", &format!("Slurm job {}", job.to_string_lossy()));
    let mut prepare = Command::new("srun");
    prepare
        .args([
            "--export=ALL",
            "--nodes=1",
            "--ntasks=1",
            "--ntasks-per-node=1",
            "--mpi=none",
        ])
        .arg(format!("--cpus-per-task={cpus}"))
        .env(JOB, job)
        .env(PLAN, plan_path)
        .env(PHASE, "prepare")
        .env(MPI_TYPE, mpi_type.as_deref().unwrap_or("none"))
        .env_remove("PMI_RANK")
        .env_remove("PMIX_RANK")
        .env_remove("BASH_ENV");
    preserve_easybuild_prefix(&mut prepare);
    if env::var_os("LMOD_CMD").is_none_or(|value| value.is_empty()) {
        prepare.args(["bash", "--login", "-c", "exec \"$@\"", "easypp-slurm"]);
    }
    let mut child = prepare
        .arg(program)
        .args(env::args_os().skip(1))
        .spawn()
        .map_err(|e| format!("cannot start a Slurm build task with srun: {e}"))?;
    progress::wait(&mut child, progress::INTERVAL, |elapsed| {
        eprintln!(
            "HPC: still waiting for the build step in Slurm job {} ({} s elapsed). Slurm may still be starting the step, or the compute node may still be building.",
            job.to_string_lossy(),
            elapsed.as_secs()
        );
    })
    .map_err(|e| format!("cannot wait for the Slurm build task: {e}"))
}

fn current_program() -> Result<PathBuf, String> {
    env::current_exe().map_err(|e| format!("cannot locate easypp: {e}"))
}

fn launcher(root: &Path, batch: bool) -> Result<Command, String> {
    let path = root.join(LAUNCHER);
    let mut bash = Command::new("bash");
    match fs::symlink_metadata(&path) {
        Ok(_) => (),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            // The default launcher is already frozen in the batch worker.
            // Do not add a new input to a shared build workspace.
            if batch {
                bash.args(["-c", SCRIPT, LAUNCHER]);
                return Ok(bash);
            }
            match generated::publish(&path, SCRIPT, false) {
                Ok(()) => ui::status("Wrote", LAUNCHER),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
                Err(e) => return Err(format!("cannot write {}: {e}", path.display())),
            }
        }
        Err(e) => return Err(format!("cannot inspect {}: {e}", path.display())),
    }
    bash.arg(path);
    Ok(bash)
}

#[test]
fn staging_rejects_a_redirected_source_parent_with_or_without_a_store() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("build");
    let other = dir.path().join("other");
    fs::create_dir(&base).unwrap();
    fs::create_dir(&other).unwrap();
    fs::write(other.join("run"), "data").unwrap();
    std::os::unix::fs::symlink(other, base.join("bin")).unwrap();
    let store = objects::open(dir.path()).unwrap();
    for storage in [None, Some(store.as_path())] {
        let staging = dir.path().join("stage");
        assert!(
            snapshot(
                &base,
                &staging,
                storage,
                &base.join("bin/run"),
                &mut BTreeMap::new()
            )
            .is_err()
        );
        assert!(!staging.join("bin/run").exists());
    }
}
