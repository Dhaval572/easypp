use super::*;
use rustix::process::{Pid, Signal, kill_process_group};
use std::collections::BTreeMap;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

pub(super) fn submit(dir: &Path, args: Vec<OsString>) -> io::Result<()> {
    let log = fs::File::create_new(dir.join("worker.log"))?;
    // The supervisor inherits this open file description through stdout/stderr.
    // The kernel releases its lock even when the supervisor is killed.
    log.lock()?;
    Command::new(dir.join("easypp"))
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .spawn()?;
    Ok(())
}

pub(super) fn active(dir: &Path) -> io::Result<bool> {
    let log = generated::open_generated(&dir.join("worker.log"))?;
    match log.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(fs::TryLockError::WouldBlock) => Ok(true),
        Err(fs::TryLockError::Error(e)) => Err(e),
    }
}

pub(super) fn worker(dir: &Path, job: &Job, args: &[OsString]) -> io::Result<()> {
    rustix::process::setsid()?;
    let array = Array::parse(job.array.as_deref())?;
    let queue = Mutex::new(array.tasks.iter().copied());
    std::thread::scope(|scope| {
        for _ in 0..array.workers {
            scope.spawn(|| {
                loop {
                    let Some(index) = queue.lock().unwrap().next() else {
                        break;
                    };
                    let base = task_path(dir, index);
                    if let Err(e) = run(job, &base, index, args) {
                        use std::io::Write;
                        if let Ok(mut log) = fs::OpenOptions::new()
                            .append(true)
                            .create(true)
                            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                            .open(base.with_extension("out"))
                        {
                            let _ = writeln!(log, "error: {e}");
                        }
                        eprintln!("{}: {e}", base.display());
                        let _ = write(
                            &base.with_extension("json"),
                            &Task {
                                state: "FAILED".into(),
                                finished: Some(now()),
                                ..Task::default()
                            },
                        );
                    }
                }
            });
        }
    });
    if job.array.is_some()
        && let Err(error) = pack(dir, &array.tasks)
    {
        eprintln!("could not compact array records: {error}");
    }
    Ok(())
}

// Only the local supervisor knows that all writers have finished. Publish
// each group before unlinking originals so interrupted cleanup is harmless.
fn pack(dir: &Path, tasks: &[Option<u32>]) -> io::Result<()> {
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
    pub(super) fn state(&mut self, dir: &Path, index: Option<u32>) -> io::Result<Task> {
        if let Some(i) = index
            && let Some(task) = self.0.remove(&i)
        {
            return Ok(task);
        }
        let task = history::state(&task_path(dir, index))?;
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

fn run(job: &Job, base: &Path, index: Option<u32>, args: &[OsString]) -> io::Result<()> {
    let path = base.with_extension("json");
    let cancelled =
        || base.with_extension("cancel").exists() || base.with_file_name("all.cancel").exists();
    let mut task = Task::default();
    if cancelled() {
        task.state = "CANCELLED".into();
    } else {
        task.started = Some(now());
        task.state = "RUNNING".into();
        write(&path, &task)?;
        let log = fs::File::create_new(base.with_extension("out"))?;
        let mut cmd = snapshot::prepare(job, base, args, &mut task)?;
        cmd.process_group(0)
            .stdout(log.try_clone()?)
            .stderr(log)
            .env("EASYPP_JOB_ID", &job.id)
            .env_remove("SLURM_JOB_ID")
            .env_remove("SLURM_ARRAY_TASK_ID");
        if let Some(i) = index {
            cmd.env("SLURM_ARRAY_TASK_ID", i.to_string());
        }
        if cancelled() {
            task.state = "CANCELLED".into();
            task.finished = Some(now());
            return write(&path, &task);
        }
        let mut child = cmd.spawn()?;
        loop {
            if let Some(status) = poll(&child, &mut task)? {
                task.finish(Some(&status));
                break;
            }
            if cancelled() {
                // The leader has not been reaped. Its process group ID cannot have been reused.
                let pid = Pid::from_child(&child);
                match kill_process_group(pid, Signal::KILL) {
                    Ok(()) | Err(rustix::io::Errno::SRCH) => (),
                    Err(e) => return Err(e.into()),
                }
                child.wait()?;
                task.state = "CANCELLED".into();
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    task.finished = Some(now());
    write(&path, &task)
}

pub(super) fn cancel(root: &Path, id: &str) -> io::Result<()> {
    for (dir, job, index) in history::records(root, Some(id))? {
        if job.backend != "local" || !active(&dir)? {
            return Err(io::Error::other("local supervisor is no longer running"));
        }
        let base = task_path(&dir, index);
        if index.is_some() || job.array.is_none() {
            if Records::default().state(&dir, index)?.finished.is_some() {
                return Err(io::Error::other("job has already finished"));
            }
            generated::publish(&base.with_extension("cancel"), "", true)?;
        } else {
            generated::publish(&dir.join("all.cancel"), "", true)?;
        }
    }
    Ok(())
}

// Collect usage for this particular task, including its compiler and program.
// Process-wide RUSAGE_CHILDREN would mix concurrently running array tasks.
fn poll(
    child: &std::process::Child,
    task: &mut Task,
) -> io::Result<Option<std::process::ExitStatus>> {
    let mut status = 0;
    let mut usage = std::mem::MaybeUninit::uninit();
    // SAFETY: this worker owns the only handle that waits on this child.
    // wait4 initializes both outputs only when it returns the child's PID.
    let result = unsafe {
        libc::wait4(
            child.id() as libc::pid_t,
            &mut status,
            libc::WNOHANG,
            usage.as_mut_ptr(),
        )
    };
    if result == 0 {
        return Ok(None);
    }
    if result < 0 {
        let error = io::Error::last_os_error();
        return if error.kind() == io::ErrorKind::Interrupted {
            Ok(None)
        } else {
            Err(error)
        };
    }
    // SAFETY: a positive return from wait4 initialized the rusage structure.
    let usage = unsafe { usage.assume_init() };
    let micros = |t: libc::timeval| (t.tv_sec as i128 * 1_000_000 + t.tv_usec as i128) as u64;
    task.usage = Some(json!({
        "user_cpu_us": micros(usage.ru_utime),
        "system_cpu_us": micros(usage.ru_stime),
        "max_rss_kib": usage.ru_maxrss,
    }));
    Ok(Some(std::process::ExitStatus::from_raw(status)))
}
