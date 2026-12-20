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
        let mut manifest: Manifest = if !self.staged && regular_file(&record)? {
            serde_json::from_reader(File::open(&record)?)?
        } else {
            Manifest::new()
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
                let copy = work.path().join("new").join(relative);
                fs::create_dir_all(copy.parent().unwrap())?;
                // Two different project paths can alias on a case-insensitive volume.
                let mut file = File::create_new(&copy)?;
                write(&mut file)?;
                drop(file);
                if !self.staged {
                    manifest.insert(
                        relative.to_owned(),
                        (root.to_owned(), generated::digest(&copy)?),
                    );
                }
                changes.push((target, Some(copy)));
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
                let path = destination(&prefix, relative)?;
                if regular_file(&path)? {
                    if generated::digest(&path)? != *digest {
                        ui::warn(&format!("keeping modified file {}", path.display()));
                        continue;
                    }
                    changes.push((path, None));
                }
                retired.push(relative.clone());
            }
            for key in retired {
                manifest.remove(&key);
            }
        }
        let count = changes.len();
        if !self.staged {
            if manifest.is_empty() {
                if regular_file(&record)? {
                    changes.push((record, None));
                }
            } else {
                let copy = work.path().join("manifest");
                serde_json::to_writer(File::create_new(&copy)?, &manifest)?;
                changes.push((record, Some(copy)));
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

fn publish(
    work: tempfile::TempDir,
    changes: Vec<(PathBuf, Option<PathBuf>)>,
    cancelled: &impl Fn() -> bool,
) -> io::Result<()> {
    let mut undo = Vec::new();
    let result = (|| {
        for (path, copy) in changes {
            check_cancelled(cancelled)?;
            generated::ensure_directory(path.parent().unwrap())?;
            let backup = if regular_file(&path)? {
                let old = work.path().join(undo.len().to_string());
                fs::rename(&path, &old)?;
                Some(old)
            } else {
                None
            };
            undo.push((path.clone(), backup));
            if let Some(copy) = copy {
                fs::rename(copy, &path)?;
            }
        }
        check_cancelled(cancelled)
    })();
    if let Err(error) = result {
        let mut restored = true;
        for (path, backup) in undo.into_iter().rev() {
            if let Some(old) = backup {
                restored &= fs::rename(old, path).is_ok();
            } else if let Err(e) = generated::remove_file(&path) {
                restored &= e.kind() == ErrorKind::NotFound;
            }
        }
        if !restored {
            return Err(io::Error::other(format!(
                "{error}. Backups kept in {}",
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
        let mut search = Vec::new();
        for dir in [toolchain::link_flags(), flags]
            .into_iter()
            .flat_map(easypp_deps::system::library_search_dirs)
        {
            if let Some(prefix) = dir
                .parent()
                .filter(|_| dir.ends_with("lib") || dir.ends_with("lib64"))
            {
                search.push(prefix.join("bin"));
            }
            search.push(dir.to_owned());
        }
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
        assert!(publish(work, vec![(old.clone(), Some(new))], &cancelled).is_err());
        assert_eq!(fs::read(old).unwrap(), b"previous");
        assert!(destination(&root, Path::new("share/../../outside")).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&root, root.join("lib")).unwrap();
            assert!(destination(&root, Path::new("lib/demo")).is_err());
        }
    }
}
