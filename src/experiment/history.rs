use super::*;
use std::io::Write;

pub(super) fn records(
    root: &Path,
    filter: Option<&str>,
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
            let job: Job = match read(&dir.join("job.json")) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                other => other?,
            };
            let index = match filter {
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
            if index.is_some() && !Array::parse(job.array.as_deref())?.tasks.contains(&index) {
                continue;
            }
            jobs.push((dir, job, index));
        }
    }
    if jobs.is_empty() && filter.is_some() {
        return Err(io::Error::other(
            "unknown job or array task in this project",
        ));
    }
    jobs.sort_by_key(|(_, job, _)| job.submitted);
    Ok(jobs)
}

pub(super) fn tasks(job: &Job, index: Option<u32>) -> io::Result<Vec<Option<u32>>> {
    if index.is_some() {
        Ok(vec![index])
    } else {
        Ok(Array::parse(job.array.as_deref())?.tasks)
    }
}

pub(super) fn state(base: &Path) -> io::Result<Task> {
    match read(&base.with_extension("json")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Task {
            state: "PENDING".into(),
            ..Task::default()
        }),
        other => other,
    }
}

pub fn status(id: Option<&str>, json: bool) -> Result<ExitCode, String> {
    let local = id.is_some_and(|s| s.starts_with(LOCAL));
    if !json && !local && id.is_some() && process::in_path("squeue") {
        slurm::status(id)?;
        return Ok(ExitCode::SUCCESS);
    }
    let root = project();
    if let Ok(root) = root {
        let listed = list(&root, id, json).map_err(|e| e.to_string())?;
        if listed || json || !process::in_path("squeue") {
            return Ok(ExitCode::SUCCESS);
        }
    } else if json || local {
        return Err(root.unwrap_err());
    }
    slurm::status(id)?;
    Ok(ExitCode::SUCCESS)
}

fn apply_accounting(base: &Path, task: &mut Task, record: Option<&Value>) -> io::Result<()> {
    let path = base.with_extension("slurm.json");
    if let Some(record) = record {
        if record["state"].as_str().is_some_and(|s| {
            matches!(
                s,
                "COMPLETED" | "FAILED" | "CANCELLED" | "TIMEOUT" | "OUT_OF_MEMORY" | "NODE_FAIL"
            )
        }) && !path.exists()
        {
            let _ = write(&path, record);
        }
        task.usage = Some(record.clone());
    } else if path.exists() {
        task.usage = Some(read(&path)?);
    }
    if let Some(usage) = &task.usage
        && let Some(s) = usage["state"].as_str()
    {
        task.state = s.to_owned();
    }

    Ok(())
}

// A compatible array can have 100,000 tasks and only one build report.
// Keep the last serialized report, even when streaming an entire project.
#[derive(Default)]
struct BuildReport {
    path: PathBuf,
    json: String,
}

impl BuildReport {
    fn load(&mut self, path: PathBuf) -> io::Result<&str> {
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

fn list(root: &Path, id: Option<&str>, json: bool) -> io::Result<bool> {
    let jobs = records(root, id)?;
    let ids = jobs
        .iter()
        .filter(|(_, job, _)| job.backend == "slurm")
        .flat_map(|(_, job, _)| {
            std::iter::once(job.id.clone()).chain(job.build_job_id.map(|n| n.to_string()))
        })
        .filter(|id| id.bytes().all(|c| c.is_ascii_digit()))
        .collect::<Vec<_>>();
    let accounting = slurm::accounting(&ids);
    let mut out = io::BufWriter::new(io::stdout());
    if json {
        write!(out, "[")?;
    }
    let mut build = BuildReport::default();
    for (n, (dir, job, index)) in jobs.iter().enumerate() {
        let mut preparation = None;
        if let Some(build) = job.build_job_id {
            let base = dir.join("prepare");
            let mut task = state(&base)?;
            apply_accounting(&base, &mut task, accounting.get(&build.to_string()))?;
            if !json {
                println!("{build} slurm build {} for {}", task.state, job.id);
            }
            preparation = Some(
                json!({"id":build,"execution":task,"log":root.join(format!("slurm-{build}.out"))}),
            );
        }
        let stopped = job.backend == "local" && !local::active(dir)?;
        if json {
            if n > 0 {
                write!(out, ",")?;
            }
            write!(
                out,
                r#"{{"schema_version":1,"submission":{},"directory":{},"preparation":{},"tasks":["#,
                json!(job),
                json!(dir),
                json!(preparation)
            )?;
        }
        let mut local_records = local::Records::default();
        for (row, i) in tasks(job, *index)?.into_iter().enumerate() {
            let base = task_path(dir, i);
            let mut task = if job.backend == "local" {
                local_records.state(dir, i)?
            } else {
                state(&base)?
            };
            if stopped && task.finished.is_none() {
                task.state = "INTERRUPTED".into();
            }
            let suffix = i.map(|n| format!("_{n}")).unwrap_or_default();
            let task_id = format!("{}{suffix}", job.id);
            if job.backend == "slurm" {
                apply_accounting(&base, &mut task, accounting.get(&task_id))?;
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
                let report = match &task.build_key {
                    Some(key) if key.len() == 64 && key.bytes().all(|c| c.is_ascii_hexdigit()) => {
                        dir.join("launches").join(key).join("build.json")
                    }
                    _ => base.with_extension("build.json"),
                };
                let log = if job.backend == "local" {
                    base.with_extension("out")
                } else {
                    root.join(format!("slurm-{task_id}.out"))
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
                    json!(base.with_extension("work")),
                    json!(log),
                    build.load(report)?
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
                    "{task_id} {} {target} {} {elapsed}s exit={exit} git={commit} source={}",
                    job.backend,
                    task.state,
                    job.sha256.chars().take(12).collect::<String>()
                );
            }
        }
        if json {
            write!(out, "]}}")?;
        }
    }
    if json {
        writeln!(out, "]")?;
        out.flush()?;
    }
    Ok(!jobs.is_empty())
}
