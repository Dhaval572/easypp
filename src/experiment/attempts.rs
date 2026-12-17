//! Slurm can start the same batch script again after preemption.
use super::*;

impl Task {
    pub(super) fn work(&self, base: &Path) -> PathBuf {
        if self.restart_count == 0 {
            return base.with_extension("work");
        }
        let name = base.file_name().unwrap().to_string_lossy();
        base.with_file_name(format!("{name}-r{}.work", self.restart_count))
    }
}

pub(super) fn begin(job: &Job, dir: &Path, base: &Path, index: Option<u32>) -> io::Result<Task> {
    let mut task = Task {
        started: Some(now()),
        allocation: Some(allocation()),
        state: "RUNNING".into(),
        restart_count: env::var("SLURM_RESTART_COUNT")
            .unwrap_or_else(|_| "0".into())
            .parse()
            .map_err(io::Error::other)?,
        ..Task::default()
    };
    let path = base.with_extension("json");
    if task.restart_count == 0 {
        generated::publish(&path, &serde_json::to_string(&task)?, false)?;
        return Ok(task);
    }

    // Keep an interrupted worker's last published state. Never reuse its
    // partially written outputs or attribute cached usage to the new run.
    let mut previous = history::state(base)?;
    if previous.started.is_some() {
        if previous.restart_count >= task.restart_count {
            return Err(io::Error::other("duplicate or stale Slurm restart"));
        }
        let (id, cluster) = if base.ends_with("prepare") {
            (
                job.build_job_id
                    .ok_or_else(|| io::Error::other("missing preparation ID"))?
                    .to_string(),
                job.build_cluster.as_deref(),
            )
        } else {
            (history::task_id(job, index), job.cluster.as_deref())
        };
        accounting::Accounting::new(dir, &Default::default()).apply(
            base,
            &mut previous,
            &id,
            cluster,
            index,
        )?;
        if previous.state == "RUNNING" {
            previous.state = "INTERRUPTED".into();
        }
        task.previous_attempts = std::mem::take(&mut previous.previous_attempts);
        task.previous_attempts.push(json!({
            "execution":previous,
            "work":previous.work(base),
            "log":job.slurm_log(dir.parent().unwrap().parent().unwrap(), dir, &id, &previous),
        }));
    }
    write(&path, &task)?;
    Ok(task)
}
