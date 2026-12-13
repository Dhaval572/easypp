//! Installs build artifacts and shared data into a local prefix.
use crate::{export, package};
use easypp_build::{
    builder,
    project::{Library, Project},
};
use easypp_core::{options::Options, source::Lang, ui};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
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
    version: Option<&str>,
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
    let packages = package::libraries(project);
    library_headers(project, opts, &packages, &mut files)?;
    let metadata = library_metadata(project, opts, &packages, &mut files, version)?;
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
    if files.is_empty() && metadata.is_empty() {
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
            .chain(
                metadata
                    .iter()
                    .map(|(dest, text)| (dest.as_path(), Payload::Text(text))),
            )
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
        &format!(
            "{} file(s) to {}",
            files.len() + metadata.len(),
            prefix.display()
        ),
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
    opts: &Options,
    packages: &BTreeSet<&str>,
    files: &mut BTreeMap<PathBuf, PathBuf>,
) -> Result<(), String> {
    for &name in packages {
        let library = &project.libs[name];
        for (relative, path) in package::headers(project, library)? {
            files.insert(Path::new("include").join(relative), path);
        }
        let include = Path::new("include").join(if library.third_party {
            package::include_subdir(library)
        } else {
            name.into()
        });
        for (relative, header) in builder::generated_binding_headers(opts, library) {
            let destination = include.join(relative);
            if files.insert(destination.clone(), header).is_some() {
                return Err(format!(
                    "multiple headers would install to {}",
                    destination.display()
                ));
            }
        }
        for (relative, path) in project.generated_files(&library.dir) {
            if package::is_header(path) {
                let destination = Path::new("include").join(name).join(relative);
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

fn library_metadata(
    project: &Project,
    opts: &Options,
    packages: &BTreeSet<&str>,
    files: &mut BTreeMap<PathBuf, PathBuf>,
    version: Option<&str>,
) -> Result<BTreeMap<PathBuf, String>, String> {
    let mut metadata = BTreeMap::new();
    let Some(first) = packages.first() else {
        return Ok(metadata);
    };
    let namespace = package::project_name(project);
    let mut config = format!("if(TARGET {namespace}::{first})\n  return()\nendif()\n");
    package::cmake_dependencies(
        &mut config,
        packages.iter().map(|&name| &project.libs[name]),
    );
    let _ = writeln!(
        config,
        "get_filename_component(_easypp_prefix \"${{CMAKE_CURRENT_LIST_DIR}}/../../..\" ABSOLUTE)"
    );
    let system = package::native_system(project, packages, opts.cross.as_ref());
    for name in project
        .lib_order
        .iter()
        .map(String::as_str)
        .filter(|name| packages.contains(name))
    {
        let lib = &project.libs[name];
        export::validate_package(lib)?;
        let artifact = builder::library_path(opts, name);
        let artifact = artifact.file_name().unwrap().to_str().unwrap();
        let artifact = files
            .contains_key(&Path::new("lib").join(artifact))
            .then_some(artifact);
        let include = Path::new("include").join(if lib.third_party {
            package::include_subdir(lib)
        } else {
            name.into()
        });
        let has_headers = files.keys().any(|path| path.starts_with(&include));
        let modules = install_modules(project, lib, &include, files)?;
        let sanitizer = if artifact.is_some() && opts.sanitizers() {
            package::SANITIZER_LINK_FLAG
        } else {
            ""
        };
        let link = format!("-l{name}");
        let pc = package::pkg_config(
            project,
            lib,
            system.as_ref(),
            "prefix=${pcfiledir}/../..\nlibdir=${prefix}/lib\nincludedir=${prefix}/include",
            version,
            artifact.is_some().then_some(link.as_str()),
            sanitizer,
        );
        metadata.insert(Path::new("lib/pkgconfig").join(format!("{name}.pc")), pc);
        config.push_str(&installed_target(
            &namespace,
            lib,
            artifact,
            opts,
            has_headers,
            &include,
            &modules,
        ));
    }
    let _ = writeln!(config, "unset(_easypp_prefix)");
    let cmake_dir = Path::new("lib/cmake").join(&namespace);
    metadata.insert(cmake_dir.join(format!("{namespace}Config.cmake")), config);
    if let Some(version) = version {
        metadata.insert(
            cmake_dir.join(format!("{namespace}ConfigVersion.cmake")),
            package::cmake_version_file(version),
        );
    }
    Ok(metadata)
}

fn install_modules(
    project: &Project,
    lib: &Library,
    include: &Path,
    files: &mut BTreeMap<PathBuf, PathBuf>,
) -> Result<Vec<PathBuf>, String> {
    let mut modules = Vec::new();
    for source in lib
        .sources
        .iter()
        .filter(|source| project.modules.provides(source))
    {
        let relative = source
            .strip_prefix(&lib.dir)
            .unwrap_or_else(|_| Path::new(source.file_name().unwrap()));
        let dest = include.join(relative);
        export::check_path(&dest)?;
        if files.insert(dest.clone(), source.clone()).is_some() {
            return Err(format!(
                "multiple library files would install to {}",
                dest.display()
            ));
        }
        modules.push(dest);
    }
    Ok(modules)
}

fn installed_target(
    namespace: &str,
    lib: &Library,
    artifact: Option<&str>,
    opts: &Options,
    has_headers: bool,
    include: &Path,
    modules: &[PathBuf],
) -> String {
    let target = format!("{namespace}::{}", lib.name);
    let mut out = String::new();
    let kind = match (artifact, opts.shared) {
        (None, _) => "INTERFACE",
        (Some(_), true) => "SHARED",
        (Some(_), false) => "STATIC",
    };
    let _ = writeln!(out, "add_library({target} {kind} IMPORTED)");
    if let Some(artifact) = artifact {
        let _ = writeln!(
            out,
            "set_property(TARGET {target} PROPERTY IMPORTED_LOCATION \"${{_easypp_prefix}}/lib/{artifact}\")"
        );
        if !opts.shared {
            let language = if lib
                .sources
                .iter()
                .any(|source| Lang::of(source) == Some(Lang::Cpp))
                || lib
                    .codegen
                    .protobuf
                    .iter()
                    .any(easypp_deps::protobuf::Input::is_cpp)
            {
                "CXX"
            } else {
                "C"
            };
            let _ = writeln!(
                out,
                "set_property(TARGET {target} PROPERTY IMPORTED_LINK_INTERFACE_LANGUAGES {language})"
            );
        }
    }
    if has_headers {
        let subdir = package::include_subdir(lib);
        let _ = writeln!(
            out,
            "target_include_directories({target} INTERFACE \"${{_easypp_prefix}}/include/{subdir}\")"
        );
        if !lib.third_party && !lib.codegen.protobuf.is_empty() {
            let _ = writeln!(
                out,
                "target_include_directories({target} INTERFACE \"${{_easypp_prefix}}/include/{}\")",
                lib.name
            );
        }
    }
    let dirs: Vec<_> = package::library_link_dirs(lib)
        .map(|p| export::quoted(&p.to_string_lossy()))
        .collect();
    if !dirs.is_empty() {
        let _ = writeln!(
            out,
            "target_link_directories({target} INTERFACE {})",
            dirs.join(" ")
        );
    }
    let deps: Vec<_> = lib
        .deps
        .iter()
        .map(|dep| format!("{namespace}::{dep}"))
        .chain(lib.system.iter().map(package::cmake_dep))
        .collect();
    if !deps.is_empty() {
        let _ = writeln!(
            out,
            "target_link_libraries({target} INTERFACE {})",
            deps.join(" ")
        );
    }
    if artifact.is_some() && opts.sanitizers() {
        let _ = writeln!(
            out,
            "target_link_options({target} INTERFACE {})",
            package::SANITIZER_LINK_FLAG
        );
    }
    if !modules.is_empty() {
        let module_dir = export::quoted_body(&include.to_string_lossy());
        let include_dir = package::include_subdir(lib);
        let _ = writeln!(
            out,
            "set_target_properties({target} PROPERTIES\n  \
             IMPORTED_CXX_MODULES_COMPILE_FEATURES cxx_std_23\n  \
             IMPORTED_CXX_MODULES_INCLUDE_DIRECTORIES \"${{_easypp_prefix}}/include/{include_dir}\"\n  \
             IMPORTED_CXX_MODULES_LINK_LIBRARIES \"{}\"\n)\n\
             target_compile_features({target} INTERFACE cxx_std_23)\n\
             target_sources({target} INTERFACE FILE_SET CXX_MODULES\n  \
             BASE_DIRS \"${{_easypp_prefix}}/{module_dir}\"\n  FILES",
            deps.join(";")
        );
        for module in modules {
            let _ = writeln!(
                out,
                "    \"${{_easypp_prefix}}/{}\"",
                export::quoted_body(&module.to_string_lossy())
            );
        }
        let _ = writeln!(out, ")");
    }
    out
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
