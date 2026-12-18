//! Slurm can start the same batch script again after preemption.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

// The batch shell only creates these markers when it fails before exec.
// Check once per submission rather than making a filesystem call per task.
#[derive(Default)]
pub(super) struct Failures(BTreeMap<String, BTreeSet<u32>>);

impl Failures {
    pub(super) fn read(dir: &Path) -> io::Result<Self> {
        let path = dir.join("failed-starts");
        let mut failures = Self::default();
        if path.try_exists()? && generated::directory_exists(&path)? {
            for entry in fs::read_dir(path)? {
                let name = entry?.file_name();
                if let Some((id, n)) = name.to_str().and_then(|s| s.split_once("-r"))
                    && let Ok(count) = n.parse()
                {
                    failures.0.entry(id.to_owned()).or_default().insert(count);
                }
            }
        }
        Ok(failures)
    }

    pub(super) fn apply(&self, base: &Path, id: &str, task: &mut Task) {
        let Some(counts) = self.0.get(id) else { return };
        for &n in counts {
            if n > task.restart_count || task.state == "PENDING" {
                let previous = std::mem::take(task);
                task.restart_count = n;
                task.state = "FAILED".into();
                task.remember(base, id, previous);
            }
        }
    }
}

impl Task {
    pub(super) fn log(&self, dir: &Path, id: &str) -> PathBuf {
        match self.restart_count {
            0 => slurm::log_path(dir, id),
            n => slurm::log_path(dir, &format!("{id}-r{n}")),
        }
    }

    fn remember(&mut self, base: &Path, id: &str, mut previous: Task) {
        if previous.state == "PENDING" {
            return;
        }
        if previous.state == "RUNNING" {
            previous.state = "INTERRUPTED".into();
        }
        self.previous_attempts = std::mem::take(&mut previous.previous_attempts);
        self.previous_attempts.push(json!({
            "execution":previous,
            "work":previous.work(base),
            "log":previous.log(base.parent().unwrap(),id),
        }));
    }

    pub(super) fn work(&self, base: &Path) -> PathBuf {
        if self.restart_count == 0 {
            return base.with_extension("work");
        }
        let name = base.file_name().unwrap().to_string_lossy();
        base.with_file_name(format!("{name}-r{}.work", self.restart_count))
    }
}

pub(super) fn begin(job: &Job, dir: &Path, base: &Path, index: Option<u32>) -> io::Result<Task> {
    let task = Task {
        started: Some(now()),
        allocation: Some(allocation()),
        state: "RUNNING".into(),
        restart_count: env::var("SLURM_RESTART_COUNT")
            .unwrap_or_else(|_| "0".into())
            .parse()
            .map_err(io::Error::other)?,
        ..Task::default()
    };
    records::update(base, index, task.restart_count, |previous| {
        if task.restart_count == 0 {
            if previous.state != "PENDING" {
                return Err(io::Error::other("duplicate or stale Slurm attempt"));
            }
            return Ok(task);
        }
        restart(job, dir, base, index, task, previous)
    })
}

fn restart(
    job: &Job,
    dir: &Path,
    base: &Path,
    index: Option<u32>,
    mut task: Task,
    mut previous: Task,
) -> io::Result<Task> {
    let (id, cluster) = if base.ends_with("prepare") {
        (
            job.build_job_id
                .ok_or_else(|| io::Error::other("missing preparation ID"))?
                .to_string(),
            job.build_cluster.as_deref(),
        )
    } else {
        (job.task_id(index), job.cluster.as_deref())
    };
    if previous.started.is_some() {
        accounting::Accounting::new(dir, &Default::default()).apply(
            base,
            &mut previous,
            &id,
            cluster,
            index,
        )?;
    }
    Failures::read(dir)?.apply(base, &id, &mut previous);
    if previous.restart_count >= task.restart_count {
        return Err(io::Error::other("duplicate or stale Slurm restart"));
    }
    task.remember(base, &id, previous);
    Ok(task)
}
