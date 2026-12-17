//! Copy the submitted tree once and check each task's private copy before executing it.
use super::*;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;

const ENV: &str = ".easypp-submit.env";
type Manifest = BTreeMap<PathBuf, Option<(String, bool)>>;

fn excluded(name: &str) -> bool {
    matches!(
        name,
        HISTORY | "build" | "compile_commands.json" | ".easypp.lock" | ".cache"
    ) || name.starts_with(".easypp-slurm-")
        || (name.starts_with("slurm-") && name.ends_with(".out"))
}

pub(super) fn digest(path: &Path) -> io::Result<String> {
    let mut sha = Sha256::new();
    io::copy(&mut generated::open_regular(path)?, &mut sha)?;
    Ok(format!("{:x}", sha.finalize()))
}

fn copy_file(from: &Path, to: &Path, frozen: bool) -> io::Result<(String, bool)> {
    let mut file = generated::open_regular(from)?;
    let executable = file.metadata()?.permissions().mode() & 0o111 != 0;
    let mut output = fs::File::create_new(to)?;
    io::copy(&mut file, &mut output)?;
    let mode = if frozen { 0o400 } else { 0o600 };
    output.set_permissions(fs::Permissions::from_mode(if executable {
        mode | 0o100
    } else {
        mode
    }))?;
    Ok((digest(to)?, executable))
}

fn copy_tree(
    from: &Path,
    to: &Path,
    relative: &Path,
    frozen: bool,
    files: &mut Manifest,
) -> io::Result<()> {
    fs::create_dir(to.join(relative))?;
    for entry in fs::read_dir(from.join(relative))? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name
            .to_str()
            .ok_or_else(|| io::Error::other("experiment paths must be UTF-8"))?;
        if frozen && (name == ".git" || (relative.as_os_str().is_empty() && excluded(name))) {
            continue;
        }
        let path = relative.join(name);
        let kind = entry.file_type()?;
        let item = if kind.is_dir() {
            copy_tree(from, to, &path, frozen, files)?;
            None
        } else if kind.is_file() {
            Some(copy_file(&entry.path(), &to.join(&path), frozen)?)
        } else {
            return Err(io::Error::other(format!(
                "cannot snapshot symlink or special file {}",
                path.display()
            )));
        };
        files.insert(path, item);
    }
    Ok(())
}

fn identity(files: &Manifest) -> io::Result<String> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(files)?)))
}

pub(super) fn freeze(root: &Path, dir: &Path, env: Option<&Path>) -> io::Result<String> {
    let source = dir.join("source");
    let mut files = Manifest::new();
    copy_tree(root, &source, Path::new(""), true, &mut files)?;
    if let Some(path) = env {
        let path = path
            .canonicalize()
            .map_err(|e| io::Error::other(format!("cannot snapshot {}: {e}", path.display())))?;
        files.insert(ENV.into(), Some(copy_file(&path, &source.join(ENV), true)?));
    }
    write(&dir.join("files.json"), &files)?;
    identity(&files)
}

pub(super) fn prepare(
    job: &Job,
    base: &Path,
    args: &[OsString],
) -> io::Result<std::process::Command> {
    let dir = base.parent().unwrap();
    let work = base.with_extension("work");
    let mut files = Manifest::new();
    copy_tree(&dir.join("source"), &work, Path::new(""), false, &mut files)?;
    if identity(&files)? != job.sha256 {
        return Err(io::Error::other(
            "experiment source snapshot failed SHA-256 verification",
        ));
    }
    let mut cmd = std::process::Command::new(env::current_exe()?);
    cmd.current_dir(work.join(&job.cwd)).arg("run");
    if job.environment {
        cmd.arg("--env").arg(work.join(ENV));
    }
    cmd.args(args);
    Ok(cmd)
}
