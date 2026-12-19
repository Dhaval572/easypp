//! Freeze inputs once. Share build products while keeping relative outputs private.
use super::*;
use easypp_core::project_config::{Configuration, MANAGED_SOURCES};
use easypp_hpc::objects::{self, Verified};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::os::unix::fs::{MetadataExt, PermissionsExt};

const ENV: &str = ".easypp-submit.env";
type Manifest<P = PathBuf> = BTreeMap<P, Option<(String, bool)>>;
type Links<'a> = HashMap<&'a Path, Option<(u64, u64)>>;

fn excluded(name: &str) -> bool {
    matches!(
        name,
        HISTORY
            | "build"
            | "compile_commands.json"
            | ".easypp.lock"
            | ".cache"
            | layout::RUNTIME_DIR
    ) || name.starts_with(".easypp-slurm-")
        || (name.starts_with("slurm-") && name.ends_with(".out"))
}

fn visit_tree(
    from: &Path,
    relative: &Path,
    submission: Option<&Configuration>,
    visit: &mut impl FnMut(PathBuf, fs::FileType) -> io::Result<()>,
) -> io::Result<()> {
    let cache = relative == Path::new(MANAGED_SOURCES);
    for entry in fs::read_dir(from.join(relative))? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name
            .to_str()
            .ok_or_else(|| io::Error::other("experiment paths must be UTF-8"))?;
        let path = relative.join(name);
        // Only filter at submission. Verification must still reject any extra entries.
        if let Some(config) = submission
            && (name == ".git"
                || (relative.as_os_str().is_empty() && excluded(name))
                || (cache && !config.dependencies.contains_key(name))
                || (name == ".easypp"
                    && path == Path::new(MANAGED_SOURCES)
                    && config.dependencies.is_empty()))
        {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_dir() {
            // Seal linked input directories before exposing them to a task.
            if submission.is_none() && !entry.metadata()?.permissions().readonly() {
                fs::File::from(generated::open_directory(&entry.path(), false)?)
                    .set_permissions(fs::Permissions::from_mode(0o500))?;
            }
            visit(path.clone(), kind)?;
            visit_tree(from, &path, submission, visit)?;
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

fn identity(files: &Manifest<impl Serialize>) -> io::Result<String> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(files)?)))
}

pub(super) fn freeze(
    root: &Path,
    dir: &Path,
    env: Option<&Path>,
    jobs: Option<std::num::NonZeroUsize>,
    config: &Configuration,
) -> io::Result<(String, String)> {
    let store = objects::open(dir.parent().unwrap())?;
    let worker = || objects::freeze_worker(&store, &dir.join("easypp"));
    let mut cpus = std::thread::available_parallelism().map_or(1, usize::from);
    slurm::limit_jobs(&mut cpus, false);
    std::thread::scope(|scope| {
        let background = if cpus > 1 && jobs.is_none_or(|n| n.get() > 1) {
            std::thread::Builder::new().spawn_scoped(scope, worker).ok()
        } else {
            None
        };
        let inputs = freeze_inputs(root, dir, env, &store, config)?;
        let (hash, _) = match background {
            Some(handle) => handle
                .join()
                .map_err(|_| io::Error::other("worker snapshot thread failed"))??,
            None => worker()?,
        };
        Ok((inputs, hash))
    })
}

fn freeze_inputs(
    root: &Path,
    dir: &Path,
    env: Option<&Path>,
    store: &Path,
    config: &Configuration,
) -> io::Result<String> {
    let source = dir.join("source");
    let mut files = Manifest::<PathBuf>::new();
    let mut verified = Verified::load(dir, &source);
    fs::create_dir(&source)?;
    visit_tree(root, Path::new(""), Some(config), &mut |path, kind| {
        let dest = source.join(&path);
        let input = if kind.is_dir() {
            fs::create_dir(dest)?;
            None
        } else {
            Some(objects::freeze_input(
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
            Some(objects::freeze_input(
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
fn build_key(job: &Job, files: &[(PathBuf, fs::FileType)], base: &Path, uid: u32) -> String {
    use easypp_core::toolchain;
    let mut sha = Sha256::new();
    // Workspace hard links must belong to the same per-user object store.
    sha.update(uid.to_le_bytes());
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
fn check_workspace(root: &Path, files: &Links) -> io::Result<()> {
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
                            && !files.contains_key(path.as_path()))
                })
            {
                continue;
            }
            match files.get(path.as_path()) {
                Some(None) if entry.file_type()?.is_dir() => pending.push(path),
                Some(Some(link)) => {
                    let cached = entry.metadata()?;
                    if !cached.is_file() || *link != (cached.dev(), cached.ino()) {
                        return Err(changed(&entry.path()));
                    }
                }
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
    visit_tree(source, Path::new(""), None, &mut |path, kind| {
        entries.push((path, kind));
        Ok(())
    })?;
    Ok(entries)
}

// A hard link changes ctime. Create all links before hashing, including
// aliases of the same file, and keep the new tree private until verified.
fn workspace(job: &Job, dir: &Path, base: &Path) -> io::Result<(PathBuf, String)> {
    let source = dir.join("source");
    let mut entries = snapshot_entries(&source)?;
    let key = build_key(job, &entries, base, user_id());
    let bundle = dir.join("launches").join(&key);
    generated::ensure_directory(&bundle)?;
    let cache = dir.parent().unwrap().join("builds");
    generated::ensure_directory(&cache)?;
    let root = cache.join(&key);
    let mut creating = None;
    if !generated::directory_exists(&root)? {
        // Serialize the first publication for this submission and build key.
        let lock = generated::FileLock::directory(&bundle)?;
        lock.lock()?;
        if !generated::directory_exists(&root)? {
            let temp = storage::stage_build(&cache, &key)?;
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
    // Only amortize the extra record and sorting over substantial arrays.
    let reuse = job.array.is_some() && entries.len() >= 64;
    let files = checked_inputs(&job.sha256, dir, &mut entries, reuse)?;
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

// A single record per array, independent of the number of inputs. Bind the
// metadata to the manifest verified on the same open file descriptors.
struct Tree<'a> {
    links: Links<'a>,
    stamp: Sha256,
    local_device: u64,
    cache_device: u64,
}

impl<'a> Tree<'a> {
    fn new(expected: &str, source: &Path) -> io::Result<Self> {
        let local_device = source.symlink_metadata()?.dev();
        Ok(Self {
            links: Links::new(),
            stamp: Sha256::new_with_prefix(expected),
            local_device,
            cache_device: generated::cache_device(source, local_device),
        })
    }

    // Both statat and the open descriptor must supply the same fields.
    // Device and inode also identify the expected workspace hard link.
    fn record(&mut self, path: &'a Path, file: Option<[u64; 8]>) {
        self.stamp.update(path.as_os_str().as_encoded_bytes());
        self.stamp.update([0, u8::from(file.is_some())]);
        let link = file.map(|mut fields| {
            // Only persistent stamps use the cross-node filesystem ID.
            // Workspace hard links must match the actual device on this node.
            let link = (fields[0], fields[1]);
            if fields[0] == self.local_device {
                fields[0] = self.cache_device;
            }
            for field in fields {
                self.stamp.update(field.to_le_bytes());
            }
            link
        });
        self.links.insert(path, link);
    }

    // Open each parent without following symlinks, then stat just the final
    // names. Keep at most one parent open even on very wide input trees.
    fn inspect(&mut self, source: &Path, entries: &'a [(PathBuf, fs::FileType)]) -> io::Result<()> {
        use rustix::fs::{AtFlags, FileType, statat};
        let root = generated::open_directory(source, false)?;
        for group in entries.chunk_by(|a, b| a.0.parent() == b.0.parent()) {
            let parent = generated::open_subdirectory(&root, group[0].0.parent().unwrap(), false)?;
            for (path, kind) in group {
                if kind.is_dir() {
                    self.record(path, None);
                    continue;
                }
                let stat = statat(
                    &parent,
                    path.file_name().unwrap(),
                    AtFlags::SYMLINK_NOFOLLOW,
                )?;
                if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
                    return Err(changed(path));
                }
                self.record(
                    path,
                    Some([
                        stat.st_dev,
                        stat.st_ino,
                        stat.st_size as u64,
                        stat.st_mode as u64,
                        stat.st_ctime as u64,
                        stat.st_ctime_nsec as u64,
                        stat.st_mtime as u64,
                        stat.st_mtime_nsec as u64,
                    ]),
                );
            }
        }
        Ok(())
    }
}

fn verify_files<'a>(
    source: &Path,
    entries: &'a [(PathBuf, fs::FileType)],
    verified: &mut Verified,
    mut tree: Option<&mut Tree<'a>>,
) -> io::Result<Manifest<&'a Path>> {
    let mut files = BTreeMap::new();
    for (path, kind) in entries {
        let input = if kind.is_dir() {
            None
        } else {
            Some(verified.digest(&source.join(path), path)?)
        };
        if let Some(tree) = tree.as_mut() {
            tree.record(
                path,
                input.as_ref().map(|(_, meta)| {
                    [
                        meta.dev(),
                        meta.ino(),
                        meta.size(),
                        meta.mode() as u64,
                        meta.ctime() as u64,
                        meta.ctime_nsec() as u64,
                        meta.mtime() as u64,
                        meta.mtime_nsec() as u64,
                    ]
                }),
            );
        }
        files.insert(
            path.as_path(),
            input.map(|(hash, meta)| (hash, meta.mode() & 0o111 != 0)),
        );
    }
    Ok(files)
}

fn check_identity(expected: &str, files: &Manifest<&Path>) -> io::Result<()> {
    if identity(files)? != expected {
        return Err(io::Error::other(
            "experiment source snapshot failed SHA-256 verification",
        ));
    }
    Ok(())
}

fn checked_inputs<'a>(
    expected: &str,
    dir: &Path,
    entries: &'a mut [(PathBuf, fs::FileType)],
    reuse: bool,
) -> io::Result<Links<'a>> {
    let source = dir.join("source");
    let cache = dir.join("tree.sha256");
    if reuse {
        // Directory iteration order may differ across compute nodes.
        entries.sort_unstable_by(|a, b| a.0.as_os_str().cmp(b.0.as_os_str()));
        if let Ok(saved) = generated::read_text(&cache) {
            let mut tree = Tree::new(expected, &source)?;
            tree.inspect(&source, entries)?;
            if saved == format!("{:x}", tree.stamp.finalize()) {
                return Ok(tree.links);
            }
        }
    }
    let mut tree = Tree::new(expected, &source)?;
    let mut verified = Verified::load(dir, &source);
    let files = verify_files(&source, entries, &mut verified, Some(&mut tree))?;
    check_identity(expected, &files)?;
    verified.save()?;
    if reuse {
        generated::publish(&cache, &format!("{:x}", tree.stamp.finalize()), true)?;
    }
    Ok(tree.links)
}

pub(super) fn verify_archive(job: &Job, dir: &Path) -> io::Result<()> {
    let source = dir.join("source");
    let entries = snapshot_entries(&source)?;
    let files = verify_files(&source, &entries, &mut Verified::default(), None)?;
    check_identity(&job.sha256, &files)?;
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
fn identical_builds_use_separate_workspaces_for_different_users() {
    let job = Job::default();
    let key = |uid| build_key(&job, &[], Path::new("main"), uid);
    assert_ne!(key(1000), key(1001));
}

#[test]
fn snapshot_stamps_cross_nodes_but_workspace_links_remain_local() {
    let dir = tempfile::tempdir().unwrap();
    let path = Path::new("input");
    let stamp = |device, filesystem| {
        let mut tree = Tree::new("manifest", dir.path()).unwrap();
        tree.local_device = device;
        tree.cache_device = filesystem;
        tree.record(path, Some([device, 42, 64, 0o400, 1, 2, 3, 4]));
        assert_eq!(tree.links[path], Some((device, 42)));
        tree.stamp.finalize()
    };
    assert_eq!(stamp(51, 101), stamp(55, 101));
    assert_ne!(stamp(51, 101), stamp(51, 102));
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
    let entries = snapshot_entries(&source).unwrap();
    let mut tree = Tree::new("", &source).unwrap();
    let files = verify_files(&source, &entries, &mut Verified::default(), Some(&mut tree)).unwrap();
    let digest = generated::digest(&input).unwrap();
    assert_eq!(
        serde_json::to_value(&files).unwrap(),
        json!({"input": [digest, false]})
    );
    check_workspace(&cache, &tree.links).unwrap();

    // Replacing both names still leaves them pointing at the same inode.
    fs::rename(&input, dir.path().join("old")).unwrap();
    fs::write(&input, "replacement").unwrap();
    fs::remove_file(&cached).unwrap();
    fs::hard_link(&input, &cached).unwrap();
    assert!(check_workspace(&cache, &tree.links).is_err());
}

#[test]
fn array_verification_reuses_only_an_unchanged_tree() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let cache = dir.path().join("tree.sha256");
    let work = dir.path().join("project");
    fs::create_dir(&work).unwrap();
    fs::write(work.join("a"), "original").unwrap();
    fs::create_dir(work.join("data")).unwrap();
    fs::write(work.join("data/b"), "other").unwrap();
    fs::create_dir(work.join("empty")).unwrap();
    let expected = freeze_inputs(
        &work,
        dir.path(),
        None,
        &objects::open(dir.path()).unwrap(),
        &Configuration::default(),
    )
    .unwrap();
    let mut entries = snapshot_entries(&source).unwrap();
    let check = |items: &mut [(PathBuf, fs::FileType)]| {
        checked_inputs(&expected, dir.path(), items, true).map(drop)
    };
    check(&mut entries).unwrap();
    let record = fs::File::open(&cache).unwrap();
    let stamp = fs::read(&cache).unwrap();
    assert_eq!(stamp.len(), 64);
    entries.reverse();
    check(&mut entries).unwrap();
    assert_eq!(
        record.metadata().unwrap().ino(),
        cache.metadata().unwrap().ino()
    );
    fs::write(&cache, "damaged").unwrap();
    check(&mut entries).unwrap();
    assert_eq!(fs::read(&cache).unwrap(), stamp);

    assert!(checked_inputs("different", dir.path(), &mut entries, true).is_err());
    // A redirect between enumeration and lookup still points to the exact
    // same input. It must fail even when the file metadata matches.
    let data = source.join("data");
    let moved = source.join("moved");
    fs::rename(&data, &moved).unwrap();
    symlink(&moved, &data).unwrap();
    assert!(check(&mut entries).is_err());
    fs::remove_file(&data).unwrap();
    fs::rename(&moved, &data).unwrap();
    fs::remove_dir(source.join("empty")).unwrap();
    assert!(check(&mut snapshot_entries(&source).unwrap()).is_err());
    fs::create_dir(source.join("empty")).unwrap();
    let input = source.join("a");
    let mtime = input.metadata().unwrap().modified().unwrap();
    fs::set_permissions(&input, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&input, "tampered").unwrap();
    fs::File::open(&input).unwrap().set_modified(mtime).unwrap();
    fs::set_permissions(&input, fs::Permissions::from_mode(0o400)).unwrap();
    assert!(check(&mut entries).is_err());
    assert_eq!(fs::read(&cache).unwrap(), stamp);

    fs::remove_file(&input).unwrap();
    symlink(work.join("a"), &input).unwrap();
    assert!(check(&mut entries).is_err());
}
