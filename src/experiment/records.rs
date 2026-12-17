//! Bounded storage for completed array task records.
use super::*;
use std::collections::BTreeMap;

// Only the local supervisor knows that all writers have finished. Publish
// each group before unlinking originals so interrupted cleanup is harmless.
pub(super) fn pack(dir: &Path, tasks: &[Option<u32>]) -> io::Result<()> {
    for group in tasks.chunk_by(|a, b| a.map(Array::group) == b.map(Array::group)) {
        if group.len() < 2 {
            continue;
        }
        let mut records = BTreeMap::new();
        for &i in group.iter().flatten() {
            let task: Task = read(&task_path(dir, Some(i)).with_extension("json"))?;
            if task.finished.is_none() {
                return Err(io::Error::other("unfinished array task"));
            }
            records.insert(i, task);
        }
        let path = group_path(dir, group[0].unwrap());
        generated::publish_bytes(&path, &serde_json::to_vec(&records)?, false)?;
        for &index in group {
            generated::remove_file(&task_path(dir, index).with_extension("json"))?;
        }
    }
    Ok(())
}

fn group_path(dir: &Path, index: u32) -> PathBuf {
    dir.join(format!("tasks-{}.json", Array::group(index)))
}

// Tasks are listed in index order. Keep at most one group in memory.
#[derive(Default)]
pub(super) struct Records(BTreeMap<u32, Task>);

impl Records {
    pub(super) fn load(base: &Path, index: Option<u32>) -> io::Result<Task> {
        match index {
            Some(_) => Self::default().state(base.parent().unwrap(), index),
            None => Task::load(base),
        }
    }

    pub(super) fn state(&mut self, dir: &Path, index: Option<u32>) -> io::Result<Task> {
        if let Some(i) = index
            && let Some(task) = self.0.remove(&i)
        {
            return Ok(task);
        }
        let task = Task::load(&task_path(dir, index))?;
        if let Some(i) = index
            && task.state == "PENDING"
        {
            match read(&group_path(dir, i)) {
                Ok(records) => {
                    self.0 = records;
                    return Ok(self.0.remove(&i).unwrap_or(task));
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(e),
            }
        }
        Ok(task)
    }
}
