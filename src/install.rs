//! Installs build artifacts and shared data into a local prefix.
use easypp_build::{builder, project::Project};
use easypp_core::{layout::LIBS_DIR, options::Options, ui};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

mod transaction;
use transaction::{Payload, install_into, permission_blocked, uninstall_from};

const LAUNCHER: &str = include_str!("launch.sh");
const SYSTEM_PREFIX: &str = "/usr/local";

fn home_prefix() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .map(|path| path.join("easypp"))
}

pub(crate) enum Destination {
    Default,
    Explicit(PathBuf),
    Staged { root: PathBuf, prefix: PathBuf },
}

impl Destination {
    pub(crate) fn resolve(prefix: Option<&Path>) -> Result<Self, String> {
        let prefix = prefix
            .map(|path| absolute_path(path, "--prefix"))
            .transpose()?;
        let Some(root) = std::env::var_os("DESTDIR").filter(|value| !value.is_empty()) else {
            return Ok(prefix.map_or(Self::Default, Self::Explicit));
        };
        let root = absolute_path(Path::new(&root), "DESTDIR")?;
        if root == Path::new("/") {
            return Err("DESTDIR must name a staging directory below /".into());
        }
        let prefix = prefix.as_deref().unwrap_or(Path::new(SYSTEM_PREFIX));
        Ok(Self::Staged {
            root,
            prefix: prefix.strip_prefix("/").unwrap().to_path_buf(),
        })
    }

    fn managed_prefixes(&self) -> impl Iterator<Item = PathBuf> {
        match self {
            Self::Default => [Some(PathBuf::from(SYSTEM_PREFIX)), home_prefix()],
            Self::Explicit(prefix) => [Some(prefix.clone()), None],
            Self::Staged { .. } => [None, None],
        }
        .into_iter()
        .flatten()
    }

    pub(crate) fn recover_pending(&self) -> Result<(), String> {
        if let Self::Staged { root, prefix } = self {
            return transaction::recover_staged(root, prefix).map_err(|e| {
                format!(
                    "cannot recover installation in {}: {e}",
                    root.join(prefix).display()
                )
            });
        }
        for prefix in self.managed_prefixes() {
            transaction::recover_pending(&prefix)
                .map_err(|e| format!("cannot recover installation in {}: {e}", prefix.display()))?;
        }
        Ok(())
    }
}

fn absolute_path(path: &Path, name: &str) -> Result<PathBuf, String> {
    if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return Err(format!("{name} must be an absolute path without '..'"));
    }
    Ok(path.components().collect())
}

fn interrupt_flag() -> Result<Arc<AtomicBool>, String> {
    let interrupted = Arc::new(AtomicBool::new(false));
    let signal = Arc::clone(&interrupted);
    ctrlc::set_handler(move || signal.store(true, Ordering::Relaxed))
        .map_err(|e| format!("cannot handle installation interruption: {e}"))?;
    Ok(interrupted)
}

pub fn run(
    project: &Project,
    opts: &Options,
    destination: &Destination,
    overwrite: bool,
) -> Result<(), String> {
    let programs: Vec<_> = project.bins.iter().collect();
    crate::build_project(project, opts, &programs, builder::Libraries::All)?;

    let root = canonical_project(&project.root)?;
    let mut files = BTreeMap::new();
    for program in programs {
        files.insert(
            Path::new("bin").join(&program.name),
            builder::exe_path(opts, program),
        );
    }
    for name in project.libs.keys() {
        let path = builder::library_path(opts, name);
        if path.is_file() {
            files.insert(Path::new("lib").join(path.file_name().unwrap()), path);
        }
    }
    library_headers(project, &root, &mut files)?;
    let data = Path::new("data");
    if fs::symlink_metadata(data).is_ok_and(|metadata| !metadata.is_dir()) {
        return Err("data/ must be a directory".into());
    }
    let mut add_data = |source: PathBuf, destination: PathBuf| {
        if let Some(other) = files.insert(destination.clone(), source.clone()) {
            return Err(format!(
                "{} and {} would both install as {}",
                other.display(),
                source.display(),
                destination.display()
            ));
        }
        Ok(())
    };
    walk(data, true, &mut |path, kind| {
        if !kind.is_file() {
            return Err(format!(
                "cannot install {}: expected a regular file",
                path.display()
            ));
        }
        let relative = path.strip_prefix("data").unwrap();
        add_data(path.to_path_buf(), data_destination(relative))
    })?;
    let generated = builder::generated_share(opts);
    for catalog in &project.gettext {
        let destination = Path::new("share").join(catalog.destination());
        let source = generated.join(catalog.destination());
        add_data(source, destination)?;
    }
    if files.is_empty() {
        return Err("there are no programs, libraries, headers, or data files to install".into());
    }

    let owner = rustix::process::getuid().as_raw();
    let interrupted = interrupt_flag()?;
    let cancelled = || interrupted.load(Ordering::Relaxed);

    let system = Path::new(SYSTEM_PREFIX);
    let payloads = || {
        files
            .iter()
            .map(|(dest, src)| (dest.as_path(), Payload::File(src)))
    };
    let prefix = match destination {
        Destination::Default => {
            match install_into(system, &root, payloads(), owner, overwrite, &cancelled) {
                Ok(()) => system.to_path_buf(),
                Err(e) if permission_blocked(&e) => {
                    ui::warn(&format!("{e}; installing in ~/easypp"));
                    let prefix = home_prefix()
                        .ok_or("set HOME to an absolute path to install in ~/easypp")?;
                    install_into(
                        &prefix,
                        &root,
                        payloads().chain([(Path::new("launch.sh"), Payload::Launcher)]),
                        owner,
                        overwrite,
                        &cancelled,
                    )
                    .map_err(|e| e.to_string())?;
                    if !project.bins.is_empty() {
                        ui::help(
                            "run ~/easypp/launch.sh (pass a program name if you have installed several)",
                        );
                    }
                    prefix
                }
                Err(e) => return Err(e.to_string()),
            }
        }
        Destination::Explicit(prefix) => {
            install_into(prefix, &root, payloads(), owner, overwrite, &cancelled)
                .map_err(|e| e.to_string())?;
            prefix.clone()
        }
        Destination::Staged { root, prefix } => {
            transaction::stage_into(root, prefix, payloads(), owner, overwrite, &cancelled)
                .map_err(|e| e.to_string())?;
            root.join(prefix)
        }
    };
    ui::status(
        "Installed",
        &format!("{} file(s) to {}", files.len(), prefix.display()),
    );
    Ok(())
}

pub fn uninstall(root: &Path, destination: &Destination) -> Result<(), String> {
    if matches!(destination, Destination::Staged { .. }) {
        return Err("easypp uninstall requires an installed prefix. DESTDIR selects a packaging staging tree.".into());
    }
    let root = canonical_project(root)?;
    let owner = rustix::process::getuid().as_raw();
    let interrupted = interrupt_flag()?;
    let cancelled = || interrupted.load(Ordering::Relaxed);
    let mut found = false;
    for prefix in destination.managed_prefixes() {
        let removal = uninstall_from(&prefix, &root, owner, &cancelled)
            .map_err(|e| format!("cannot uninstall from {}: {e}", prefix.display()))?;
        if let Some(count) = removal {
            found = true;
            ui::status(
                "Uninstalled",
                &format!("{} file(s) from {}", count.removed, prefix.display()),
            );
            if count.preserved > 0 {
                ui::warn(&format!(
                    "kept {} changed or protected file(s) in {}",
                    count.preserved,
                    prefix.display(),
                ));
            }
        }
    }
    if !found {
        ui::status("Uninstall", "no installation recorded for this project");
    }
    Ok(())
}

fn canonical_project(root: &Path) -> Result<PathBuf, String> {
    root.canonicalize()
        .map_err(|e| format!("cannot resolve project directory {}: {e}", root.display()))
}

fn library_headers(
    project: &Project,
    root: &Path,
    files: &mut BTreeMap<PathBuf, PathBuf>,
) -> Result<(), String> {
    for library in project.libs.values().filter(|library| !library.third_party) {
        let directory = root.join(&library.dir);
        let resolved = directory.canonicalize().map_err(|e| {
            format!(
                "cannot resolve library directory {}: {e}",
                directory.display()
            )
        })?;
        if resolved != directory {
            continue;
        }
        walk(&library.dir, false, &mut |path, kind| {
            if kind.is_file() && is_installable_header(path) {
                let relative = path.strip_prefix(LIBS_DIR).unwrap();
                files.insert(Path::new("include").join(relative), path.to_path_buf());
            }
            Ok(())
        })?;
        for (relative, path) in project.generated_files(&library.dir) {
            if is_installable_header(path) {
                let destination = Path::new("include").join(&library.name).join(relative);
                if files.contains_key(&destination) {
                    return Err(format!(
                        "multiple headers would install to {}",
                        destination.display()
                    ));
                }
                files.insert(destination, path.to_path_buf());
            }
        }
    }
    Ok(())
}

fn is_installable_header(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "h" | "hh" | "hpp" | "hxx" | "h++" | "cuh" | "inc" | "inl" | "ipp" | "tcc" | "tpp"
            )
        })
}

/// A data/ directory mirrors share/. Recognize conventional top-level desktop
/// metadata and KDE's size-apps-name image filenames as well.
fn data_destination(path: &Path) -> PathBuf {
    let share = Path::new("share");
    if path.components().count() == 1
        && let Some(name) = path.to_str()
    {
        if name.ends_with(".desktop") {
            return share.join("applications").join(path);
        }
        if name.ends_with(".metainfo.xml") || name.ends_with(".appdata.xml") {
            return share.join("metainfo").join(path);
        }
        if let Some((size, icon)) = name.split_once("-apps-")
            && size.parse::<u32>().is_ok_and(|n| n > 0)
            && icon.ends_with(".png")
        {
            return share
                .join("icons/hicolor")
                .join(format!("{size}x{size}/apps"))
                .join(icon);
        }
    }
    share.join(path)
}

fn walk(
    dir: &Path,
    include_hidden: bool,
    visit: &mut impl FnMut(&Path, fs::FileType) -> Result<(), String>,
) -> Result<(), String> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && dir == Path::new("data") => {
            return Ok(());
        }
        Err(e) => return Err(format!("cannot read {}: {e}", dir.display())),
    };
    for entry in entries {
        let entry = entry.map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
        if !include_hidden && entry.file_name().as_encoded_bytes().starts_with(b".") {
            continue;
        }
        let path = entry.path();
        let kind = entry
            .file_type()
            .map_err(|e| format!("cannot inspect {}: {e}", path.display()))?;
        if kind.is_dir() {
            walk(&path, include_hidden, visit)?;
        } else {
            visit(&path, kind)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    #[cfg_attr(miri, ignore = "runs the installed shell launcher")]
    fn installs_launchable_files_and_xdg_data() {
        let dir = std::env::temp_dir().join(format!("easypp-install-test-{}", std::process::id()));
        let prefix = dir.join("home with spaces/easypp");
        fs::create_dir_all(&dir).unwrap();
        let program = dir.join("program");
        fs::write(
            &program,
            "#!/bin/sh\nprintf '%s\\n' \"$1\"\nIFS=: read -r share rest <<EOF\n$XDG_DATA_DIRS\nEOF\ncat \"$share/demo/asset\"\n",
        ).unwrap();
        let asset = dir.join("asset");
        fs::write(&asset, "installed data\n").unwrap();
        let files = [
            (Path::new("bin/demo"), Payload::File(&program)),
            (Path::new("share/demo/asset"), Payload::File(&asset)),
            (Path::new("launch.sh"), Payload::Launcher),
        ];
        install_into(
            &prefix,
            &dir,
            files.into_iter(),
            rustix::process::getuid().as_raw(),
            false,
            &|| false,
        )
        .unwrap();
        let output = Command::new(prefix.join("launch.sh"))
            .args(["demo", "argument with spaces"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output);
        assert_eq!(output.stdout, b"argument with spaces\ninstalled data\n");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
    fn installation_does_not_follow_directory_symlinks() {
        use std::os::unix::fs::symlink;

        let dir = std::env::temp_dir().join(format!("easypp-install-links-{}", std::process::id()));
        let prefix = dir.join("install");
        let outside = dir.join("outside");
        fs::create_dir_all(prefix.join("bin")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(prefix.join("bin/demo"), "original command").unwrap();
        fs::write(outside.join("notes"), "keep these notes").unwrap();
        symlink(&outside, prefix.join("share")).unwrap();
        let source = dir.join("new");
        fs::write(&source, "new contents").unwrap();
        let files = [
            (Path::new("bin/demo"), Payload::File(&source)),
            (Path::new("share/notes"), Payload::File(&source)),
        ];
        assert!(
            install_into(
                &prefix,
                &dir,
                files.into_iter(),
                rustix::process::getuid().as_raw(),
                true,
                &|| false
            )
            .is_err()
        );
        assert_eq!(
            fs::read_to_string(outside.join("notes")).unwrap(),
            "keep these notes"
        );
        assert_eq!(
            fs::read_to_string(prefix.join("bin/demo")).unwrap(),
            "original command"
        );
        assert_eq!(fs::read_dir(prefix.join("bin")).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn maps_desktop_assets_into_xdg_directories() {
        for (input, output) in [
            ("demo.desktop", "share/applications/demo.desktop"),
            ("demo.appdata.xml", "share/metainfo/demo.appdata.xml"),
            (
                "32-apps-demo.png",
                "share/icons/hicolor/32x32/apps/demo.png",
            ),
            (
                "demo/themes/classic.desktop",
                "share/demo/themes/classic.desktop",
            ),
        ] {
            assert_eq!(data_destination(Path::new(input)), Path::new(output));
        }
    }
}
