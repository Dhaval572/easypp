use super::*;
use std::collections::BTreeMap;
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

pub fn status(id: Option<&str>, json: bool, builds: bool) -> Result<ExitCode, String> {
    if builds {
        list_builds(&project()?, id, json).map_err(|e| e.to_string())?;
        return Ok(ExitCode::SUCCESS);
    }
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

fn terminal(record: &Value) -> bool {
    matches!(
        record["state"].as_str(),
        Some("COMPLETED" | "FAILED" | "CANCELLED" | "TIMEOUT" | "OUT_OF_MEMORY" | "NODE_FAIL")
    )
}

fn task_id(job: &Job, index: Option<u32>) -> String {
    index.map_or_else(|| job.id.clone(), |i| format!("{}_{i}", job.id))
}

// Only status writes accounting. Merge partial sacct responses under a short
// lock so concurrent queries for different indices preserve each other.
fn accounting_group(
    dir: &Path,
    job: &str,
    group: u32,
    indices: &[Option<u32>],
    live: &BTreeMap<String, Value>,
) -> io::Result<BTreeMap<String, Value>> {
    let path = dir.join(format!("accounting-{group}.json"));
    let updates = indices
        .iter()
        .flatten()
        .take_while(|&&i| Array::group(i) == group)
        .filter_map(|i| live.get_key_value(&format!("{job}_{i}")))
        .filter(|(_, record)| terminal(record))
        .collect::<Vec<_>>();
    let lock = fs::File::from(generated::open_directory(dir, false)?);
    let writable = !updates.is_empty() && lock.lock().is_ok();
    let mut saved: BTreeMap<String, Value> = match read(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
        other => other?,
    };
    let mut changed = false;
    for (id, value) in updates {
        if saved.get(id) != Some(value) {
            saved.insert(id.clone(), value.clone());
            changed = true;
        }
    }
    if changed
        && (!writable
            || generated::publish_bytes(&path, &serde_json::to_vec(&saved)?, true).is_err())
    {
        easypp_core::ui::warn(&format!(
            "could not save Slurm accounting in {}",
            path.display()
        ));
    }
    Ok(saved)
}

fn apply_accounting(
    base: &Path,
    task: &mut Task,
    record: Option<&Value>,
    grouped: bool,
) -> io::Result<()> {
    let path = base.with_extension("slurm.json");
    if let Some(record) = record {
        if !grouped && terminal(record) && !path.exists() {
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

fn task_state(
    dir: &Path,
    job: &Job,
    index: Option<u32>,
    packed: &mut local::Records,
) -> io::Result<Task> {
    if job.backend == "local" {
        packed.state(dir, index)
    } else {
        state(&task_path(dir, index))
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
            let task = task_state(&dir, &job, index, &mut local::Records::default())?;
            let Some(key) = task.build_key else { continue };
            Some(key)
        } else {
            None
        };
        let prepared = if job.build_job_id.is_some() {
            state(&dir.join("prepare"))?.build_key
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
            if let Some(rows) = &mut rows {
                rows.serialize_element(&json!({"schema_version":1, "job":job.id,
                    "build_key":key,"preparation":preparation,"build":report}))?;
            } else {
                let role = if preparation { "preparation" } else { "task" };
                let cpu = report["cpu"].as_str().unwrap_or("unknown CPU");
                println!(
                    "{} {} {role} {}  {cpu}",
                    job.id,
                    &key[..12],
                    work_summary(&report["work"])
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

fn list(root: &Path, id: Option<&str>, json: bool) -> io::Result<bool> {
    let jobs = records(root, id)?;
    let ids = jobs
        .iter()
        .filter(|(_, job, _)| job.backend == "slurm" && job.id.bytes().all(|c| c.is_ascii_digit()))
        .flat_map(|(_, job, index)| {
            std::iter::once(task_id(job, *index)).chain(job.build_job_id.map(|n| n.to_string()))
        })
        .collect::<Vec<_>>();
    let accounting = slurm::accounting(&ids);
    let mut out = io::BufWriter::new(io::stdout());
    if json {
        write!(out, "[")?;
    }
    let mut build = BuildReport::default();
    for (n, (dir, job, index)) in jobs.iter().enumerate() {
        let mut preparation = None;
        if let Some(id) = job.build_job_id {
            let base = dir.join("prepare");
            let mut task = state(&base)?;
            apply_accounting(&base, &mut task, accounting.get(&id.to_string()), false)?;
            if json {
                preparation = Some(format!(
                    r#"{{"id":{id},"execution":{},"log":{},"build":{}}}"#,
                    json!(task),
                    json!(root.join(format!("slurm-{id}.out"))),
                    build.load(dir, &base, &task)?
                ));
            } else {
                println!("{id} slurm build {} for {}", task.state, job.id);
            }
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
                preparation.as_deref().unwrap_or("null")
            )?;
        }
        let mut local_records = local::Records::default();
        let indices = tasks(job, *index)?;
        let mut saved = BTreeMap::new();
        for (row, &i) in indices.iter().enumerate() {
            let base = task_path(dir, i);
            let mut task = task_state(dir, job, i, &mut local_records)?;
            if stopped && task.finished.is_none() {
                task.state = "INTERRUPTED".into();
            }
            let task_id = task_id(job, i);
            if job.backend == "slurm" {
                if let Some(group) = i.map(Array::group)
                    && (row == 0 || indices[row - 1].map(Array::group) != Some(group))
                {
                    saved = accounting_group(dir, &job.id, group, &indices[row..], &accounting)?;
                }
                let record = accounting.get(&task_id).or_else(|| saved.get(&task_id));
                apply_accounting(&base, &mut task, record, i.is_some())?;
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
