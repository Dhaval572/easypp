//! Freeze inputs once. Share build products while keeping relative outputs private.
use super::*;
use easypp_hpc::objects::{self, Verified};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::os::unix::fs::{MetadataExt, PermissionsExt};

const ENV: &str = ".easypp-submit.env";
type Manifest = BTreeMap<PathBuf, Option<Input>>;

// Only the digest and executable bit belong to the portable manifest.
// Keep the opened file's identity for workspace checks on this worker.
#[derive(Serialize, Deserialize)]
#[serde(transparent)]
struct Input {
    content: (String, bool),
    #[serde(skip)]
    link: Option<(u64, u64)>,
}

impl Input {
    fn freeze(store: &Path, from: &Path, to: &Path, verified: &mut Verified) -> io::Result<Self> {
        Ok(Self {
            content: objects::freeze_input(store, from, to, verified)?,
            link: None,
        })
    }

    fn check_link(&self, path: &Path) -> io::Result<()> {
        let cached = path.symlink_metadata()?;
        if !cached.is_file() || self.link != Some((cached.dev(), cached.ino())) {
            return Err(changed(path));
        }
        Ok(())
    }
}

fn excluded(name: &str) -> bool {
    matches!(
        name,
        HISTORY | "build" | "compile_commands.json" | ".easypp.lock" | ".cache"
    ) || name.starts_with(".easypp-slurm-")
        || (name.starts_with("slurm-") && name.ends_with(".out"))
}

fn visit_tree(
    from: &Path,
    relative: &Path,
    submitting: bool,
    visit: &mut impl FnMut(PathBuf, fs::FileType) -> io::Result<()>,
) -> io::Result<()> {
    for entry in fs::read_dir(from.join(relative))? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name
            .to_str()
            .ok_or_else(|| io::Error::other("experiment paths must be UTF-8"))?;
        if submitting && (name == ".git" || (relative.as_os_str().is_empty() && excluded(name))) {
            continue;
        }
        let path = relative.join(name);
        let kind = entry.file_type()?;
        if kind.is_dir() {
            // Seal linked input directories before exposing them to a task.
            if !submitting && !entry.metadata()?.permissions().readonly() {
                fs::set_permissions(entry.path(), fs::Permissions::from_mode(0o500))?;
            }
            visit(path.clone(), kind)?;
            visit_tree(from, &path, submitting, visit)?;
        } else if kind.is_file() {
            visit(path, kind)?;
        } else {
            return Err(io::Error::other(format!(
                "cannot snapshot symlink or special file {}",
                path.display()
            )));
        }
    }
    Ok(())
}

fn identity(files: &Manifest) -> io::Result<String> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(files)?)))
}

pub(super) fn freeze(
    root: &Path,
    dir: &Path,
    env: Option<&Path>,
    jobs: Option<std::num::NonZeroUsize>,
) -> io::Result<(String, String)> {
    let store = objects::open(dir.parent().unwrap())?;
    // /proc/self/exe refers to this process even during an installation upgrade.
    let worker = || objects::freeze(&store, Path::new("/proc/self/exe"), &dir.join("easypp"));
    let mut cpus = std::thread::available_parallelism().map_or(1, usize::from);
    slurm::limit_jobs(&mut cpus, false);
    std::thread::scope(|scope| {
        let background = if cpus > 1 && jobs.is_none_or(|n| n.get() > 1) {
            std::thread::Builder::new().spawn_scoped(scope, worker).ok()
        } else {
            None
        };
        let inputs = freeze_inputs(root, dir, env, &store)?;
        let (hash, _) = match background {
            Some(handle) => handle
                .join()
                .map_err(|_| io::Error::other("worker snapshot thread failed"))??,
            None => worker()?,
        };
        Ok((inputs, hash))
    })
}

fn freeze_inputs(root: &Path, dir: &Path, env: Option<&Path>, store: &Path) -> io::Result<String> {
    let source = dir.join("source");
    let mut files = Manifest::new();
    let mut verified = Verified::load(dir, &source);
    fs::create_dir(&source)?;
    visit_tree(root, Path::new(""), true, &mut |path, kind| {
        let dest = source.join(&path);
        let input = if kind.is_dir() {
            fs::create_dir(dest)?;
            None
        } else {
            Some(Input::freeze(
                store,
                &root.join(&path),
                &dest,
                &mut verified,
            )?)
        };
        files.insert(path, input);
        Ok(())
    })?;
    if let Some(path) = env {
        let path = path
            .canonicalize()
            .map_err(|e| io::Error::other(format!("cannot snapshot {}: {e}", path.display())))?;
        files.insert(
            ENV.into(),
            Some(Input::freeze(
                store,
                &path,
                &source.join(ENV),
                &mut verified,
            )?),
        );
    }
    verified.save()?;
    write(&dir.join("files.json"), &files)?;
    identity(&files)
}

// Ignore runtime arguments and job IDs. The regular incremental builder checks
// headers, discovered packages, compiler identities and generated inputs.
fn build_key(job: &Job, files: &[(PathBuf, fs::FileType)], base: &Path) -> String {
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
        .iter()
        .any(|(p, _)| p.extension().is_some_and(|ext| ext == "cu"))
        || env::var_os("SLURM_JOB_GPUS").is_some()
    {
        match easypp_build::cuda::visible_gpu() {
            Some(gpu) => sha.update(format!("{gpu:?}")),
            None => sha.update(base.as_os_str().as_encoded_bytes()),
        }
    }
    format!("{:x}", sha.finalize())
}

fn changed(path: &Path) -> io::Error {
    io::Error::other(format!(
        "cached experiment inputs changed at {}. Run easypp clean --unused when idle and resubmit",
        path.display()
    ))
}

// Check for missing and extra files as well as replaced hard links.
fn check_workspace(root: &Path, files: &Manifest) -> io::Result<()> {
    let mut pending = vec![PathBuf::new()];
    let mut seen = 0;
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(root.join(&dir))? {
            let entry = entry?;
            let path = dir.join(entry.file_name());
            // Another worker may be publishing compile_commands.json.
            if dir.as_os_str().is_empty()
                && path.to_str().is_some_and(|s| {
                    excluded(s)
                        || (s.starts_with(".easypp-")
                            && s.ends_with(".tmp")
                            && !files.contains_key(&path))
                })
            {
                continue;
            }
            match files.get(&path) {
                Some(None) if entry.file_type()?.is_dir() => pending.push(path),
                Some(Some(input)) => input.check_link(&entry.path())?,
                _ => return Err(changed(&entry.path())),
            }
            seen += 1;
        }
    }
    if seen != files.len() {
        return Err(changed(root));
    }
    Ok(())
}

fn snapshot_entries(source: &Path) -> io::Result<Vec<(PathBuf, fs::FileType)>> {
    generated::open_directory(source, false)?;
    let mut entries = Vec::new();
    visit_tree(source, Path::new(""), false, &mut |path, kind| {
        entries.push((path, kind));
        Ok(())
    })?;
    Ok(entries)
}

// A hard link changes ctime. Create all links before hashing, including
// aliases of the same file, and keep the new tree private until verified.
fn workspace(job: &Job, dir: &Path, base: &Path) -> io::Result<(PathBuf, String)> {
    let source = dir.join("source");
    let entries = snapshot_entries(&source)?;
    let key = build_key(job, &entries, base);
    let bundle = dir.join("launches").join(&key);
    generated::ensure_directory(&bundle)?;
    let cache = dir.parent().unwrap().join("builds");
    generated::ensure_directory(&cache)?;
    let root = cache.join(&key);
    let mut creating = None;
    if !generated::directory_exists(&root)? {
        // Serialize the first publication for this submission and build key.
        let lock = fs::File::from(generated::open_directory(&bundle, false)?);
        lock.lock()?;
        if !generated::directory_exists(&root)? {
            let temp = tempfile::Builder::new()
                .permissions(fs::Permissions::from_mode(0o700))
                .tempdir_in(&cache)?;
            for (path, kind) in &entries {
                let dest = temp.path().join(path);
                if kind.is_dir() {
                    fs::create_dir(dest)?;
                } else {
                    fs::hard_link(source.join(path), dest)?;
                }
            }
            creating = Some((temp, lock));
        }
    }
    let mut verified = Verified::load(dir, &source);
    let files = checked_inputs(job, &source, entries, &mut verified)?;
    if let Some((temp, _lock)) = creating {
        check_workspace(temp.path(), &files)?;
        // A different submission may have published the same build key.
        if let Err(e) = fs::rename(temp.path(), &root) {
            if !generated::directory_exists(&root)? {
                return Err(e);
            }
            check_workspace(&root, &files)?;
        }
    } else {
        check_workspace(&root, &files)?;
    }
    verified.save()?;
    storage::mark_build(&root, &key)?;
    Ok((root, key))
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

fn verify_files(
    source: &Path,
    entries: Vec<(PathBuf, fs::FileType)>,
    verified: &mut Verified,
) -> io::Result<Manifest> {
    let mut files = Manifest::new();
    for (path, kind) in entries {
        let item = if kind.is_dir() {
            None
        } else {
            let (hash, meta) = verified.digest(&source.join(&path), &path)?;
            Some(Input {
                content: (hash, meta.mode() & 0o111 != 0),
                link: Some((meta.dev(), meta.ino())),
            })
        };
        files.insert(path, item);
    }
    Ok(files)
}

fn checked_inputs(
    job: &Job,
    source: &Path,
    entries: Vec<(PathBuf, fs::FileType)>,
    verified: &mut Verified,
) -> io::Result<Manifest> {
    let files = verify_files(source, entries, verified)?;
    if identity(&files)? != job.sha256 {
        return Err(io::Error::other(
            "experiment source snapshot failed SHA-256 verification",
        ));
    }
    Ok(files)
}

pub(super) fn verify_archive(job: &Job, dir: &Path) -> io::Result<()> {
    let source = dir.join("source");
    checked_inputs(
        job,
        &source,
        snapshot_entries(&source)?,
        &mut Verified::default(),
    )?;
    if identity(&read::<Manifest>(&dir.join("files.json"))?)? != job.sha256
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
    let (root, key) = workspace(job, dir, base)?;
    task.build_key = Some(key);
    if job.backend == "local" {
        write(&base.with_extension("json"), task)?;
    } else {
        records::save(base, index, task)?;
    }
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

#[test]
fn workspace_links_must_match_the_file_that_was_verified() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let cache = dir.path().join("cache");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&cache).unwrap();
    let input = source.join("input");
    let cached = cache.join("input");
    fs::write(&input, "original").unwrap();
    fs::hard_link(&input, &cached).unwrap();
    let files = verify_files(
        &source,
        snapshot_entries(&source).unwrap(),
        &mut Verified::default(),
    )
    .unwrap();
    let digest = generated::digest(&input).unwrap();
    assert_eq!(
        serde_json::to_value(&files).unwrap(),
        json!({"input": [digest, false]})
    );
    check_workspace(&cache, &files).unwrap();

    // Replacing both names still leaves them pointing at the same inode.
    fs::rename(&input, dir.path().join("old")).unwrap();
    fs::write(&input, "replacement").unwrap();
    fs::remove_file(&cached).unwrap();
    fs::hard_link(&input, &cached).unwrap();
    assert!(check_workspace(&cache, &files).is_err());
}
