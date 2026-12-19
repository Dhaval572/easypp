use super::accounting::Accounting;
use super::records::Records;
use super::*;
use std::io::Write;
use std::os::unix::fs::MetadataExt;

const UNKNOWN: &str = "unknown job or array task in this project";

impl Job {
    fn is_preparation(&self, id: &str) -> bool {
        self.build_job_id
            .is_some_and(|build| build.to_string() == id)
    }

    fn slurm_task(&self, id: &str, preparation: bool) -> io::Result<Option<u32>> {
        let Some((parent, task)) = id.split_once('_') else {
            return Ok(None);
        };
        let index = task.parse().map_err(io::Error::other)?;
        if !preparation
            && let Some(spec) = &self.array
            && Array::contains(spec, index)?
        {
            return Ok(Some(index));
        }
        Err(io::Error::other(format!(
            "unknown task {id} for recorded Slurm job {parent}"
        )))
    }
}

pub(super) fn records(
    root: &Path,
    filter: Option<&str>,
) -> io::Result<Vec<(PathBuf, Job, Option<u32>)>> {
    let rows = matching(root, filter, false, user_id())?;
    if rows.is_empty() && filter.is_some() {
        return Err(io::Error::other(UNKNOWN));
    }
    Ok(rows)
}

// A preparation ID can select a historical status report, but must never
// select its entire parent submission for archive --remove.
fn matching(
    root: &Path,
    filter: Option<&str>,
    include_restored_preparations: bool,
    uid: u32,
) -> io::Result<Vec<(PathBuf, Job, Option<u32>)>> {
    let history = root.join(HISTORY);
    let mut jobs = Vec::new();
    if generated::directory_exists(&history)? {
        for dir in layout::sorted_entries(&history) {
            let Some(name) = dir.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if !name.starts_with(LOCAL) && !name.starts_with("slurm-") {
                continue;
            }
            // Shared checkouts can contain another user's private submissions.
            match dir.symlink_metadata() {
                Ok(meta) if meta.uid() != uid => continue,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
                _ => {}
            }
            let job: Job = match read(&dir.join("job.json")) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                other => other?,
            };
            let index = match filter {
                Some(id)
                    if include_restored_preparations && job.restored && job.is_preparation(id) =>
                {
                    None
                }
                Some(id) if id != job.id => {
                    let Some(task) = id
                        .strip_prefix(&job.id)
                        .and_then(|rest| rest.strip_prefix('_'))
                    else {
                        continue;
                    };
                    let number = task.parse::<u32>().map_err(io::Error::other)?;
                    if task != number.to_string() {
                        continue;
                    }
                    Some(number)
                }
                _ => None,
            };
            if index.is_some()
                && Array::parse(job.array.as_deref())?
                    .tasks
                    .binary_search(&index)
                    .is_err()
            {
                continue;
            }
            jobs.push((dir, job, index));
        }
    }
    jobs.sort_by_key(|(_, job, _)| job.submitted);
    Ok(jobs)
}

#[test]
fn history_skips_foreign_submissions_before_reading_their_records() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join(HISTORY).join("local-example");
    fs::create_dir_all(&dir).unwrap();
    write(&dir.join("job.json"), &Job::default()).unwrap();
    let jobs = |uid| matching(root.path(), None, false, uid).unwrap();
    assert_eq!(jobs(user_id()).len(), 1);
    assert!(jobs(user_id() ^ 1).is_empty());
}

pub(super) fn tasks(job: &Job, index: Option<u32>) -> io::Result<Vec<Option<u32>>> {
    if index.is_some() {
        Ok(vec![index])
    } else {
        Ok(Array::parse(job.array.as_deref())?.tasks)
    }
}

// A numeric ID can name a different job on another scheduler, or be reused
// on the same one. Include preparation jobs even if array submission failed.
fn slurm_jobs(root: &Path, id: &str) -> io::Result<Vec<(PathBuf, Job, bool)>> {
    let parent = id.split('_').next().unwrap();
    Ok(records(root, None)?
        .into_iter()
        .filter_map(|(dir, job, _)| {
            let preparation = job.is_preparation(parent);
            (job.backend == "slurm" && (preparation || job.id == parent)).then_some((
                dir,
                job,
                preparation,
            ))
        })
        .collect())
}

pub(super) fn slurm_log(
    root: &Path,
    id: &str,
    submission: Option<&str>,
) -> Result<PathBuf, String> {
    slurm::check_job(id)?;
    let mut jobs = slurm_jobs(root, id).map_err(|e| e.to_string())?;
    if let Some(name) = submission {
        jobs.retain(|(dir, _, _)| dir.file_name().is_some_and(|s| s == name));
        if jobs.is_empty() {
            return Err(format!("unknown submission {name:?} for Slurm job {id}"));
        }
    }
    match jobs.as_slice() {
        [] => Ok(slurm::log_path(root, id)),
        [(dir, job, preparation)] => {
            let index = job
                .slurm_task(id, *preparation)
                .map_err(|e| e.to_string())?;
            if let (false, None, Some(spec)) = (*preparation, index, &job.array) {
                let first = Array::first_index(spec).map_err(|e| e.to_string())?;
                let selector = submission
                    .map(|s| format!(" --submission {s}"))
                    .unwrap_or_default();
                return Err(format!(
                    "Slurm array {id} has a log per task. Try `easypp jobs logs {id}_{first}{selector}`."
                ));
            }
            let base = if *preparation {
                dir.join("prepare")
            } else {
                task_path(dir, index)
            };
            let mut task = Records::load(&base, index).map_err(|e| e.to_string())?;
            attempts::Failures::read(dir)
                .map_err(|e| e.to_string())?
                .apply(&base, id, &mut task);
            Ok(job.slurm_log(root, dir, id, &task))
        }
        _ => {
            let mut message = format!("ambiguous Slurm job {id}. Choose a submission:");
            for (dir, job, preparation) in jobs {
                let name = dir.file_name().unwrap().to_string_lossy();
                let cluster = if preparation {
                    &job.build_cluster
                } else {
                    &job.cluster
                };
                message.push_str(&format!(
                    "\n  easypp jobs logs {id} --submission {name}  # {} submitted={}",
                    cluster.as_deref().unwrap_or("unknown cluster"),
                    job.submitted
                ));
            }
            Err(message)
        }
    }
}

pub(super) fn check_cancel_target(root: &Path, id: &str) -> io::Result<()> {
    let mut jobs = slurm_jobs(root, id)?.into_iter();
    let Some((dir, job, preparation)) = jobs.next() else {
        return Ok(());
    };
    if jobs.next().is_some() {
        return Err(io::Error::other(format!(
            "ambiguous Slurm job {id} in project history. Check squeue on the intended cluster before cancelling."
        )));
    }
    if job.restored {
        return Err(io::Error::other("cannot cancel a restored experiment"));
    }
    let index = job.slurm_task(id, preparation)?;
    let mut expected = if preparation {
        job.build_cluster
    } else {
        job.cluster
    };
    if expected.is_none() {
        // Older records may only identify the cluster inside an allocation.
        let base = if preparation || (index.is_none() && job.array.is_some()) {
            dir.join("prepare")
        } else {
            task_path(&dir, index)
        };
        expected = accounting::cluster_of(&Records::load(&base, index)?).map(str::to_owned);
    }
    if let Some(expected) = expected {
        let current = slurm::cluster_name().ok_or_else(|| io::Error::other(format!(
            "cannot verify the active Slurm cluster for job {id} on {expected}. Check scontrol show config and SLURM_CLUSTERS."
        )))?;
        if current != expected {
            return Err(io::Error::other(format!(
                "Slurm job {id} was recorded on {expected}. Refusing to cancel it on {current}."
            )));
        }
    }
    Ok(())
}

pub fn status(id: Option<&str>, json: bool, builds: bool) -> Result<ExitCode, String> {
    if builds {
        list_builds(&project()?, id, json).map_err(|e| e.to_string())?;
        return Ok(ExitCode::SUCCESS);
    }
    let local = id.is_some_and(|s| s.starts_with(LOCAL));
    match project() {
        Ok(root) => {
            let jobs = matching(&root, id, true, user_id()).map_err(|e| e.to_string())?;
            let scheduler = !json && !local && process::in_path("squeue");
            let use_history =
                !jobs.is_empty() && (id.is_none() || jobs.iter().all(|(_, job, _)| job.restored));
            if !scheduler || use_history {
                if jobs.is_empty() && id.is_some() {
                    return Err(UNKNOWN.into());
                }
                list(&root, id, json, &jobs).map_err(|e| e.to_string())?;
                return Ok(ExitCode::SUCCESS);
            }
        }
        Err(e) if json || local => return Err(e),
        Err(_) => {}
    }
    slurm::status(id)?;
    Ok(ExitCode::SUCCESS)
}

fn cluster_label(cluster: Option<&str>) -> String {
    cluster.map_or_else(String::new, |name| format!(" cluster={name}"))
}

// A compatible array can have 100,000 tasks and only one build report.
// Keep the last serialized report, even when streaming an entire project.
#[derive(Default)]
struct BuildReport {
    path: PathBuf,
    json: String,
}

impl BuildReport {
    fn load(&mut self, dir: &Path, base: &Path, task: &Task) -> io::Result<&str> {
        let path = match &task.build_key {
            Some(key) if storage::hex_key(key) => dir.join("launches").join(key).join("build.json"),
            _ => base.with_extension("build.json"),
        };
        if path != self.path {
            self.json = match read::<Value>(&path) {
                Ok(report) => serde_json::to_string(&report)?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok("null"),
                Err(e) => return Err(e),
            };
            self.path = path;
        }
        Ok(&self.json)
    }
}

fn work_summary(work: &Value) -> String {
    let Some(counts) = work.as_object().filter(|c| !c.is_empty()) else {
        return "work unknown".into();
    };
    let ran: Vec<_> = counts
        .iter()
        .filter(|(_, n)| **n != 0)
        .map(|(name, n)| format!("{name}={n}"))
        .collect();
    if ran.is_empty() {
        "reused".into()
    } else {
        ran.join(" ")
    }
}

// Each launch directory holds one report, even when thousands of tasks use it.
// Listing builds needs neither a scheduler query nor a scan of task states.
fn list_builds(root: &Path, id: Option<&str>, json: bool) -> io::Result<()> {
    use serde::ser::{SerializeSeq, Serializer};
    let jobs = records(root, id)?;
    let mut out = io::BufWriter::new(io::stdout());
    let mut serializer = serde_json::Serializer::new(&mut out);
    let mut rows = json.then(|| serializer.serialize_seq(None)).transpose()?;
    for (dir, job, index) in jobs {
        let selected = if index.is_some() {
            let task = Records::load(&task_path(&dir, index), index)?;
            let Some(key) = task.build_key else { continue };
            Some(key)
        } else {
            None
        };
        let prepared = if job.build_job_id.is_some() {
            Task::load(&dir.join("prepare"))?.build_key
        } else {
            None
        };
        let launches = dir.join("launches");
        if !generated::directory_exists(&launches)? {
            continue;
        }
        for bundle in layout::sorted_entries(&launches) {
            let Some(key) = bundle
                .file_name()
                .and_then(|s| s.to_str())
                .filter(|k| storage::hex_key(k))
            else {
                continue;
            };
            if selected.as_ref().is_some_and(|s| s != key) || !bundle.symlink_metadata()?.is_dir() {
                continue;
            }
            let report: Value = match read(&bundle.join("build.json")) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                other => other?,
            };
            let preparation = prepared.as_deref() == Some(key);
            let cluster = if preparation {
                &job.build_cluster
            } else {
                &job.cluster
            }
            .as_deref()
            .or_else(|| report["allocation"]["SLURM_CLUSTER_NAME"].as_str());
            if let Some(rows) = &mut rows {
                rows.serialize_element(
                    &json!({"schema_version":1, "job":job.id,"cluster":cluster,
                    "build_key":key,"preparation":preparation,"build":report}),
                )?;
            } else {
                let role = if preparation { "preparation" } else { "task" };
                let cpu = report["cpu"].as_str().unwrap_or("unknown CPU");
                println!(
                    "{} {} {role} {}  {cpu}{}",
                    job.id,
                    &key[..12],
                    work_summary(&report["work"]),
                    cluster_label(cluster)
                );
            }
        }
    }
    if let Some(rows) = rows {
        rows.end()?;
        writeln!(out)?;
        out.flush()?;
    }
    Ok(())
}

// Earlier attempts store absolute paths from the original checkout.
fn relocate_attempts(dir: &Path, task: &mut Task) {
    for attempt in &mut task.previous_attempts {
        for key in ["log", "work"] {
            if let Some(name) = attempt[key].as_str().and_then(|s| Path::new(s).file_name()) {
                attempt[key] = json!(dir.join(name));
            }
        }
    }
}

fn list(
    root: &Path,
    id: Option<&str>,
    json: bool,
    jobs: &[(PathBuf, Job, Option<u32>)],
) -> io::Result<()> {
    let live = accounting::query(jobs);
    let offline = Default::default();
    let mut out = io::BufWriter::new(io::stdout());
    if json {
        write!(out, "[")?;
    }
    let mut build = BuildReport::default();
    for (n, (dir, job, index)) in jobs.iter().enumerate() {
        let mut accounting = Accounting::new(dir, if job.restored { &offline } else { &live });
        let failures = if job.submission_logs {
            attempts::Failures::read(dir)?
        } else {
            Default::default()
        };
        let mut preparation = None;
        if let Some(id) = job.build_job_id {
            let base = dir.join("prepare");
            let mut task = Task::load(&base)?;
            if job.restored {
                relocate_attempts(dir, &mut task);
            }
            failures.apply(&base, &id.to_string(), &mut task);
            accounting.apply(
                &base,
                &mut task,
                &id.to_string(),
                job.build_cluster.as_deref(),
                None,
            )?;
            if json {
                preparation = Some(format!(
                    r#"{{"id":{id},"execution":{},"log":{},"build":{}}}"#,
                    json!(task),
                    json!(job.slurm_log(root, dir, &id.to_string(), &task)),
                    build.load(dir, &base, &task)?
                ));
            } else {
                println!(
                    "{id} slurm build {} for {}{}",
                    task.state,
                    job.id,
                    cluster_label(job.build_cluster.as_deref())
                );
            }
        }
        let stopped = job.backend == "local"
            && match local::active(dir) {
                Ok(active) => !active,
                // Older versions published job.json before creating worker.log.
                Err(e) if e.kind() == io::ErrorKind::NotFound => true,
                Err(e) => return Err(e),
            };
        if json {
            if n > 0 {
                write!(out, ",")?;
            }
            write!(
                out,
                r#"{{"schema_version":1,"submission":{},"directory":{},"preparation":{},"tasks":["#,
                json!(job),
                json!(dir),
                preparation.as_deref().unwrap_or("null")
            )?;
        }
        let mut packed = Records::default();
        let indices = if id.is_some_and(|id| id != job.id && job.is_preparation(id)) {
            vec![]
        } else {
            tasks(job, *index)?
        };
        for (row, &i) in indices.iter().enumerate() {
            let base = task_path(dir, i);
            let mut task = packed.next(dir, &indices[row..], job.grouped_tasks)?;
            if job.restored {
                relocate_attempts(dir, &mut task);
            }
            if stopped && task.finished.is_none() {
                task.state = "INTERRUPTED".into();
            }
            let task_id = job.task_id(i);
            if job.backend == "slurm" {
                failures.apply(&base, &task_id, &mut task);
                accounting.apply(&base, &mut task, &task_id, job.cluster.as_deref(), i)?;
            }
            let elapsed = task
                .started
                .map_or(0, |s| task.finished.unwrap_or_else(now).saturating_sub(s));
            let elapsed = task
                .usage
                .as_ref()
                .and_then(|u| u["elapsed_seconds"].as_u64())
                .unwrap_or(elapsed);
            if json {
                let log = if job.backend == "local" {
                    base.with_extension("out")
                } else {
                    job.slurm_log(root, dir, &task_id, &task)
                };
                if row > 0 {
                    write!(out, ",")?;
                }
                write!(
                    out,
                    r#"{{"id":{},"execution":{},"elapsed_seconds":{},"work":{},"log":{},"build":{}}}"#,
                    json!(task_id),
                    json!(task),
                    elapsed,
                    json!(task.work(&base)),
                    json!(log),
                    build.load(dir, &base, &task)?
                )?;
            } else {
                let exit = task
                    .exit
                    .map_or_else(|| "-".into(), |code| code.to_string());
                let target = job.target.as_deref().unwrap_or("(auto)");
                let commit = job
                    .git_commit
                    .as_deref()
                    .and_then(|c| c.get(..8))
                    .unwrap_or("-");
                println!(
                    "{task_id} {} {target} {} {elapsed}s exit={exit} git={commit} source={}{}",
                    job.backend,
                    task.state,
                    job.sha256.chars().take(12).collect::<String>(),
                    cluster_label(job.cluster.as_deref())
                );
            }
        }
        accounting.flush();
        if json {
            write!(out, "]}}")?;
        }
    }
    if json {
        writeln!(out, "]")?;
        out.flush()?;
    }
    Ok(())
}
