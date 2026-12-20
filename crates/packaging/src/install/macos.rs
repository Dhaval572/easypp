//! Make private SDK dylibs relocatable before the folder installer records
//! digests. Only temporary copies are ever changed or signed.

use easypp_build::builder::MachOPaths;
use easypp_core::ui;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

fn system(path: &Path) -> bool {
    path.starts_with("/usr/lib")
        || path.starts_with("/System")
        || path.starts_with("/Library/Apple")
}

fn expand(path: &Path, loader: &Path, bin: &Path) -> PathBuf {
    if let Ok(tail) = path.strip_prefix("@loader_path") {
        loader.join(tail)
    } else if let Ok(tail) = path.strip_prefix("@executable_path") {
        bin.join(tail)
    } else {
        path.to_owned()
    }
}

fn resolve(
    import: &Path,
    loader: &Path,
    bin: &Path,
    rpaths: &[PathBuf],
    search: &[PathBuf],
) -> Result<Option<PathBuf>, String> {
    let Ok(tail) = import.strip_prefix("@rpath") else {
        let path = expand(import, loader, bin);
        return Ok(path.is_file().then_some(path));
    };
    let dirs = rpaths
        .iter()
        .chain(search)
        .map(PathBuf::as_path)
        .chain([loader]);
    for dir in dirs {
        let path = dir.join(tail);
        if path.is_file() {
            return Ok(Some(path));
        }
        // Some SDKs only ship the linker filename. Require its embedded
        // install name to match before using it as a versioned runtime file.
        let mut stem = path.with_extension("");
        while stem
            .extension()
            .is_some_and(|s| s.as_encoded_bytes().iter().all(u8::is_ascii_digit))
        {
            let candidate = stem.with_extension("dylib");
            if candidate.is_file()
                && MachOPaths::read(&candidate)?
                    .ids
                    .iter()
                    .any(|id| id == import)
            {
                return Ok(Some(candidate));
            }
            stem.set_extension("");
        }
    }
    Ok(None)
}

/// Follow the load commands of programs and project dylibs, including the
/// dependencies of newly discovered SDK libraries. Keep the original paths
/// until resolution finishes, so cycles and conflicting basenames are visible.
pub(super) fn prepare(
    files: &mut BTreeMap<PathBuf, PathBuf>,
    search: &[PathBuf],
    bin: &Path,
) -> Result<Option<tempfile::TempDir>, String> {
    let project: BTreeSet<_> = files
        .keys()
        .filter(|p| p.starts_with("bin") || p.extension().is_some_and(|s| s == "dylib"))
        .cloned()
        .collect();
    let mut pending: Vec<_> = project
        .iter()
        .map(|path| (path.clone(), Vec::new()))
        .collect();
    let mut edits = Vec::new();
    while let Some((dest, inherited)) = pending.pop() {
        let source = files[&dest].clone();
        let paths = MachOPaths::read(&source)?;
        let program = dest.starts_with("bin");
        let loader = source.parent().unwrap();
        // A child can use a run path declared by its caller. Expand each
        // @loader_path relative to the image that declared it.
        let run_paths: Vec<_> = paths
            .rpaths
            .iter()
            .map(|path| expand(path, loader, bin))
            .chain(inherited)
            .collect();
        let mut tool = Command::new(if cfg!(target_os = "macos") {
            "/usr/bin/install_name_tool"
        } else {
            "llvm-install-name-tool"
        });
        if !project.contains(&dest) {
            if paths.ids.is_empty() {
                return Err(format!("{} is not a Mach-O dylib", source.display()));
            }
            let id = Path::new("@rpath").join(dest.file_name().unwrap());
            if paths.ids.iter().any(|old| *old != id) {
                tool.arg("-id").arg(id);
            }
        }
        let mut uses_rpath = false;
        let mut copied_from = BTreeSet::new();
        for import in &paths.imports {
            if system(import) || !import.extension().is_some_and(|s| s == "dylib") {
                uses_rpath |= import.starts_with("@rpath");
                continue;
            }
            let name = import.file_name().unwrap();
            let target = Path::new("lib").join(name);
            if project.contains(&target) && import == &Path::new("@rpath").join(name) {
                uses_rpath = true;
                continue;
            }
            let Some(found) = resolve(import, loader, bin, &run_paths, search)? else {
                ui::warn(&format!(
                    "{} needs {}, which could not be located for installation",
                    source.display(),
                    import.display()
                ));
                uses_rpath |= import.starts_with("@rpath");
                continue;
            };
            let original_dir = found.parent().unwrap().to_owned();
            let found = found
                .canonicalize()
                .map_err(|e| format!("cannot resolve {}: {e}", found.display()))?;
            if system(&found) {
                uses_rpath |= import.starts_with("@rpath");
                continue;
            }
            copied_from.insert(original_dir);
            if let Some(previous) = files.get(&target) {
                if previous
                    .canonicalize()
                    .map_err(|e| format!("cannot resolve {}: {e}", previous.display()))?
                    != found
                {
                    return Err(format!(
                        "{} and {} would both install as {}",
                        previous.display(),
                        found.display(),
                        target.display()
                    ));
                }
            } else {
                files.insert(target.clone(), found);
                pending.push((target, run_paths.clone()));
            }
            let base = if program {
                "@loader_path/../lib"
            } else {
                "@loader_path"
            };
            let relative = Path::new(base).join(name);
            if import != &relative {
                tool.arg("-change").arg(import).arg(relative);
            }
        }
        if !uses_rpath {
            for path in &paths.rpaths {
                if path.is_absolute() && copied_from.contains(path) {
                    tool.arg("-delete_rpath").arg(path);
                }
            }
        }
        if tool.get_args().len() > 0 {
            edits.push((dest, tool));
        }
    }

    if edits.is_empty() {
        return Ok(None);
    }
    let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
    for (dest, mut tool) in edits {
        let path = scratch.path().join(&dest);
        let source = &files[&dest];
        let mode = fs::metadata(source)
            .map_err(|e| format!("cannot inspect {}: {e}", source.display()))?
            .permissions()
            .mode()
            & 0o777;
        fs::create_dir_all(path.parent().unwrap())
            .and_then(|()| fs::copy(source, &path))
            .and_then(|_| fs::set_permissions(&path, fs::Permissions::from_mode(mode | 0o200)))
            .map_err(|e| format!("cannot stage {}: {e}", source.display()))?;
        run(&mut tool, &path)?;
        // Changing Mach-O load commands invalidates the existing signature.
        #[cfg(target_os = "macos")]
        run(
            Command::new("/usr/bin/codesign").args(["--force", "--sign", "-"]),
            &path,
        )?;
        fs::set_permissions(&path, fs::Permissions::from_mode(mode))
            .map_err(|e| format!("cannot restore permissions on {}: {e}", path.display()))?;
        files.insert(dest, path);
    }
    Ok(Some(scratch))
}

fn run(tool: &mut Command, path: &Path) -> Result<(), String> {
    let program = tool.get_program().to_owned();
    let output = tool
        .arg(path)
        .output()
        .map_err(|e| format!("cannot run {program:?}: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "{program:?} failed for {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
