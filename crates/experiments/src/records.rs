//! Bounded storage for completed array task records.
use super::*;
use rustix::fs::{AtFlags, unlinkat};
use std::collections::BTreeMap;
use std::os::fd::AsFd;

type Group = BTreeMap<u32, Task>;

fn group_path(dir: &Path, index: u32) -> PathBuf {
    dir.join(format!("tasks-{}.json", Array::group(index)))
}

fn saved(path: &Path) -> io::Result<Option<Group>> {
    match read(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        other => other.map(Some),
    }
}

// Publish the complete group before unlinking individual files. Readers
// prefer the published group even if cleanup was interrupted.
fn publish(dir: &impl AsFd, path: &Path, records: &Group) -> io::Result<()> {
    // Keep publication and cleanup relative to the same verified directory.
    generated::publish_at(
        dir,
        path.file_name().unwrap(),
        &serde_json::to_vec(records)?,
        false,
    )?;
    for &i in records.keys() {
        unlinkat(dir, format!("{i}.json"), AtFlags::empty())?;
    }
    Ok(())
}

fn collect(dir: &Path, indices: &[Option<u32>]) -> io::Result<Group> {
    indices
        .iter()
        .flatten()
        .map(|&i| {
            let task = Task::load(&task_path(dir, Some(i)))?;
            Ok((i, task))
        })
        .collect()
}

// The local supervisor runs this after all workers have joined.
pub(super) fn pack(dir: &Path, tasks: &[Option<u32>]) -> io::Result<()> {
    let fd = generated::open_directory(dir, false)?;
    for group in tasks.chunk_by(|a, b| a.map(Array::group) == b.map(Array::group)) {
        if group.len() < 2 {
            continue;
        }
        let records = collect(dir, group)?;
        if records.values().any(|t| t.finished.is_none()) {
            return Err(io::Error::other("unfinished array task"));
        }
        publish(&fd, &group_path(dir, group[0].unwrap()), &records)?;
    }
    Ok(())
}

// Slurm tasks finish independently. Serialize the transition with requeues,
// and release the lock before writing a single byte to the status consumer.
fn compact(dir: &Path, path: &Path, indices: &[Option<u32>]) -> io::Result<Option<Group>> {
    let fd = generated::open_directory(dir, false)?;
    let lock = generated::FileLock::for_directory(fd.try_clone()?.into())?;
    if lock.try_lock().is_err() {
        return Ok(None);
    }
    if let Some(group) = saved(path)? {
        return Ok(Some(group));
    }
    let records = collect(dir, indices)?;
    if records.values().all(|t| t.finished.is_some())
        && let Err(e) = publish(&fd, path, &records)
    {
        easypp_core::ui::warn(&format!("could not compact {}: {e}", path.display()));
    }
    Ok(Some(records))
}

// Keep only the current group in memory while streaming a full array.
#[derive(Default)]
pub(super) struct Records {
    group: Option<u32>,
    tasks: Option<Group>,
}

impl Records {
    pub(super) fn load(base: &Path, index: Option<u32>) -> io::Result<Task> {
        match index {
            Some(_) => Self::default().next(base.parent().unwrap(), &[index], false),
            None => Task::load(base),
        }
    }

    pub(super) fn next(
        &mut self,
        dir: &Path,
        rest: &[Option<u32>],
        allow_pack: bool,
    ) -> io::Result<Task> {
        let Some(i) = rest[0] else {
            return Task::load(&task_path(dir, None));
        };
        let group = Array::group(i);
        if self.group != Some(group) {
            self.group = Some(group);
            let path = group_path(dir, i);
            let mut records = saved(&path)?;
            if records.is_none() && allow_pack {
                let count = rest
                    .iter()
                    .take_while(|n| n.map(Array::group) == Some(group))
                    .count();
                if count > 1 {
                    records = compact(dir, &path, &rest[..count])?;
                }
            }
            self.tasks = records;
        }
        if let Some(records) = &mut self.tasks {
            return take(records, i);
        }
        let task = Task::load(&task_path(dir, Some(i)))?;
        // Compaction can publish the group and remove the loose file between opens.
        if task.state == "PENDING"
            && let Some(group) = saved(&group_path(dir, i))?
        {
            return take(self.tasks.insert(group), i);
        }
        Ok(task)
    }
}

fn take(tasks: &mut Group, index: u32) -> io::Result<Task> {
    tasks
        .remove(&index)
        .ok_or_else(|| io::Error::other(format!("missing array task {index} in packed records")))
}

// First attempts write independent files in parallel. Requeues must exclude
// both those writes and compaction from reading the old state through commit.
pub(super) fn update(
    base: &Path,
    index: Option<u32>,
    restart: u32,
    change: impl FnOnce(Task) -> io::Result<Task>,
) -> io::Result<Task> {
    let dir = base.parent().unwrap();
    let lock = generated::FileLock::directory(dir)?;
    if restart == 0 {
        lock.lock_shared()?;
    } else {
        lock.lock()?;
    }
    if let Some(i) = index {
        let packed = group_path(dir, i);
        if let Some(mut group) = saved(&packed)? {
            if restart == 0 {
                return Err(io::Error::other("duplicate or stale Slurm attempt"));
            }
            let task = change(take(&mut group, i)?)?;
            group.insert(i, task.clone());
            generated::publish_bytes(&packed, &serde_json::to_vec(&group)?, true)?;
            return Ok(task);
        }
    }
    let previous = Task::load(base)?;
    let replace = previous.state != "PENDING";
    let task = change(previous)?;
    generated::publish(
        &base.with_extension("json"),
        &serde_json::to_string(&task)?,
        replace,
    )?;
    Ok(task)
}

pub(super) fn save(base: &Path, index: Option<u32>, task: &Task) -> io::Result<()> {
    update(base, index, task.restart_count, |current| {
        if current.restart_count != task.restart_count || current.finished.is_some() {
            return Err(io::Error::other("stale Slurm attempt"));
        }
        Ok(task.clone())
    })?;
    Ok(())
}

#[test]
#[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
fn late_workers_cannot_overwrite_a_requeued_task() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    for (name, index) in [("main", None), ("prepare", None), ("1", Some(1))] {
        let base = dir.join(name);
        let current = Task {
            restart_count: 2,
            state: "COMPLETED".into(),
            finished: Some(5),
            ..Task::default()
        };
        write(&base.with_extension("json"), &current).unwrap();
        for restart_count in [0, 1] {
            let stale = Task {
                restart_count,
                state: "FAILED".into(),
                ..Task::default()
            };
            assert!(save(&base, index, &stale).is_err(), "{name}");
            assert_eq!(Records::load(&base, index).unwrap().restart_count, 2);
        }
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
fn concurrent_restarts_preserve_other_indices() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let indices = [Some(0), Some(2), Some(5), Some(99)];
    for i in indices.into_iter().flatten() {
        fs::write(
            dir.join(format!("{i}.json")),
            r#"{"state":"COMPLETED","finished":1,"future":42}"#,
        )
        .unwrap();
    }
    let path = group_path(dir, 0);
    let lock = generated::FileLock::directory(dir).unwrap();
    lock.lock().unwrap();
    assert!(compact(dir, &path, &indices).unwrap().is_none());
    assert!(!path.exists());
    drop(lock);
    compact(dir, &path, &indices).unwrap().unwrap();
    std::thread::scope(|scope| {
        for i in [0, 2, 5] {
            scope.spawn(move || {
                let base = task_path(dir, Some(i));
                let mut task = update(&base, Some(i), 2, |mut previous| {
                    previous.restart_count = 2;
                    previous.finished = None;
                    Ok(previous)
                })
                .unwrap();
                task.finished = Some(3);
                save(&base, Some(i), &task).unwrap();
                task.restart_count = 1;
                assert!(save(&base, Some(i), &task).is_err());
            });
        }
    });
    let group = saved(&path).unwrap().unwrap();
    assert_eq!(group.len(), 4);
    for (index, task) in group {
        assert_eq!(task.restart_count, if index == 99 { 0 } else { 2 });
        assert_eq!(task.extra["future"], 42);
    }
}
