//! Project directories, root discovery, and the shared project lock.

use crate::{project_config, ui};
use std::collections::HashSet;
use std::fs::{self, File, Metadata, TryLockError};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use walkdir::{DirEntry, WalkDir};

pub const RUNTIME_DIR: &str = ".easypp-runtime";
pub const BUILD_DIR: &str = "build";
pub const FIRMWARE_DIR: &str = "src/firmware";
pub const KERNEL_DIR: &str = "src/kernel-module";
pub const LIBS_DIR: &str = "src/libs";
pub const BIN_DIR: &str = "src/bin";
pub const TESTS_DIR: &str = "src/tests";
pub const THIRDPARTY_DIR: &str = "src/thirdparty";

/// Handwritten project code, excluding vendored dependencies.
pub const PROJECT_DIRS: [&str; 5] = [BIN_DIR, LIBS_DIR, TESTS_DIR, KERNEL_DIR, FIRMWARE_DIR];

pub(crate) const LOCKED_PROJECTS: &str = "EASYPP_LOCKED_PROJECTS";

pub(crate) struct ProjectLock {
    pub file: File,
    pub ancestors: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum NameFilter {
    #[default]
    All,
    Exact(String),
    Contains(String),
}

impl NameFilter {
    pub fn matches(&self, name: &str) -> bool {
        match self {
            Self::All => true,
            Self::Exact(selected) => selected == name,
            Self::Contains(filter) => name.contains(filter),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ExecutableSelection {
    pub binaries: bool,
    pub tests: bool,
    pub filter: NameFilter,
}

impl ExecutableSelection {
    pub const ALL: Self = Self {
        binaries: true,
        tests: true,
        filter: NameFilter::All,
    };

    fn choices(&self) -> [(bool, &'static str); 2] {
        [(self.binaries, BIN_DIR), (self.tests, TESTS_DIR)]
    }

    /// Libraries are always in scope. For executables, match the top-level
    /// source file or directory even when given a source deep inside it.
    pub fn includes(&self, root: &Path, source: &Path) -> bool {
        for (enabled, dir) in self.choices() {
            let Ok(path) = source.strip_prefix(dir) else {
                continue;
            };
            if !enabled {
                return false;
            }
            if self.filter != NameFilter::All
                && let Some(entry) = path.iter().next()
            {
                return crate::source::executable_name(&root.join(dir).join(entry))
                    .is_none_or(|found| self.filter.matches(&found));
            }
        }
        true
    }

    pub fn directories(&self) -> impl Iterator<Item = &'static str> {
        self.choices()
            .into_iter()
            .filter_map(|(selected, dir)| selected.then_some(dir))
    }
}

/// Keep generated state consistent across commands. The root directory lock
/// survives `easypp clean` and covers the compilation database shared by profiles.
pub fn lock(root: &Path) -> Result<File, String> {
    Ok(lock_project(root)?.file)
}

pub(crate) fn lock_project(root: &Path) -> Result<ProjectLock, String> {
    let error = |e| format!("cannot lock project {}: {e}", root.display());
    #[cfg(unix)]
    let file = File::open(root).map_err(error)?;
    #[cfg(windows)]
    let file = crate::generated::open_lockfile(&root.join(".easypp.lock")).map_err(error)?;
    // A hook can close inherited descriptors and still be waiting for its
    // child. Pass the chain of locked projects through its environment too.
    #[cfg(unix)]
    let id = {
        use std::os::unix::fs::MetadataExt;
        let meta = file.metadata().map_err(error)?;
        format!("{}:{}", meta.dev(), meta.ino())
    };
    #[cfg(windows)]
    let id = {
        let mut hash = std::hash::DefaultHasher::new();
        root.canonicalize().map_err(error)?.hash(&mut hash);
        hash.finish().to_string()
    };
    #[cfg(target_os = "linux")]
    let file = crate::generated::FileLock::for_directory(file).map_err(error)?;
    let mut ancestors = std::env::var(LOCKED_PROJECTS).unwrap_or_default();
    match file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            if ancestors.split(',').any(|entry| entry == id) {
                return Err(format!(
                    "recursive easypp command in {} would wait for its parent. Build host tools in a separate project.",
                    root.display()
                ));
            }
            ui::status("Waiting", "for another easypp operation in this project");
            file.lock().map_err(error)?;
        }
        Err(TryLockError::Error(e)) => return Err(error(e)),
    }
    if !ancestors.is_empty() {
        ancestors.push(',');
    }
    ancestors.push_str(&id);
    #[cfg(target_os = "linux")]
    let file = file.into_file();
    Ok(ProjectLock { file, ancestors })
}

/// Walks up from `start` to the first folder that looks like a project.
pub fn find_root(start: &Path) -> Result<PathBuf, String> {
    for dir in start.ancestors() {
        if PROJECT_DIRS.iter().any(|d| dir.join(d).is_dir()) {
            return Ok(dir.to_path_buf());
        }
    }
    Err("no project found here or in any parent folder (expected src/bin, src/libs, src/tests, src/kernel-module or src/firmware).\n       \
         Create one with `easypp new <name>`."
        .into())
}

pub fn is_hidden(name: &std::ffi::OsStr) -> bool {
    name.as_encoded_bytes().starts_with(b".")
}

/// Direct children of `dir`, sorted, skipping hidden entries. Empty if `dir` is missing.
pub fn sorted_entries(dir: &Path) -> Vec<PathBuf> {
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<PathBuf> = read
        .filter_map(|e| e.ok())
        .filter(|e| !is_hidden(&e.file_name()))
        .map(|e| e.path())
        .collect();
    entries.sort();
    entries
}

// Follow source aliases, detecting cycles only on the current ancestry chain.
fn entries(dir: &Path, hidden: bool) -> impl Iterator<Item = walkdir::Result<DirEntry>> + use<> {
    WalkDir::new(dir)
        .min_depth(1)
        .follow_links(true)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(move |e| hidden || !is_hidden(e.file_name()))
}

/// Return visible non-directory entries, preserving traversal errors for
/// callers that need a complete record of the tree.
pub fn walk_checked(dir: &Path) -> impl Iterator<Item = std::io::Result<PathBuf>> + use<> {
    entries(dir, false).filter_map(|entry| match entry {
        Ok(entry) => (!entry.file_type().is_dir()).then(|| Ok(entry.into_path())),
        // WalkDir resolves symlinks before filter_entry sees their names.
        Err(e) if e.path().and_then(Path::file_name).is_some_and(is_hidden) => None,
        Err(e) => Some(Err(std::io::Error::other(e))),
    })
}

fn files(dir: &Path, hidden: bool) -> impl Iterator<Item = DirEntry> + use<> {
    entries(dir, hidden)
        .flatten()
        .filter(|e| e.file_type().is_file())
}

/// Visible files under `dir`, recursively, sorted.
pub fn walk(dir: &Path) -> Vec<PathBuf> {
    files(dir, false).map(DirEntry::into_path).collect()
}

/// Project-relative files for source tools that may edit them in place.
/// Unlike build discovery, never follow aliases into a dependency or SDK.
pub fn project_files<'a>(
    root: &'a Path,
    exclude: &'a [project_config::SourcePattern],
) -> impl Iterator<Item = std::io::Result<PathBuf>> + 'a {
    WalkDir::new(root.join("src"))
        .follow_root_links(false)
        .min_depth(1)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(move |entry| {
            let relative = entry.path().strip_prefix(root).unwrap();
            !is_hidden(entry.file_name())
                && (entry.depth() != 1 || PROJECT_DIRS.iter().any(|dir| relative == Path::new(dir)))
                && !project_config::excluded(exclude, relative)
        })
        .filter_map(move |entry| match entry {
            Ok(entry) => entry
                .file_type()
                .is_file()
                .then(|| Ok(entry.path().strip_prefix(root).unwrap().to_path_buf())),
            Err(error) => Some(Err(error.into())),
        })
}

/// Visit files under `dir`, including hidden entries, in sorted order.
pub fn walk_all(dir: &Path, mut visit: impl FnMut(PathBuf, Metadata)) {
    for entry in files(dir, true) {
        if let Ok(metadata) = entry.metadata() {
            visit(entry.into_path(), metadata);
        }
    }
}

/// Include directory additions and removals in a search-path fingerprint.
pub fn hash_directory_tree(root: &Path, key: &mut impl Hasher) {
    let mut pending = vec![root.to_path_buf()];
    let mut seen = HashSet::new();
    while let Some(path) = pending.pop() {
        let Ok(resolved) = path.canonicalize() else {
            continue;
        };
        resolved.hash(key);
        if !seen.insert(resolved) {
            continue;
        }
        crate::process::file_stamp(Some(&path)).hash(key);
        let mut subdirs: Vec<_> = fs::read_dir(path)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| {
                entry
                    .file_type()
                    .is_ok_and(|kind| kind.is_dir() || (kind.is_symlink() && entry.path().is_dir()))
            })
            .map(|entry| entry.path())
            .collect();
        subdirs.sort_unstable();
        pending.extend(subdirs);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    #[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
    fn skips_directory_cycles_and_keeps_noncyclic_aliases() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("project");
        let sources = root.join("sources");
        let external = fixture.path().join("external");
        fs::create_dir_all(&sources).unwrap();
        fs::create_dir(&external).unwrap();
        fs::write(sources.join("test.cpp"), "").unwrap();
        fs::write(external.join("test.hpp"), "").unwrap();
        fs::write(sources.join(".hidden"), "").unwrap();
        symlink(&root, sources.join("parent")).unwrap();
        symlink(&external, root.join("alias")).unwrap();

        let mut watched = Vec::new();
        walk_all(&root, |file, _| watched.push(file));
        assert_eq!(
            watched,
            [
                root.join("alias/test.hpp"),
                sources.join(".hidden"),
                sources.join("test.cpp")
            ]
        );
        assert_eq!(
            walk(&root),
            [root.join("alias/test.hpp"), sources.join("test.cpp")]
        );
    }
}
