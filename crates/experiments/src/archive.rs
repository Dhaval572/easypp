//! Portable copies of finished submissions. Shared object files are ordinary
//! files in the tar, so restoration needs neither the cache nor the scheduler.
use super::*;
use rustix::fs::{CWD, RenameFlags, renameat_with};
use sha2::{Digest, Sha256};
use std::io::{Read, Seek, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::Component;
use std::time::Duration;

fn validate(dir: &Path, job: &Job) -> io::Result<()> {
    let name = dir.file_name().unwrap().to_string_lossy();
    let valid = match job.backend.as_str() {
        "local" => name == job.id && name.starts_with(LOCAL) && !local::active(dir)?,
        "slurm" => {
            name.starts_with("slurm-")
                && job.submission_logs
                && !job.id.contains('_')
                && slurm::check_job(&job.id).is_ok()
        }
        _ => false,
    };
    if !valid
        || !name.split_once('-').is_some_and(|(_, suffix)| {
            !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
        })
    {
        return Err(io::Error::other(
            "expected an idle submission with its own logs",
        ));
    }
    let indices = history::tasks(job, None)?;
    let mut records = records::Records::default();
    let mut builds = std::collections::BTreeMap::<String, bool>::new();
    let mut check = |task: Task, id: &str| -> io::Result<()> {
        if task.finished.is_none() {
            return Err(io::Error::other(format!("{id} has no finish record")));
        }
        let previous = task.previous_attempts.iter().map(|attempt| {
            let execution = &attempt["execution"];
            (
                execution["state"] == "COMPLETED",
                execution["build_key"].as_str(),
            )
        });
        let current = (task.state == "COMPLETED", task.build_key.as_deref());
        for (completed, key) in previous.chain([current]) {
            if let Some(key) = key.filter(|s| storage::hex_key(s)) {
                *builds.entry(key.to_owned()).or_default() |= completed;
            } else if completed {
                return Err(io::Error::other(format!("{id} has no valid build key")));
            }
        }
        Ok(())
    };
    if job.build_job_id.is_some() {
        check(Task::load(&dir.join("prepare"))?, "preparation job")?;
    }
    for (row, &index) in indices.iter().enumerate() {
        check(
            records.next(dir, &indices[row..], false)?,
            &job.task_id(index),
        )?;
    }
    // A failed build can finish before publishing a plan. Check each
    // published launch once even if thousands of tasks shared it.
    for (key, required) in builds {
        let bundle = dir.join("launches").join(key);
        if !required && !bundle.join("plan.json").try_exists()? {
            continue;
        }
        let report: Value = read(&bundle.join("build.json"))?;
        let hash = report["executable_sha256"]
            .as_str()
            .ok_or_else(|| io::Error::other("missing executable digest in build report"))?;
        slurm::verify_archived_launch(&bundle, hash)?;
    }
    snapshot::verify_archive(job, dir)
}

// Only leading '..' components are safe. A later one could walk back through
// another symlink and end up outside the submission.
fn check_link(path: &Path, target: &Path) -> io::Result<()> {
    let mut depth = path.components().count().saturating_sub(2);
    if path
        .iter()
        .nth(1)
        .is_some_and(|p| Path::new(p).extension().is_some_and(|s| s == "work"))
        && !target.as_os_str().is_empty()
        && target.components().all(|part| match part {
            Component::ParentDir if depth > 0 => {
                depth -= 1;
                true
            }
            Component::Normal(_) => {
                depth = 0;
                true
            }
            Component::CurDir => true,
            _ => false,
        })
    {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "unsafe experiment link {}",
        path.display()
    )))
}

fn pack(tar: &mut tar::Builder<impl Write>, dir: &Path, path: &Path) -> io::Result<()> {
    let relative = path.strip_prefix(dir.parent().unwrap()).unwrap();
    tar.append_dir(relative, path)?;
    for item in fs::read_dir(path)? {
        let item = item?;
        let file = item.path();
        let name = relative.join(item.file_name());
        let kind = item.file_type()?;
        if kind.is_dir() {
            pack(tar, dir, &file)?;
        } else if kind.is_file() {
            let mut input = generated::open_generated(&file)?;
            // `easypp jobs logs` uses subsecond mtimes to order tasks in a batch.
            if path == dir && file.extension().is_some_and(|s| s == "out") {
                let meta = input.metadata()?;
                if meta.mtime() >= 0 && meta.mtime_nsec() != 0 {
                    let time = format!("{}.{:09}", meta.mtime(), meta.mtime_nsec());
                    tar.append_pax_extensions([("mtime", time.as_bytes())])?;
                }
            }
            tar.append_file(name, &mut input)?;
        } else if kind.is_symlink() {
            let mut target = fs::read_link(&file)?;
            if let Ok(local) = target.strip_prefix(dir) {
                let mut up = PathBuf::new();
                for _ in path.strip_prefix(dir).unwrap() {
                    up.push("..");
                }
                target = up.join(local);
            }
            check_link(&name, &target)?;
            let mut header = tar::Header::new_gnu();
            header.set_metadata(&item.metadata()?);
            header.set_size(0);
            tar.append_link(&mut header, name, target)?;
        } else {
            return Err(io::Error::other(format!(
                "cannot archive special file {}",
                file.display()
            )));
        }
    }
    Ok(())
}

fn exclusive(path: &Path) -> io::Result<fs::File> {
    storage::exclusive(path)?.ok_or_else(|| io::Error::other("experiment history is busy"))
}

fn staging(history: &Path) -> io::Result<tempfile::TempDir> {
    tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(history)
}

// Avoid compressing or extracting a large dataset for a known collision.
// Publication still uses no-replace operations to handle concurrent writers.
fn require_new(path: &Path) -> io::Result<()> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} already exists", path.display()),
        )),
    }
}

// Experiment locks exclude workers, but an editor or a detached process can
// still change a result. Compare metadata without rereading large datasets.
fn tree_stamp(dir: &Path) -> io::Result<[u8; 32]> {
    fn visit(path: &Path, hash: &mut Sha256) -> io::Result<()> {
        let meta = path.symlink_metadata()?;
        hash.update(path.file_name().unwrap().as_encoded_bytes());
        hash.update([0]);
        for value in [
            meta.dev(),
            meta.ino(),
            meta.len(),
            meta.mtime() as u64,
            meta.mtime_nsec() as u64,
        ] {
            hash.update(value.to_le_bytes());
        }
        if meta.is_dir() {
            // Verification may seal input directories, changing their ctime.
            let mut entries = fs::read_dir(path)?
                .map(|entry| entry.map(|e| e.file_name()))
                .collect::<io::Result<Vec<_>>>()?;
            entries.sort_unstable();
            hash.update(entries.len().to_le_bytes());
            for name in entries {
                visit(&path.join(name), hash)?;
            }
        } else {
            hash.update(meta.ctime().to_le_bytes());
            hash.update(meta.ctime_nsec().to_le_bytes());
        }
        Ok(())
    }
    let mut hash = Sha256::new();
    visit(dir, &mut hash)?;
    Ok(hash.finalize().into())
}

pub fn archive(
    id: &str,
    submission: Option<&str>,
    output: Option<PathBuf>,
    remove: bool,
) -> io::Result<PathBuf> {
    let root = project().map_err(io::Error::other)?;
    let history = root.join(HISTORY);
    let _lease = if remove {
        exclusive(&history)?
    } else {
        storage::lease(&history)?
    };
    let mut matches = history::records(&root, Some(id))?;
    if let Some(name) = submission {
        matches.retain(|(dir, _, _)| dir.file_name().is_some_and(|s| s == name));
    }
    let [(dir, job, None)] = matches.as_slice() else {
        return Err(io::Error::other(
            "specify one whole job, using --submission NAME for reused IDs",
        ));
    };
    let _lock = exclusive(dir)?;
    let name = dir.file_name().unwrap().to_string_lossy();
    let archives = history.join("archives");
    let output = if let Some(file) = output {
        let file = env::current_dir()?.join(file);
        let parent = file
            .parent()
            .ok_or_else(|| io::Error::other("expected output file"))?
            .canonicalize()?;
        if parent.starts_with(&history) && parent != archives {
            return Err(io::Error::other(
                "use the archives directory or a location outside experiment history",
            ));
        }
        parent.join(
            file.file_name()
                .ok_or_else(|| io::Error::other("expected output file"))?,
        )
    } else {
        generated::ensure_directory(&archives)?;
        archives.join(format!("{name}.tar.zst"))
    };
    require_new(&output)?;
    let original = remove.then(|| tree_stamp(dir)).transpose()?;
    validate(dir, job)?;
    let parent = output.parent().unwrap();
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    let mut encoder = zstd::Encoder::new(temp.as_file_mut(), 3)?;
    encoder.include_checksum(true)?;
    let mut tar = tar::Builder::new(encoder);
    tar.sparse(false);
    pack(&mut tar, dir, dir)?;
    tar.into_inner()?.finish()?.sync_all()?;
    temp.as_file_mut().rewind()?;
    unpack(temp.as_file(), None)?;
    if let Some(original) = original
        && tree_stamp(dir)? != original
    {
        return Err(io::Error::other(
            "experiment changed during archiving. Original kept. Stop writers and retry",
        ));
    }
    temp.persist_noclobber(&output).map_err(|e| e.error)?;
    fs::File::open(parent)?.sync_all()?;
    if remove {
        let retired = staging(&history)?;
        fs::rename(dir, retired.path().join(name.as_ref()))?;
        storage::unseal(retired.path())
            .and_then(|_| retired.close())
            .map_err(|e| {
                io::Error::other(format!(
                    "archive saved at {}, cleanup failed: {e}",
                    output.display()
                ))
            })?;
    }
    Ok(output)
}

// Older archives have only the whole seconds in the tar header.
fn log_time(entry: &mut tar::Entry<'_, impl io::Read>) -> io::Result<SystemTime> {
    let seconds = entry.header().mtime()? as i64;
    let mut time = if seconds < 0 {
        UNIX_EPOCH.checked_sub(Duration::from_secs(seconds.unsigned_abs()))
    } else {
        UNIX_EPOCH.checked_add(Duration::from_secs(seconds as u64))
    };
    for extension in entry.pax_extensions()?.into_iter().flatten() {
        let field = extension?;
        if field.key_bytes() == b"mtime"
            && let Some(fraction) = field
                .value()
                .ok()
                .and_then(|v| v.strip_prefix(&format!("{seconds}.")))
            && fraction.len() <= 9
            && fraction.bytes().all(|b| b.is_ascii_digit())
        {
            let ns = format!("{fraction:0<9}")
                .parse()
                .map_err(io::Error::other)?;
            time = time.and_then(|t| t.checked_add(Duration::from_nanos(ns)));
            break;
        }
    }
    time.ok_or_else(|| io::Error::other("invalid experiment log timestamp"))
}

// Reuse the same streaming parser for read-back verification and import.
// Never extract through a link, create a device, or accept a second root.
fn unpack(file: &fs::File, destination: Option<(&Path, &Path)>) -> io::Result<PathBuf> {
    let mut tar = tar::Archive::new(zstd::Decoder::new(file)?);
    let mut root = PathBuf::new();
    for entry in tar.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let kind = entry.header().entry_type();
        if !path.components().all(|c| matches!(c, Component::Normal(_))) {
            return Err(io::Error::other("invalid experiment archive path"));
        }
        if root.as_os_str().is_empty() {
            if !kind.is_dir() || path.components().count() != 1 {
                return Err(io::Error::other("expected an experiment directory"));
            }
            root = path.clone();
            if let Some((history, _)) = destination {
                require_new(&history.join(&root))?;
            }
        } else if !path.starts_with(&root) {
            return Err(io::Error::other("multiple experiment directories"));
        }
        let out = destination.map(|(_, stage)| stage.join(&path));
        if let Some(out) = &out {
            generated::open_directory(out.parent().unwrap(), false)?;
        }
        if kind.is_file() {
            let size = entry.size();
            let modified = (path.parent() == Some(&root)
                && path.extension().is_some_and(|s| s == "out"))
            .then(|| log_time(&mut entry))
            .transpose()?;
            let written = if let Some(out) = out {
                let mut file = fs::File::create_new(out)?;
                let written = io::copy(&mut entry, &mut file)?;
                if let Some(modified) = modified {
                    file.set_modified(modified)?;
                }
                file.set_permissions(fs::Permissions::from_mode(entry.header().mode()? & 0o700))?;
                written
            } else {
                io::copy(&mut entry, &mut io::sink())?
            };
            if written != size {
                return Err(io::Error::other("truncated experiment file"));
            }
        } else if kind.is_dir() {
            if let Some(out) = out {
                fs::create_dir(out)?;
            }
        } else if kind.is_symlink() {
            let target = entry
                .link_name()?
                .ok_or_else(|| io::Error::other("missing link target"))?;
            check_link(&path, &target)?;
            if let Some(out) = out {
                std::os::unix::fs::symlink(target, out)?;
            }
        } else {
            return Err(io::Error::other("unsupported experiment archive entry"));
        }
    }
    // tar stops after the first zero block. Easypp writes two. Check the
    // remaining padding through the zstd checksum, including any later frames.
    let mut decoder = tar.into_inner();
    let mut buffer = [0; 8192];
    let mut padding = 0;
    loop {
        let n = decoder.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        if buffer[..n].iter().any(|&b| b != 0) {
            return Err(io::Error::other("unexpected data after experiment archive"));
        }
        padding += n;
    }
    if padding < 512 || padding % 512 != 0 {
        return Err(io::Error::other("incomplete experiment archive trailer"));
    }
    if root.as_os_str().is_empty() {
        return Err(io::Error::other("empty experiment archive"));
    }
    Ok(root)
}

// Some filesystems (including GPFS) reject RENAME_NOREPLACE. Reserve the
// name with mkdir, which fails even for an existing empty directory. History
// readers ignore the reservation until rename publishes the complete tree.
fn publish_reserved(dir: &Path, output: &Path) -> io::Result<()> {
    fs::DirBuilder::new().mode(0o700).create(output)?;
    if let Err(error) = fs::rename(dir, output) {
        let _ = fs::remove_dir(output);
        return Err(error);
    }
    Ok(())
}

pub fn restore(archive: &Path) -> io::Result<PathBuf> {
    let history = project().map_err(io::Error::other)?.join(HISTORY);
    let file = generated::open_regular(archive)?;
    generated::ensure_ignored_directory(&history)?;
    let _lease = storage::lease(&history)?;
    let temp = storage::stage_restore(&history)?;
    let name = unpack(&file, Some((&history, temp.path())))?;
    let dir = temp.path().join(&name);
    let output = history.join(name);
    let result = (|| -> io::Result<()> {
        let path = dir.join("job.json");
        let mut record: Value = read(&path)?;
        let job: Job = serde_json::from_value(record.clone())?;
        validate(&dir, &job)?;
        record["restored"] = json!(true);
        write(&path, &record)?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        use rustix::io::Errno;
        match renameat_with(CWD, &dir, CWD, &output, RenameFlags::NOREPLACE) {
            Err(Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP) => publish_reserved(&dir, &output),
            result => result.map_err(Into::into),
        }
    })();
    if result.is_err() {
        let _ = storage::unseal(&dir);
    }
    result?;
    Ok(output)
}

#[test]
fn restore_reservation_never_replaces_existing_directories_and_rolls_back_failure() {
    let history = tempfile::tempdir().unwrap();
    let dir = history.path().join("stage");
    let output = history.path().join("local-test");
    assert!(publish_reserved(&dir, &output).is_err());
    assert!(!output.exists());

    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("job.json"), "saved").unwrap();
    fs::create_dir(&output).unwrap();
    assert_eq!(
        publish_reserved(&dir, &output).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    fs::remove_dir(&output).unwrap();
    publish_reserved(&dir, &output).unwrap();
    assert_eq!(
        fs::read_to_string(output.join("job.json")).unwrap(),
        "saved"
    );
}

#[test]
#[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
fn removal_detects_changed_results_and_directory_entries() {
    let temp = tempfile::tempdir().unwrap();
    let work = temp.path().join("main.work");
    fs::create_dir(&work).unwrap();
    let result = work.join("result");
    fs::write(&result, "old").unwrap();
    let original = tree_stamp(temp.path()).unwrap();
    assert_eq!(tree_stamp(temp.path()).unwrap(), original);

    // Same size and mtime, but a different file.
    let replacement = work.join("new");
    fs::write(&replacement, "new").unwrap();
    fs::File::open(&replacement)
        .unwrap()
        .set_modified(result.metadata().unwrap().modified().unwrap())
        .unwrap();
    fs::rename(replacement, &result).unwrap();
    let updated = tree_stamp(temp.path()).unwrap();
    assert_ne!(original, updated);
    std::os::unix::fs::symlink(".", work.join("loop")).unwrap();
    let linked = tree_stamp(temp.path()).unwrap();
    assert_ne!(updated, linked);
    fs::remove_file(result).unwrap();
    assert_ne!(linked, tree_stamp(temp.path()).unwrap());
}

#[test]
fn archive_requires_a_complete_trailer_and_no_second_archive() {
    let dir = tempfile::tempdir().unwrap();
    let mut tar = tar::Builder::new(Vec::new());
    tar.append_dir("local-test", dir.path()).unwrap();
    let data = tar.into_inner().unwrap();
    let encode = |bytes: &[u8]| zstd::encode_all(bytes, 1).unwrap();
    let archive = encode(&data);
    let read_back = |bytes: &[u8]| {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(bytes).unwrap();
        file.rewind().unwrap();
        unpack(&file, None)
    };
    assert_eq!(read_back(&archive).unwrap(), Path::new("local-test"));
    assert!(read_back(&archive.repeat(2)).is_err());
    // A valid zstd frame can still contain an incomplete tar stream.
    assert!(read_back(&encode(&data[..data.len() - 512])).is_err());
}

#[test]
fn restore_rejects_escaping_links_and_writes_through_internal_links() {
    let history = tempfile::tempdir().unwrap();
    for target in ["../../outside", "/tmp", "../source", "nested/../../outside"] {
        let temp = staging(history.path()).unwrap();
        let mut file = tempfile::tempfile().unwrap();
        let mut tar = tar::Builder::new(zstd::Encoder::new(&mut file, 1).unwrap());
        for path in ["local-test", "local-test/source", "local-test/main.work"] {
            tar.append_dir(path, temp.path()).unwrap();
        }
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        tar.append_link(&mut header, "local-test/main.work/link", target)
            .unwrap();
        header.set_entry_type(tar::EntryType::Regular);
        header.set_mode(0o600);
        tar.append_data(&mut header, "local-test/main.work/link/file", io::empty())
            .unwrap();
        tar.into_inner().unwrap().finish().unwrap();
        file.rewind().unwrap();
        assert!(unpack(&file, Some((history.path(), temp.path()))).is_err());
        assert!(!temp.path().join("local-test/source/file").exists());
        if target != "../source" {
            assert!(
                temp.path()
                    .join("local-test/main.work/link")
                    .symlink_metadata()
                    .is_err()
            );
        }
    }
}
