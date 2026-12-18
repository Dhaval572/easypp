//! Project dependency managers and their pkg-config metadata overlays.

mod manifests;
pub mod sources;
pub use manifests::vcpkg_program;

use crate::conan;
use easypp_core::{options::Options, project_config, ui};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

pub use easypp_core::project_config::DependencyManagerKind as Kind;

const MANIFESTS: [(Kind, &str); 3] = [
    (Kind::Conan, conan::MANIFEST),
    (Kind::Vcpkg, manifests::VCPKG),
    (Kind::Spack, manifests::SPACK),
];

fn ready(root: &Path, opts: &Options) -> Result<bool, String> {
    match kind() {
        Kind::None => Ok(true),
        Kind::Conan => Ok(!conan::needs_install(root, opts)?),
        Kind::Vcpkg => manifests::vcpkg_current(root),
        Kind::Spack => manifests::spack_current(root),
    }
}

pub fn name(kind: Kind) -> &'static str {
    match kind {
        Kind::None => "none",
        Kind::Conan => "Conan",
        Kind::Vcpkg => "vcpkg",
        Kind::Spack => "Spack",
    }
}

pub fn select(root: &Path, default_to_conan: bool) -> Result<Kind, String> {
    if let Some(selected) = project_config::read(root)?.dependency_manager {
        return Ok(selected);
    }
    let manifests: Vec<_> = MANIFESTS
        .into_iter()
        .filter(|(_, path)| root.join(path).is_file())
        .collect();
    match manifests.as_slice() {
        [] if default_to_conan => Ok(Kind::Conan),
        [] => Ok(Kind::None),
        [(kind, _)] => Ok(*kind),
        _ => Err(format!(
            "Found multiple dependency manifests ({}). Set dependency_manager in easypp.conf.",
            manifests
                .iter()
                .map(|(_, path)| *path)
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

struct Configured {
    kind: Kind,
    metadata_dirs: Vec<PathBuf>,
}

// One project per process. Watch replaces this between discovery passes,
// while no workers are using the previous manager or its metadata.
static CONFIGURED: RwLock<Configured> = RwLock::new(Configured {
    kind: Kind::None,
    metadata_dirs: Vec::new(),
});

pub fn configure(root: &Path, opts: &Options, default_to_conan: bool) -> Result<Kind, String> {
    let existing_conan_metadata =
        opts.cross.is_none() && pc_files(&conan::package_dir(root, opts)).next().is_some();
    let kind = select(root, default_to_conan || existing_conan_metadata)?;
    let metadata_dirs = match kind {
        _ if opts.cross.is_some() => Vec::new(),
        Kind::None => Vec::new(),
        Kind::Conan => vec![conan::package_dir(root, opts)],
        Kind::Vcpkg => manifests::vcpkg_dirs(root, opts.release)?,
        Kind::Spack => manifests::spack_dirs(root),
    };
    *CONFIGURED.write().unwrap() = Configured {
        kind,
        metadata_dirs,
    };
    Ok(kind)
}

pub fn kind() -> Kind {
    CONFIGURED.read().unwrap().kind
}

pub fn metadata_dirs() -> Vec<PathBuf> {
    CONFIGURED.read().unwrap().metadata_dirs.clone()
}

/// Existing package-manager search paths, in precedence order.
pub fn pkg_config_dirs() -> impl Iterator<Item = PathBuf> {
    metadata_dirs().into_iter().filter(|dir| dir.is_dir())
}

pub fn metadata_files() -> Vec<PathBuf> {
    let mut files: Vec<_> = metadata_dirs()
        .iter()
        .flat_map(|dir| pc_files(dir))
        .collect();
    files.sort();
    files.dedup();
    files
}

/// Files that can change manager selection, readiness or compiler flags.
/// Keep watching manifests even when selection is ambiguous or incomplete.
pub fn watch_inputs(root: &Path, opts: &Options) -> Vec<PathBuf> {
    let mut files: Vec<_> = MANIFESTS
        .into_iter()
        .map(|(_, path)| root.join(path))
        .collect();
    let conan_dir = conan::package_dir(root, opts);
    // Installed Conan packages can select Conan without a project manifest.
    match kind() {
        Kind::Conan => files.extend(conan::watch_inputs(root, &conan_dir)),
        Kind::Vcpkg => files.extend(manifests::watch_vcpkg(root)),
        Kind::Spack => files.extend(manifests::watch_spack(root)),
        Kind::None => {}
    }
    files.push(conan_dir);
    files.extend(metadata_files());
    files
}

pub fn pc_paths(dir: impl AsRef<Path>) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|file| file.extension().is_some_and(|ext| ext == "pc"))
}

pub(crate) fn pc_files(dir: &Path) -> impl Iterator<Item = PathBuf> {
    pc_paths(dir).filter(|path| path.is_file())
}

pub fn provider(package: &str) -> Option<&'static str> {
    let config = CONFIGURED.read().unwrap();
    config
        .metadata_dirs
        .iter()
        .any(|dir| dir.join(format!("{package}.pc")).is_file())
        .then(|| name(config.kind))
}

pub fn require_installed(root: &Path, opts: &Options) -> Result<(), String> {
    if kind() != Kind::None {
        if opts.cross.is_some() {
            return Err(format!(
                "This cross target does not use {} dependencies. Install the target packages in its sysroot.",
                name(kind())
            ));
        }
        if !ready(root, opts)? {
            let release = if opts.release { " --release" } else { "" };
            let disabled = if opts.provision {
                ""
            } else {
                "Provisioning is disabled by --no-provision. "
            };
            return Err(format!(
                "{disabled}{} metadata is missing or out of date. Run `easypp deps install{release}`.",
                name(kind())
            ));
        }
    }
    Ok(())
}

pub fn ensure_installed(root: &Path, opts: &Options) -> Result<(), String> {
    if !opts.provision {
        return require_installed(root, opts);
    }
    if !ready(root, opts)? {
        ui::status(
            "Installing",
            &format!("{} dependencies for {}", name(kind()), opts.profile()),
        );
        let flags = (kind() == Kind::Conan).then(|| "--build=missing".to_owned());
        install_manager(root, opts, &[], flags.as_slice())?;
    }
    Ok(())
}

pub fn install(
    root: &Path,
    opts: &Options,
    packages: &[String],
    flags: &[String],
) -> Result<(), String> {
    if !opts.provision {
        return Err(
            "The deps command installs packages and cannot be used with --no-provision.".into(),
        );
    }
    if packages.is_empty() {
        let sources = project_config::Sources::new(root)?;
        if !sources.is_empty() {
            if kind() == Kind::None && !flags.is_empty() {
                return Err("Conan options require a Conan project".into());
            }
            sources::prepare(root, sources, sources::Mode::Install)?;
            if kind() == Kind::None {
                return Ok(());
            }
        }
    }
    install_manager(root, opts, packages, flags)
}

fn install_manager(
    root: &Path,
    opts: &Options,
    packages: &[String],
    flags: &[String],
) -> Result<(), String> {
    match kind() {
        Kind::None => Err("No dependency manager selected. Declare [dependencies] in easypp.conf or add a conanfile.txt, vcpkg.json, or spack.yaml manifest.".into()),
        Kind::Conan => conan::install(root, packages, flags, opts),
        Kind::Vcpkg => manifests::install_vcpkg(root, opts, packages, flags),
        Kind::Spack => manifests::install_spack(root, opts, packages, flags),
    }
}
