use super::*;
use rustix::process::{Pid, Signal, kill_process_group};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

pub(super) fn submit(
    root: &Path,
    cwd: PathBuf,
    array: Option<String>,
    mut args: Vec<OsString>,
) -> io::Result<String> {
    Array::parse(array.as_deref())?;
    let history = root.join(HISTORY);
    generated::ensure_directory(&history)?;
    generated::publish(&history.join(".gitignore"), "*\n", true)?;
    let dir = tempfile::Builder::new()
        .prefix(LOCAL)
        .rand_bytes(12)
        .tempdir_in(history)?;
    let id = dir
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let job = Job {
        id: id.clone(),
        submitted: now(),
        cwd,
        array,
    };
    write(&dir.path().join("job.json"), &job)?;
    args.splice(1..1, ["--backend".into(), "local".into()]);
    let log = fs::File::create(dir.path().join("worker.log"))?;
    Command::new(env::current_exe()?)
        .arg(WORKER)
        .args(args)
        .current_dir(&dir)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .spawn()?;
    let _ = dir.keep();
    Ok(id)
}

pub(super) fn worker(dir: &Path, args: &[OsString]) -> io::Result<()> {
    rustix::process::setsid()?;
    let job: Job = read(&dir.join("job.json"))?;
    let array = Array::parse(job.array.as_deref())?;
    let queue = Mutex::new(array.tasks.into_iter());
    std::thread::scope(|scope| {
        for _ in 0..array.workers {
            scope.spawn(|| {
                loop {
                    let Some(index) = queue.lock().unwrap().next() else {
                        break;
                    };
                    let base = task_path(dir, index);
                    if let Err(e) = run(&job, &base, index, args) {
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
    Ok(())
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
        let log = fs::File::create(base.with_extension("out"))?;
        let mut cmd = Command::new(env::current_exe()?);
        cmd.args(args)
            .current_dir(&job.cwd)
            .process_group(0)
            .stdout(log.try_clone()?)
            .stderr(log)
            .env("EASYPP_JOB_ID", &job.id)
            .env_remove("SLURM_JOB_ID")
            .env_remove("SLURM_ARRAY_TASK_ID");
        if let Some(i) = index {
            cmd.env("SLURM_ARRAY_TASK_ID", i.to_string());
        }
        let mut child = cmd.spawn()?;
        loop {
            if let Some(status) = child.try_wait()? {
                task.exit = status.code();
                task.state = if status.success() {
                    "COMPLETED"
                } else {
                    "FAILED"
                }
                .into();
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

fn state(base: &Path) -> io::Result<Task> {
    match read(&base.with_extension("json")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Task {
            state: "PENDING".into(),
            ..Task::default()
        }),
        other => other,
    }
}

pub(super) fn status(root: &Path, id: Option<&str>) -> io::Result<()> {
    for (dir, job, index) in records(root, id)? {
        for i in tasks(&job, index)? {
            let task = state(&task_path(&dir, i))?;
            let suffix = i.map(|n| format!("_{n}")).unwrap_or_default();
            let elapsed = task
                .started
                .map_or(0, |s| task.finished.unwrap_or_else(now).saturating_sub(s));
            let exit = task
                .exit
                .map_or_else(|| "-".into(), |code| code.to_string());
            println!("{}{suffix} {} {elapsed}s exit={exit}", job.id, task.state);
        }
    }
    Ok(())
}

pub(super) fn cancel(root: &Path, id: &str) -> io::Result<()> {
    for (dir, job, index) in records(root, Some(id))? {
        let base = task_path(&dir, index);
        if index.is_some() || job.array.is_none() {
            if state(&base)?.finished.is_some() {
                return Err(io::Error::other("job has already finished"));
            }
            generated::publish(&base.with_extension("cancel"), "", true)?;
        } else {
            generated::publish(&dir.join("all.cancel"), "", true)?;
        }
    }
    Ok(())
}
