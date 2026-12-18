//! Match live Slurm data to recorded jobs and cache completed steps for offline use.
use super::*;
use std::collections::BTreeMap;

fn terminal(record: &Value) -> bool {
    matches!(
        record["state"].as_str(),
        Some("COMPLETED" | "FAILED" | "CANCELLED" | "TIMEOUT" | "OUT_OF_MEMORY" | "NODE_FAIL")
    )
}

type Records = BTreeMap<String, Value>;

pub(super) fn query(jobs: &[(PathBuf, Job, Option<u32>)]) -> BTreeMap<String, Records> {
    let mut ids = Vec::new();
    let mut owners = BTreeMap::<String, Vec<Option<&str>>>::new();
    let mut request = |id: String, cluster| {
        let parent = id.split('_').next().unwrap();
        let sites = owners.entry(parent.to_owned()).or_default();
        if sites.is_empty() {
            ids.push(id);
        }
        sites.push(cluster);
    };
    for (_, job, index) in jobs {
        if job.backend != "slurm" || job.restored {
            continue;
        }
        if job.id.bytes().all(|c| c.is_ascii_digit()) {
            request(job.task_id(*index), job.cluster.as_deref());
        }
        if let Some(build) = job.build_job_id {
            request(build.to_string(), job.build_cluster.as_deref());
        }
    }

    // A scheduler can recycle a job number. A single sacct row cannot
    // identify which submission it describes when both used the same site.
    let mut live = slurm::accounting(&ids);
    owners.retain(|_, sites| sites.len() > 1);
    if !owners.is_empty() {
        for (cluster, records) in &mut live {
            records.retain(|id, _| {
                owners
                    .get(id.split('_').next().unwrap())
                    .is_none_or(|sites| {
                        !sites.contains(&None)
                            && sites.iter().flatten().filter(|&&s| s == cluster).count() == 1
                    })
            });
        }
    }
    live
}

fn saved_group(path: &Path) -> io::Result<Records> {
    match read(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Records::new()),
        other => other,
    }
}

// Merge partial sacct responses under a short lock. Never hold the lock
// while streaming task output to a potentially slow consumer.
fn save_group(dir: &Path, path: &Path, updates: Records) -> io::Result<()> {
    let lock = fs::File::from(generated::open_directory(dir, false)?);
    lock.lock()?;
    let mut saved = saved_group(path)?;
    saved.extend(updates);
    generated::publish_bytes(path, &serde_json::to_vec(&saved)?, true)
}

pub(super) fn cluster_of(task: &Task) -> Option<&str> {
    task.allocation.as_ref()?["SLURM_CLUSTER_NAME"].as_str()
}

fn accounting_record<'a>(
    live: &'a BTreeMap<String, Records>,
    id: &str,
    cluster: Option<&str>,
) -> Option<&'a Value> {
    if let Some(name) = cluster {
        return live.get(name)?.get(id);
    }
    // Old submissions may have no cluster identity. Never guess between
    // schedulers that returned the same numeric job ID.
    let mut matches = live.values().filter_map(|records| records.get(id));
    let record = matches.next()?;
    matches.next().is_none().then_some(record)
}

pub(super) struct Accounting<'a> {
    dir: &'a Path,
    live: &'a BTreeMap<String, Records>,
    group: Option<u32>,
    saved: Records,
    updates: Records,
}

impl<'a> Accounting<'a> {
    pub(super) fn new(dir: &'a Path, live: &'a BTreeMap<String, Records>) -> Self {
        Self {
            dir,
            live,
            group: None,
            saved: Records::new(),
            updates: Records::new(),
        }
    }

    fn path(&self, group: u32) -> PathBuf {
        self.dir.join(format!("accounting-{group}.json"))
    }

    pub(super) fn flush(&mut self) {
        if let Some(group) = self.group
            && !self.updates.is_empty()
        {
            let path = self.path(group);
            if let Err(e) = save_group(self.dir, &path, std::mem::take(&mut self.updates)) {
                easypp_core::ui::warn(&format!(
                    "could not save Slurm accounting in {}: {e}",
                    path.display()
                ));
            }
        }
    }

    pub(super) fn apply(
        &mut self,
        base: &Path,
        task: &mut Task,
        id: &str,
        cluster: Option<&str>,
        index: Option<u32>,
    ) -> io::Result<()> {
        if let Some(group) = index.map(Array::group)
            && self.group != Some(group)
        {
            self.flush();
            self.saved = saved_group(&self.path(group))?;
            self.group = Some(group);
        }

        let path = base.with_extension("slurm.json");
        let mut cached = self.saved.remove(id);
        // Existing arrays without a recorded cluster can have per-task files.
        if cached.is_none() && (index.is_none() || cluster.is_none()) && path.exists() {
            cached = Some(read(&path)?);
        }
        let cluster = cluster.or_else(|| cluster_of(task));
        let same_attempt = |value: &Value| {
            value["restart_count"].as_u64().unwrap_or(0) == u64::from(task.restart_count)
        };
        let cached = cached.filter(|value| {
            same_attempt(value)
                && cluster.is_none_or(|c| value["cluster"].as_str().is_none_or(|v| v == c))
        });
        let name = cluster.or_else(|| cached.as_ref()?.get("cluster")?.as_str());
        if let Some(record) = accounting_record(self.live, id, name).filter(|v| same_attempt(v)) {
            if terminal(record) && cached.as_ref() != Some(record) {
                if index.is_some() {
                    self.updates.insert(id.to_owned(), record.clone());
                } else if let Err(e) = write(&path, record) {
                    easypp_core::ui::warn(&format!(
                        "could not save Slurm accounting in {}: {e}",
                        path.display()
                    ));
                }
            }
            task.usage = Some(record.clone());
        } else if cached.is_some() {
            task.usage = cached;
        }
        if let Some(usage) = &task.usage
            && let Some(s) = usage["state"].as_str()
        {
            task.state = s.to_owned();
        }
        Ok(())
    }
}
