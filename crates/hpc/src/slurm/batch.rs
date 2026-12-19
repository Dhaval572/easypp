//! Submit the normal Slurm run workflow from a login node.
use super::Config;
use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::process::Command;

// Slurm spools the script. Keep all user inputs in argv, never shell source.
const SCRIPT: &str = r#"#!/bin/bash -l
set -e
: "${SLURM_JOB_ID:?missing Slurm job ID}"
if [[ -n ${EASYPP_SLURM_EASYBUILD_PREFIX:-} ]]; then
    export EASYBUILD_PREFIX="$EASYPP_SLURM_EASYBUILD_PREFIX"
fi
unset EASYPP_SLURM_EASYBUILD_PREFIX
cd -- "$1"
expected=$2
shift 2
# Older Slurm versions have no %r filename token. Keep the initial log
# open in append mode and redirect the restarted worker before it starts.
restart=${SLURM_RESTART_COUNT:-0}
id=$SLURM_JOB_ID
if [[ -n ${SLURM_ARRAY_JOB_ID:-} ]]; then
    id=${SLURM_ARRAY_JOB_ID}_${SLURM_ARRAY_TASK_ID}
fi
[[ $id =~ ^[0-9]+(_[0-9]+)?$ ]] || exit 1
if [[ $restart != 0 ]]; then
    [[ $restart =~ ^[1-9][0-9]*$ ]] || exit 1
    set -C
    exec >"slurm-$id-r$restart.out" 2>&1
fi
# A successful exec replaces the shell without running its EXIT trap.
# Record startup failures even when the worker itself cannot run.
trap 'command -p mkdir -p -- "failed-starts/$id-r$restart"' EXIT
# The digest travels with the spooled script. Run the same open file
# we verified, even if the directory entry changes during the check.
if [[ ! -f ./easypp || -L ./easypp ]]; then
    echo "easypp: expected a regular frozen worker" >&2
    exit 1
fi
exec 9< ./easypp
actual=$(command -p sha256sum <&9)
if [[ ${actual%% *} != "$expected" ]]; then
    echo "easypp: frozen worker failed SHA-256 verification" >&2
    exit 1
fi
exec /proc/self/fd/9 "$@"
"#;

pub enum Submission<'a> {
    Build,
    Array(&'a str, u64),
    Single,
}

pub struct Submitted {
    pub id: u64,
    pub cluster: Option<String>,
}

fn target_cluster() -> Result<Option<String>, String> {
    let Some(value) = env::var_os("SLURM_CLUSTERS").filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    value
        .into_string()
        .ok()
        .filter(|s| {
            !s.contains(',') && !s.trim().eq_ignore_ascii_case("all") && !s.trim().is_empty()
        })
        .map(Some)
        .ok_or_else(|| "Select one cluster in SLURM_CLUSTERS before cancelling a job.".into())
}

// Login nodes often have no allocation environment. Query the controller
// at most once for the preparation and array pair, only for bare job IDs.
pub fn cluster_name() -> Option<String> {
    static NAME: std::sync::LazyLock<Option<String>> = std::sync::LazyLock::new(|| {
        if let Some(target) = target_cluster().ok()? {
            return Some(target);
        }
        // An inherited allocation variable can describe a previous login.
        controller_cluster().or_else(|| {
            env::var("SLURM_CLUSTER_NAME")
                .ok()
                .filter(|s| !s.is_empty())
        })
    });
    NAME.clone()
}

fn controller_cluster() -> Option<String> {
    let out = Command::new("scontrol")
        .args(["show", "config"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|line| {
            let (field, value) = line.split_once('=')?;
            (field.trim() == "ClusterName" && !value.trim().is_empty())
                .then(|| value.trim().to_owned())
        })
}

pub fn submit(
    root: &Path,
    cwd: &Path,
    worker_sha256: &str,
    args: &[OsString],
    submission: Submission,
    environment: Option<&str>,
) -> Result<Option<Submitted>, String> {
    let mut profile = Config::read(&cwd.join("source"), environment)?
        .slurm
        .unwrap_or_default();
    let mut command = Command::new("sbatch");
    super::preserve_easybuild_prefix(&mut command);
    if matches!(submission, Submission::Build) {
        profile.nodes = 1;
        profile.tasks_per_node = 1;
    }
    profile.resources(&mut command)?;
    let pattern = if let Submission::Array(indices, build) = submission {
        if indices.is_empty()
            || !indices
                .bytes()
                .all(|c| c.is_ascii_digit() || b"-:,%".contains(&c))
        {
            return Err("invalid --array indices. Use a Slurm range such as 0-15%4".into());
        }
        command
            .arg(format!("--dependency=afterok:{build}"))
            .arg("--kill-on-invalid-dep=yes")
            .arg(format!("--array={indices}"));
        "%A_%a"
    } else {
        "%j"
    };
    // Relative to --chdir, so '%' in the checkout path isn't a Slurm token.
    let dir = cwd.strip_prefix(root).map_err(|e| e.to_string())?;
    command
        .arg("--open-mode=append")
        .arg(format!("--output={}", log_path(dir, pattern).display()));
    let mut script = tempfile::NamedTempFile::new().map_err(|e| e.to_string())?;
    script
        .write_all(SCRIPT.as_bytes())
        .map_err(|e| e.to_string())?;
    let output = command
        .args(["--parsable", "--export=ALL", "--job-name=easypp", "--chdir"])
        .arg(root)
        .arg(script.path())
        .arg(cwd)
        .arg(worker_sha256)
        .args(args)
        .stderr(std::process::Stdio::inherit())
        .output()
        .map_err(|e| if e.kind()==std::io::ErrorKind::NotFound {
            "Slurm submission requires sbatch on PATH. Use --backend local to explicitly run here.".to_string()
        } else { format!("cannot run sbatch: {e}") })?;
    if !output.status.success() {
        return Err(format!("sbatch exited with {}", output.status));
    }
    // A site wrapper may print unexpected output after accepting a job.
    // The caller must retain the snapshot even in that case.
    let Ok(response) = std::str::from_utf8(&output.stdout) else {
        return Ok(None);
    };
    let mut fields = response.trim().split(';');
    let Some(id) = fields.next().and_then(job_number) else {
        return Ok(None);
    };
    let cluster = match fields.next() {
        None => cluster_name(),
        Some(name)
            if !name.is_empty()
                && fields.next().is_none()
                && !name.chars().any(|c| c.is_whitespace() || c.is_control()) =>
        {
            Some(name.to_owned())
        }
        _ => return Ok(None),
    };
    Ok(Some(Submitted { id, cluster }))
}

// Keep submission, dependency and history IDs canonical and exclude Slurm's
// reserved high unsigned values.
fn job_number(s: &str) -> Option<u64> {
    if s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<i32>().ok().map(|n| n as u64)
}

fn valid_job(id: &str) -> bool {
    let (job, task) = id.split_once('_').map_or((id, None), |(j, t)| (j, Some(t)));
    job_number(job).is_some() && task.is_none_or(|t| t == "0" || job_number(t).is_some())
}

pub fn check_job(id: &str) -> Result<(), String> {
    if valid_job(id) {
        Ok(())
    } else {
        Err(format!(
            "invalid Slurm job ID {id:?}. Use a job number or a single array task such as 123_4."
        ))
    }
}

pub fn cancel(job: &str) -> Result<std::process::ExitStatus, String> {
    check_job(job)?;
    target_cluster()?;
    Command::new("scancel")
        .arg("--name=easypp")
        .arg(job)
        .status()
        .map_err(|e| format!("cannot run scancel: {e}"))
}

pub fn status(job: Option<&str>) -> Result<(), String> {
    let mut queue = Command::new("squeue");
    queue.arg("--me");
    let Some(job) = job else {
        let status = queue
            .arg("--name=easypp")
            .status()
            .map_err(|e| format!("cannot run squeue: {e}"))?;
        return if status.success() {
            Ok(())
        } else {
            Err(format!("squeue exited with {status}"))
        };
    };
    check_job(job)?;
    let filter = format!("--jobs={job}");
    let live = queue
        .arg(&filter)
        .args(["--noheader", "--format=%i %T %M %R"])
        .output()
        .map_err(|e| format!("cannot run squeue: {e}"))?;
    if live.status.success() && !live.stdout.trim_ascii().is_empty() {
        print!("{}", String::from_utf8_lossy(&live.stdout));
        return Ok(());
    }
    // Completed jobs disappear from squeue before their accounting records expire.
    let past = Command::new("sacct")
        .arg(filter)
        .args([
            "--allocations",
            "--noheader",
            "--format=JobID%25,State%20,Elapsed,ExitCode",
        ])
        .output()
        .map_err(|e| format!("cannot run sacct for job {job}: {e}"))?;
    if !past.status.success() {
        return Err(format!(
            "sacct failed for job {job}: {}",
            String::from_utf8_lossy(&past.stderr).trim()
        ));
    }
    if past.stdout.trim_ascii().is_empty() {
        return Err(format!("no queue or accounting record for Slurm job {job}"));
    }
    print!("{}", String::from_utf8_lossy(&past.stdout));
    Ok(())
}

pub fn latest_log(root: &Path) -> std::io::Result<Option<std::path::PathBuf>> {
    Ok(std::fs::read_dir(root)?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let id = name
                .to_str()?
                .strip_prefix("slurm-")?
                .strip_suffix(".out")?;
            let id = match id.split_once("-r") {
                Some((id, n)) if n.parse::<u32>().is_ok_and(|n| n > 0) => id,
                _ => id,
            };
            if !valid_job(id) || !entry.file_type().ok()?.is_file() {
                return None;
            }
            Some((entry.metadata().ok()?.modified().ok()?, entry.path()))
        })
        .max()
        .map(|(_, path)| path))
}

pub fn log_path(dir: &Path, id: &str) -> std::path::PathBuf {
    dir.join(format!("slurm-{id}.out"))
}

/// Query project jobs together. Preserve per-step MaxRSS in Slurm's own units.
pub fn accounting(ids: &[String]) -> BTreeMap<String, BTreeMap<String, serde_json::Value>> {
    use serde_json::json;
    let mut clusters = BTreeMap::new();
    let mut restarts = true;
    for chunk in ids.chunks(500) {
        if !chunk.iter().all(|id| valid_job(id)) {
            continue;
        }
        let query = |restarts: bool| {
            let extra = if restarts { ",Restarts" } else { "" };
            Command::new("sacct")
                .args(["--noheader","--parsable2","--array"])
                .arg(format!("--format=JobID,State,ExitCode,ElapsedRaw,TotalCPU,MaxRSS,AllocCPUS,JobName,Cluster{extra}"))
                .arg(format!("--jobs={}",chunk.join(","))).output()
        };
        let Ok(mut out) = query(restarts) else { break };
        if restarts
            && !out.status.success()
            && String::from_utf8_lossy(&out.stderr)
                .to_ascii_lowercase()
                .contains("restarts")
        {
            restarts = false;
            let Ok(legacy) = query(false) else { break };
            out = legacy;
        }
        if !out.status.success() {
            break;
        }
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let fields = line.split('|').collect::<Vec<_>>();
            let [
                id,
                state,
                exit,
                elapsed,
                cpu,
                rss,
                cpus,
                name,
                cluster,
                extra @ ..,
            ] = fields.as_slice()
            else {
                continue;
            };
            let mut data = json!({"cluster":cluster,"state":state.split_whitespace().next(),"exit_code":exit,
                "elapsed_seconds":elapsed.parse::<u64>().ok(),"total_cpu":cpu,
                "max_rss":(!rss.is_empty()).then_some(rss),"allocated_cpus":cpus.parse::<u32>().ok()});
            if let Some(count) = extra.first().and_then(|n| n.parse::<u32>().ok()) {
                data["restart_count"] = json!(count);
            }
            let records = clusters
                .entry((*cluster).to_owned())
                .or_insert_with(BTreeMap::new);
            if let Some((parent, step)) = id.split_once('.') {
                if let Some(record) = records.get_mut(parent) {
                    let record: &mut serde_json::Value = record;
                    record["steps"][step] = data;
                }
            } else if *name == "easypp" {
                records.insert((*id).to_owned(), data);
            }
        }
    }
    clusters
}
