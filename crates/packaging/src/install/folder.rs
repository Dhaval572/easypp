//! Folder installs on macOS and Windows. Stage copies before touching an
//! existing installation. Keep a digest for each file owned by a checkout.

use super::{absolute_path, canonical_project};
use easypp_core::{generated, ui};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};

const RECORD: &str = ".easypp-installed.json";
type Manifest = BTreeMap<PathBuf, (PathBuf, String)>;

pub struct Destination {
    prefix: Option<PathBuf>,
    staged: bool,
}

impl Destination {
    pub fn resolve(prefix: Option<&Path>) -> Result<Self, String> {
        let prefix = prefix.map(|p| absolute_path(p, "--prefix")).transpose()?;
        let Some(root) = std::env::var_os("DESTDIR").filter(|p| !p.is_empty()) else {
            return Ok(Self {
                prefix,
                staged: false,
            });
        };
        let mut root = absolute_path(Path::new(&root), "DESTDIR")?;
        if root.parent().is_none() {
            return Err("DESTDIR must point below the filesystem root".into());
        }
        // Strip the drive and root, keeping the prefix inside DESTDIR.
        if let Some(prefix) = prefix {
            for part in prefix.components() {
                if let Component::Normal(name) = part {
                    root.push(name);
                }
            }
        }
        Ok(Self {
            prefix: Some(root),
            staged: true,
        })
    }

    fn path(&self, root: &Path) -> PathBuf {
        self.prefix.clone().unwrap_or_else(|| root.join("install"))
    }

    #[cfg(not(target_os = "linux"))]
    pub(super) fn publish(
        &self,
        built: &easypp_build::builder::BuildResult<'_>,
        files: &BTreeMap<PathBuf, PathBuf>,
        metadata: &BTreeMap<PathBuf, String>,
        overwrite: bool,
        cancelled: &impl Fn() -> bool,
    ) -> Result<PathBuf, String> {
        let root = canonical_project(&built.plan.project().root)?;
        let prefix = self.path(&root);
        self.update(&root, files, metadata, overwrite, cancelled)
            .map_err(|e| format!("cannot install in {}: {e}", prefix.display()))?;
        Ok(prefix)
    }

    fn update(
        &self,
        root: &Path,
        files: &BTreeMap<PathBuf, PathBuf>,
        metadata: &BTreeMap<PathBuf, String>,
        overwrite: bool,
        cancelled: &impl Fn() -> bool,
    ) -> io::Result<usize> {
        let prefix = self.path(root);
        let uninstall = files.is_empty() && metadata.is_empty();
        if uninstall && !generated::directory_exists(&prefix)? {
            return Ok(0);
        }
        generated::ensure_directory(&prefix)?;
        let record = prefix.join(RECORD);
        let (mut manifest, original_record) = if !self.staged && regular_file(&record)? {
            // Parse and fingerprint the same bytes even if another checkout
            // updates the shared manifest during staging.
            let contents = generated::read_text(&record)?;
            let digest = generated::digest_file(contents.as_bytes())?;
            (serde_json::from_str(&contents)?, Some(digest))
        } else {
            (Manifest::new(), None)
        };
        let work = tempfile::tempdir_in(&prefix)?;
        let mut changes = Vec::new();
        let mut stage =
            |relative: &Path, write: &dyn Fn(&mut File) -> io::Result<()>| -> io::Result<()> {
                check_cancelled(cancelled)?;
                let target = destination(&prefix, relative)?;
                let exists = regular_file(&target)?;
                if exists && !overwrite {
                    return Err(io::Error::other(format!(
                        "{} already exists, pass --override to replace it",
                        target.display()
                    )));
                }
                let original = exists.then(|| generated::digest(&target)).transpose()?;
                let copy = work.path().join("new").join(relative);
                fs::create_dir_all(copy.parent().unwrap())?;
                // Two different project paths can alias on a case-insensitive volume.
                let mut file = File::create_new(&copy)?;
                write(&mut file)?;
                drop(file);
                let digest = generated::digest(&copy)?;
                if !self.staged {
                    manifest.insert(relative.to_owned(), (root.to_owned(), digest.clone()));
                }
                changes.push(Change {
                    target,
                    original,
                    replacement: Some((copy, digest)),
                });
                Ok(())
            };
        for (path, src) in files {
            stage(path, &|file| {
                let mut input = generated::open_regular(src)?;
                io::copy(&mut input, file)?;
                #[cfg(unix)]
                file.set_permissions(input.metadata()?.permissions())?;
                Ok(())
            })?;
        }
        for (path, text) in metadata {
            use std::io::Write;
            stage(path, &|file| file.write_all(text.as_bytes()))?;
        }

        // Prune obsolete, unchanged files only. User edits and files from
        // other projects sharing this prefix stay in place.
        if overwrite && !self.staged {
            let mut retired = Vec::new();
            for (relative, (owner, digest)) in &manifest {
                if root != owner || files.contains_key(relative) || metadata.contains_key(relative)
                {
                    continue;
                }
                // A preserved local edit is no longer ours to remove on a
                // subsequent uninstall, even if its contents change back.
                retired.push(relative.clone());
                let path = destination(&prefix, relative)?;
                if regular_file(&path)? {
                    if generated::digest(&path)? != *digest {
                        ui::warn(&format!("keeping modified file {}", path.display()));
                        continue;
                    }
                    changes.push(Change {
                        target: path,
                        original: Some(digest.clone()),
                        replacement: None,
                    });
                }
            }
            for key in retired {
                manifest.remove(&key);
            }
        }
        let count = changes.len();
        if !self.staged {
            let replacement = if manifest.is_empty() {
                None
            } else {
                let copy = work.path().join("manifest");
                serde_json::to_writer(File::create_new(&copy)?, &manifest)?;
                let digest = generated::digest(&copy)?;
                Some((copy, digest))
            };
            if original_record.is_some() || replacement.is_some() {
                changes.push(Change {
                    target: record,
                    original: original_record,
                    replacement,
                });
            }
        }
        publish(work, changes, cancelled)?;
        Ok(count)
    }
}

pub fn uninstall(
    root: &Path,
    destination: &Destination,
    _lock: &File,
    cancelled: impl Fn() -> bool,
) -> Result<(), String> {
    if destination.staged {
        return Err("unset DESTDIR to uninstall from an installed prefix".into());
    }
    let root = canonical_project(root)?;
    let prefix = destination.path(&root);
    let count = destination
        .update(&root, &BTreeMap::new(), &BTreeMap::new(), true, &cancelled)
        .map_err(|e| format!("cannot uninstall from {}: {e}", prefix.display()))?;
    ui::status(
        "Uninstalled",
        &format!("{count} file(s) from {}", prefix.display()),
    );
    Ok(())
}

fn destination(prefix: &Path, relative: &Path) -> io::Result<PathBuf> {
    if !["bin", "lib", "include", "share"]
        .iter()
        .any(|dir| relative.starts_with(dir))
        || !relative
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
    {
        return Err(io::Error::other(format!(
            "invalid installation path {}",
            relative.display()
        )));
    }
    let path = prefix.join(relative);
    generated::directory_exists(path.parent().unwrap())?;
    Ok(path)
}

fn regular_file(path: &Path) -> io::Result<bool> {
    let meta = match path.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        result => result?,
    };
    #[cfg(windows)]
    if generated::is_reparse_point(&meta) {
        return Err(io::Error::other(format!(
            "{} is a reparse point",
            path.display()
        )));
    }
    if !meta.is_file() {
        return Err(io::Error::other(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    Ok(true)
}

fn check_cancelled(cancelled: &impl Fn() -> bool) -> io::Result<()> {
    if cancelled() {
        return Err(io::Error::other("installation interrupted"));
    }
    Ok(())
}

struct Change {
    target: PathBuf,
    original: Option<String>,
    replacement: Option<(PathBuf, String)>,
}

// The work directory owns staged files and backups, including when a
// competing writer prevents a restore. Never replace a newly created file.
fn move_new(from: &Path, to: &Path) -> io::Result<()> {
    let mut file = tempfile::TempPath::try_from_path(from)?;
    file.disable_cleanup(true);
    file.persist_noclobber(to).map_err(|e| {
        io::Error::new(
            e.error.kind(),
            format!("cannot publish {}: {}", to.display(), e.error),
        )
    })
}

struct Undo {
    target: PathBuf,
    backup: Option<PathBuf>,
    installed: Option<String>,
}

fn move_existing(path: &Path, backup: &Path) -> io::Result<()> {
    if !regular_file(path)? {
        return Err(io::Error::other(format!(
            "{} disappeared during installation",
            path.display()
        )));
    }
    fs::rename(path, backup)
}

fn check_moved(path: &Path, expected: &str, target: &Path) -> io::Result<()> {
    if generated::digest(path)? != expected {
        return Err(io::Error::other(format!(
            "{} changed during installation",
            target.display()
        )));
    }
    Ok(())
}

impl Undo {
    fn restore(self, discarded: &Path) -> io::Result<()> {
        generated::ensure_directory(self.target.parent().unwrap())?;
        if let Some(expected) = self.installed {
            // Move first so an edit between a digest check and an unlink
            // cannot be discarded. Keep both versions on a conflict.
            move_existing(&self.target, discarded)?;
            if let Err(error) = check_moved(discarded, &expected, &self.target) {
                move_new(discarded, &self.target)?;
                return Err(error);
            }
        }
        if let Some(old) = self.backup {
            move_new(&old, &self.target)?;
        }
        Ok(())
    }
}

fn publish(
    work: tempfile::TempDir,
    changes: Vec<Change>,
    cancelled: &impl Fn() -> bool,
) -> io::Result<()> {
    let mut undo = Vec::new();
    let result = (|| {
        for Change {
            target,
            original,
            replacement,
        } in changes
        {
            check_cancelled(cancelled)?;
            generated::ensure_directory(target.parent().unwrap())?;
            let backup = if original.is_some() {
                let old = work.path().join(undo.len().to_string());
                move_existing(&target, &old)?;
                Some(old)
            } else {
                None
            };
            undo.push(Undo {
                target,
                backup,
                installed: None,
            });
            let step = undo.last_mut().unwrap();
            // Check the file actually moved, including obsolete files and the
            // manifest. A failed check must also put the moved file back.
            if let (Some(old), Some(expected)) = (&step.backup, original) {
                check_moved(old, &expected, &step.target)?;
            }
            if let Some((copy, digest)) = replacement {
                move_new(&copy, &step.target)?;
                step.installed = Some(digest);
            }
        }
        check_cancelled(cancelled)
    })();
    if let Err(error) = result {
        let mut failures = Vec::new();
        for (index, step) in undo.into_iter().enumerate().rev() {
            let discarded = work.path().join(format!("discard-{index}"));
            if let Err(cause) = step.restore(&discarded) {
                failures.push(cause.to_string());
            }
        }
        if !failures.is_empty() {
            return Err(io::Error::other(format!(
                "{error}. Rollback failed: {}. Backups kept in {}",
                failures.join(", "),
                work.keep().display()
            )));
        }
        return Err(error);
    }
    Ok(())
}

#[cfg(windows)]
pub(super) fn runtime_dlls(
    plan: &easypp_build::builder::BuildPlan<'_>,
    files: &mut BTreeMap<PathBuf, PathBuf>,
) -> Result<(), String> {
    use easypp_build::builder;
    use easypp_core::{process, source::Lang, toolchain};
    let mut compilers = Vec::new();
    for lang in [Lang::C, Lang::Cpp] {
        let driver = toolchain::host(lang);
        if let Some(path) = process::program_path(driver.program().as_ref())
            && let Some(bin) = path.parent()
        {
            compilers.push(bin.to_owned());
        }
    }
    // Match builder::link for each installed output. Tests and unrelated
    // targets must not supply search paths for this binary.
    let project = plan.project();
    let mut binaries = Vec::new();
    let mut add = |path, flags: &[String]| {
        let mut search = easypp_deps::system::dll_search_dirs(toolchain::link_flags());
        search.extend(easypp_deps::system::dll_search_dirs(flags));
        search.extend_from_slice(&compilers);
        binaries.push((path, search));
    };
    for program in &project.bins {
        add(
            builder::exe_path(plan.options(), program),
            &program.build.link_flags,
        );
    }
    if plan.options().shared {
        for name in super::package::libraries(project) {
            if let Some(path) = plan.library_artifact(name) {
                add(path, &project.libs[name].build.link_flags);
            }
        }
    }
    for dll in builder::runtime_dlls(&binaries)? {
        super::add_file(files, Path::new("bin").join(dll.file_name().unwrap()), dll)?;
    }
    Ok(())
}

#[cfg(all(test, not(miri)))]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    #[cfg(unix)]
    fn default_folder_is_runnable_after_relocation() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let source = root.join("program");
        fs::write(&source, "#!/bin/sh\ncat \"${0%/*}/../share/message\"\n").unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o755)).unwrap();
        let dest = Destination {
            prefix: None,
            staged: false,
        };
        dest.update(
            &root,
            &BTreeMap::from([(PathBuf::from("bin/app"), source.clone())]),
            &BTreeMap::from([(PathBuf::from("share/message"), "ready".into())]),
            false,
            &|| false,
        )
        .unwrap();
        fs::remove_file(source).unwrap();
        let moved = root.join("moved folder");
        fs::rename(root.join("install"), &moved).unwrap();
        let output = std::process::Command::new(moved.join("bin/app"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b"ready");
    }

    #[test]
    fn updates_and_uninstalls_only_owned_files() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let prefix = root.join("folder with spaces");
        assert!(Destination::resolve(Some(Path::new("relative"))).is_err());
        let dest = Destination {
            prefix: Some(prefix.clone()),
            staged: false,
        };
        let source = root.join("source");
        fs::write(&source, "a").unwrap();
        let mut files = BTreeMap::from([
            (PathBuf::from("bin/app"), source.clone()),
            (PathBuf::from("lib/obsolete"), source.clone()),
            (PathBuf::from("share/edited"), source.clone()),
        ]);
        let metadata = BTreeMap::from([(PathBuf::from("lib/pkgconfig/foo.pc"), "config".into())]);
        let install = |files: &BTreeMap<PathBuf, PathBuf>, overwrite| {
            dest.update(&root, files, &metadata, overwrite, &|| false)
        };
        install(&files, false).unwrap();
        fs::write(prefix.join("share/edited"), "keep").unwrap();
        fs::write(prefix.join("bin/unrelated"), "keep").unwrap();
        fs::write(&source, "b").unwrap();
        assert!(install(&files, false).is_err());
        assert_eq!(fs::read(prefix.join("bin/app")).unwrap(), b"a");
        files.retain(|name, _| name.starts_with("bin"));
        install(&files, true).unwrap();
        assert_eq!(fs::read(prefix.join("bin/app")).unwrap(), b"b");
        assert!(!prefix.join("lib/obsolete").exists());
        uninstall(&root, &dest, &File::open(&source).unwrap(), || false).unwrap();
        assert!(!prefix.join("bin/app").exists());
        assert!(!prefix.join("lib/pkgconfig/foo.pc").exists());
        assert_eq!(fs::read(prefix.join("bin/unrelated")).unwrap(), b"keep");
        assert_eq!(fs::read(prefix.join("share/edited")).unwrap(), b"keep");
    }

    #[test]
    fn uninstall_relinquishes_ownership_of_edited_files() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let dest = Destination {
            prefix: None,
            staged: false,
        };
        let target = root.join("install/share/message");
        let files = BTreeMap::new();
        let metadata = BTreeMap::from([(PathBuf::from("share/message"), "default".into())]);
        dest.update(&root, &files, &metadata, false, &|| false)
            .unwrap();
        fs::write(&target, "local edit").unwrap();
        let uninstall = || dest.update(&root, &files, &BTreeMap::new(), true, &|| false);
        assert_eq!(uninstall().unwrap(), 0);
        assert_eq!(fs::read(&target).unwrap(), b"local edit");

        // A later file matching the original bytes now belongs to the user.
        fs::write(&target, "default").unwrap();
        assert_eq!(uninstall().unwrap(), 0);
        assert_eq!(fs::read(target).unwrap(), b"default");
    }

    #[test]
    fn new_file_appearing_after_staging_is_never_replaced() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let dest = Destination {
            prefix: None,
            staged: false,
        };
        let target = root.join("install/share/message");
        let metadata = BTreeMap::from([(PathBuf::from("share/message"), "new".into())]);
        let staged = Cell::new(false);
        let result = dest.update(&root, &BTreeMap::new(), &metadata, false, &|| {
            if staged.replace(true) && !target.exists() {
                fs::create_dir_all(target.parent().unwrap()).unwrap();
                fs::write(&target, "other program").unwrap();
            }
            false
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&target).unwrap(), b"other program");
        assert!(!root.join("install").join(RECORD).exists());
    }

    #[test]
    fn uninstall_keeps_a_file_edited_after_the_manifest_check() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let dest = Destination {
            prefix: None,
            staged: false,
        };
        let target = root.join("install/share/message");
        let metadata = BTreeMap::from([(PathBuf::from("share/message"), "old".into())]);
        dest.update(&root, &BTreeMap::new(), &metadata, false, &|| false)
            .unwrap();
        let edited = Cell::new(false);
        let result = dest.update(&root, &BTreeMap::new(), &BTreeMap::new(), true, &|| {
            if !edited.replace(true) {
                fs::write(&target, "local edit").unwrap();
            }
            false
        });
        assert!(result.is_err());
        assert_eq!(fs::read(target).unwrap(), b"local edit");
        assert!(root.join("install").join(RECORD).exists());
    }

    #[test]
    fn concurrent_install_cannot_overwrite_a_newer_manifest() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let prefix = root.join("install");
        let dest = Destination {
            prefix: Some(prefix.clone()),
            staged: false,
        };
        let files = BTreeMap::new();
        let entry = |name| BTreeMap::from([(PathBuf::from(name), "data".to_owned())]);
        let second = root.join("second");
        dest.update(&second, &files, &entry("share/existing"), false, &|| false)
            .unwrap();
        let result = dest.update(&root, &files, &entry("share/first"), false, &|| {
            if prefix.join("share/first").is_file() {
                dest.update(&second, &files, &entry("share/second"), false, &|| false)
                    .unwrap();
            }
            false
        });
        assert!(result.unwrap_err().to_string().contains(RECORD));
        assert!(!prefix.join("share/first").exists());
        assert_eq!(fs::read(prefix.join("share/second")).unwrap(), b"data");
        // Both files from the other checkout must still be tracked.
        assert_eq!(
            dest.update(&second, &files, &BTreeMap::new(), true, &|| false)
                .unwrap(),
            2
        );
        assert!(!prefix.join("share/existing").exists());
        assert!(!prefix.join("share/second").exists());
    }

    #[test]
    fn interrupted_upgrade_keeps_post_publication_edits_and_backups() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let dest = Destination {
            prefix: None,
            staged: false,
        };
        let target = root.join("install/share/message");
        let install = |text: &str, cancel: &dyn Fn() -> bool| {
            let metadata = BTreeMap::from([(PathBuf::from("share/message"), text.to_owned())]);
            dest.update(&root, &BTreeMap::new(), &metadata, true, &cancel)
        };
        install("before", &|| false).unwrap();
        let error = install("after", &|| {
            if fs::read(&target).unwrap() == b"after" {
                fs::write(&target, "local edit").unwrap();
                return true;
            }
            false
        })
        .unwrap_err();
        assert_eq!(fs::read(&target).unwrap(), b"local edit");
        let error = error.to_string();
        let (_, backups) = error.split_once("Backups kept in ").unwrap();
        assert!(fs::read_dir(backups).unwrap().any(|entry| {
            fs::read(entry.unwrap().path()).is_ok_and(|bytes| bytes == b"before")
        }));
    }

    #[test]
    fn interrupted_publication_restores_previous_files() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let work = tempfile::tempdir_in(&root).unwrap();
        let old = root.join("app");
        let new = work.path().join("new");
        fs::write(&old, "previous").unwrap();
        fs::write(&new, "replacement").unwrap();
        let started = Cell::new(false);
        let cancelled = || started.replace(true);
        let change = Change {
            target: old.clone(),
            original: Some(generated::digest(&old).unwrap()),
            replacement: Some((new.clone(), generated::digest(&new).unwrap())),
        };
        assert!(publish(work, vec![change], &cancelled).is_err());
        assert_eq!(fs::read(old).unwrap(), b"previous");
        assert!(destination(&root, Path::new("share/../../outside")).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&root, root.join("lib")).unwrap();
            assert!(destination(&root, Path::new("lib/demo")).is_err());
        }
    }
}
