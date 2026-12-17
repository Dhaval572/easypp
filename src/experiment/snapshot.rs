//! Freeze inputs once. Share build products while keeping relative outputs private.
use super::*;
use easypp_hpc::objects::{self, Verified};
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

fn copy_tree(
    from: &Path,
    to: Option<(&Path, &Path)>,
    relative: &Path,
    files: &mut Manifest,
    verified: &mut Verified,
) -> io::Result<()> {
    if let Some((to, _)) = to {
        fs::create_dir(to.join(relative))?;
    }
    for entry in fs::read_dir(from.join(relative))? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name
            .to_str()
            .ok_or_else(|| io::Error::other("experiment paths must be UTF-8"))?;
        if to.is_some() && (name == ".git" || (relative.as_os_str().is_empty() && excluded(name))) {
            continue;
        }
        let path = relative.join(name);
        let kind = entry.file_type()?;
        let item = if kind.is_dir() {
            // A read-only file can still be replaced via a writable parent.
            // Seal linked input directories before exposing them to a task.
            if to.is_none() && !entry.metadata()?.permissions().readonly() {
                fs::set_permissions(entry.path(), fs::Permissions::from_mode(0o500))?;
            }
            copy_tree(from, to, &path, files, verified)?;
            None
        } else if kind.is_file() {
            Some(if let Some((to, store)) = to {
                objects::freeze(store, &entry.path(), &to.join(&path))?
            } else {
                verified.digest(&entry.path(), &path)?
            })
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

pub(super) fn freeze(root: &Path, dir: &Path, env: Option<&Path>) -> io::Result<(String, String)> {
    let source = dir.join("source");
    let store = objects::open(dir.parent().unwrap())?;
    let mut files = Manifest::new();
    copy_tree(
        root,
        Some((&source, &store)),
        Path::new(""),
        &mut files,
        &mut Verified::default(),
    )?;
    if let Some(path) = env {
        let path = path
            .canonicalize()
            .map_err(|e| io::Error::other(format!("cannot snapshot {}: {e}", path.display())))?;
        files.insert(
            ENV.into(),
            Some(objects::freeze(&store, &path, &source.join(ENV))?),
        );
    }
    write(&dir.join("files.json"), &files)?;
    // /proc/self/exe refers to this process even during an installation upgrade.
    let (worker, _) = objects::freeze(&store, Path::new("/proc/self/exe"), &dir.join("easypp"))?;
    Ok((identity(&files)?, worker))
}

// Ignore runtime arguments and job IDs. The regular incremental builder checks
// headers, discovered packages, compiler identities and generated inputs.
fn build_key(job: &Job, files: &Manifest, base: &Path) -> String {
    use easypp_core::toolchain;
    let mut sha = Sha256::new();
    for field in [
        &job.sha256,
        &job.backend,
        &job.easypp_version,
        &job.easypp_sha256,
        &toolchain::cluster::cpu_directory(),
        toolchain::environment_identity(),
    ] {
        sha.update(field.as_bytes());
        sha.update([0]);
    }
    for key in [
        "CC",
        "CXX",
        "NVCC",
        "NVCC_CCBIN",
        "PATH",
        "EASYBUILD_PREFIX",
    ] {
        sha.update(format!("{key}={:?}\n", env::var_os(key)));
    }
    for arg in job.run_args.iter().take_while(|v| *v != "--") {
        sha.update(arg.to_string());
    }
    if files
        .keys()
        .any(|p| p.extension().is_some_and(|ext| ext == "cu"))
        || env::var_os("SLURM_JOB_GPUS").is_some()
    {
        match easypp_build::cuda::visible_gpu() {
            Some(gpu) => sha.update(format!("{gpu:?}")),
            None => sha.update(base.as_os_str().as_encoded_bytes()),
        }
    }
    format!("{:x}", sha.finalize())
}

// All entries are on the same filesystem. Hard links keep a cached project's
// inputs valid even after the original submission is archived.
fn workspace(source: &Path, files: &Manifest, key: &str) -> io::Result<PathBuf> {
    let cache = source.parent().unwrap().parent().unwrap().join("builds");
    generated::ensure_directory(&cache)?;
    let root = cache.join(key);
    if !generated::directory_exists(&root)? {
        let temp = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(&cache)?;
        for (path, item) in files {
            if item.is_none() {
                fs::create_dir(temp.path().join(path))?;
            } else {
                fs::hard_link(source.join(path), temp.path().join(path))?;
            }
        }
        // Concurrent workers may have finished the identical tree first.
        if let Err(e) = fs::rename(temp.path(), &root)
            && !generated::directory_exists(&root)?
        {
            return Err(e);
        }
    }
    storage::mark_build(&root, key)?;
    Ok(root)
}

// Mirror only the directories on the path to the invocation directory. A
// dataset containing a million files needs just one link in each task.
fn inputs(source: &Path, work: &Path, cwd: &Path) -> io::Result<()> {
    fs::create_dir(work)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let path = work.join(entry.file_name());
        if let Ok(rest) = cwd.strip_prefix(entry.file_name()) {
            inputs(&entry.path(), &path, rest)?;
        } else {
            std::os::unix::fs::symlink(entry.path(), path)?;
        }
    }
    Ok(())
}

fn checked_inputs(job: &Job, source: &Path, verified: &mut Verified) -> io::Result<Manifest> {
    let mut files = Manifest::new();
    copy_tree(source, None, Path::new(""), &mut files, verified)?;
    if identity(&files)? != job.sha256 {
        return Err(io::Error::other(
            "experiment source snapshot failed SHA-256 verification",
        ));
    }
    Ok(files)
}

pub(super) fn verify_archive(job: &Job, dir: &Path) -> io::Result<()> {
    let source = dir.join("source");
    generated::open_directory(&source, false)?;
    let files = checked_inputs(job, &source, &mut Verified::default())?;
    if files != read::<Manifest>(&dir.join("files.json"))?
        || generated::digest_file(generated::open_generated(&dir.join("easypp"))?)?
            != job.easypp_sha256
    {
        return Err(io::Error::other(
            "experiment manifest or worker digest mismatch",
        ));
    }
    Ok(())
}

pub(super) fn prepare(
    job: &Job,
    base: &Path,
    index: Option<u32>,
    args: &[OsString],
    task: &mut Task,
) -> io::Result<std::process::Command> {
    let dir = base.parent().unwrap();
    let source = dir.join("source");
    let work = task.work(base);
    let mut verified = Verified::load(dir);
    let files = checked_inputs(job, &source, &mut verified)?;
    verified.save(dir)?;
    let key = build_key(job, &files, base);
    let root = workspace(&source, &files, &key)?;
    generated::ensure_directory(&dir.join("launches").join(&key))?;
    task.build_key = Some(key);
    records::save(base, index, task)?;
    inputs(&source, &work, &job.cwd)?;
    let mut cmd = std::process::Command::new("/proc/self/exe");
    cmd.current_dir(root.join(&job.cwd))
        .env("EASYPP_EXPERIMENT_ROOT", &work)
        .arg("run");
    if job.environment {
        cmd.arg("--env").arg(root.join(ENV));
    }
    cmd.args(args);
    Ok(cmd)
}
