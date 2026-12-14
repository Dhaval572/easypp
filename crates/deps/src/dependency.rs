//! Project dependency managers and their pkg-config metadata overlays.

mod manifests;

use crate::conan;
use easypp_core::{options::Options, project_config, ui};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub use easypp_core::project_config::DependencyManagerKind as Kind;

pub trait DependencyManager: Sync {
    fn manifest(&self) -> &'static str;
    fn metadata_dirs(&self, root: &Path, opts: &Options) -> Result<Vec<PathBuf>, String>;
    fn ready(&self, root: &Path, opts: &Options) -> Result<bool, String>;
    fn install(
        &self,
        root: &Path,
        opts: &Options,
        packages: &[String],
        flags: &[String],
    ) -> Result<(), String>;
    fn automatic_flags(&self) -> &[String] {
        &[]
    }
}

struct Conan;

impl DependencyManager for Conan {
    fn manifest(&self) -> &'static str {
        "conanfile.txt"
    }

    fn metadata_dirs(&self, root: &Path, opts: &Options) -> Result<Vec<PathBuf>, String> {
        Ok(vec![conan::package_dir(root, opts)])
    }

    fn ready(&self, root: &Path, opts: &Options) -> Result<bool, String> {
        Ok(!conan::needs_install(root, opts)?)
    }

    fn install(
        &self,
        root: &Path,
        opts: &Options,
        packages: &[String],
        flags: &[String],
    ) -> Result<(), String> {
        conan::install(root, packages, flags, opts)
    }

    fn automatic_flags(&self) -> &[String] {
        static FLAGS: std::sync::LazyLock<Vec<String>> =
            std::sync::LazyLock::new(|| vec!["--build=missing".into()]);
        &FLAGS
    }
}

const MANAGERS: [(Kind, &dyn DependencyManager); 3] = [
    (Kind::Conan, &Conan),
    (Kind::Vcpkg, &manifests::Vcpkg),
    (Kind::Spack, &manifests::Spack),
];

fn manager(kind: Kind) -> Option<&'static dyn DependencyManager> {
    MANAGERS
        .iter()
        .find(|(candidate, _)| *candidate == kind)
        .map(|(_, manager)| *manager)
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
    let manifests: Vec<_> = MANAGERS
        .iter()
        .filter(|(_, mgr)| root.join(mgr.manifest()).is_file())
        .collect();
    match manifests.as_slice() {
        [] if default_to_conan => Ok(Kind::Conan),
        [] => Ok(Kind::None),
        [(kind, _)] => Ok(*kind),
        _ => Err(format!(
            "Found multiple dependency manifests ({}). Set dependency_manager in easypp.conf.",
            manifests
                .iter()
                .map(|(_, mgr)| mgr.manifest())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

#[derive(Default)]
struct Configured {
    kind: Kind,
    metadata_dirs: Vec<PathBuf>,
}

static CONFIGURED: OnceLock<Configured> = OnceLock::new();

pub fn configure(root: &Path, opts: &Options, default_to_conan: bool) -> Result<Kind, String> {
    let existing_conan_metadata =
        opts.cross.is_none() && pc_files(&conan::package_dir(root, opts)).next().is_some();
    let kind = select(root, default_to_conan || existing_conan_metadata)?;
    let metadata_dirs = match manager(kind) {
        Some(mgr) if opts.cross.is_none() => mgr.metadata_dirs(root, opts)?,
        _ => Vec::new(),
    };
    let _ = CONFIGURED.set(Configured {
        kind,
        metadata_dirs,
    });
    Ok(kind)
}

pub fn kind() -> Kind {
    CONFIGURED.get().map_or(Kind::None, |config| config.kind)
}

pub fn metadata_dirs() -> &'static [PathBuf] {
    CONFIGURED.get().map_or(&[], |config| &config.metadata_dirs)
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

fn pc_files(dir: &Path) -> impl Iterator<Item = PathBuf> + use<> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|file| file.extension().is_some_and(|ext| ext == "pc") && file.is_file())
}

pub fn provider(package: &str) -> Option<&'static str> {
    metadata_dirs()
        .iter()
        .any(|dir| dir.join(format!("{package}.pc")).is_file())
        .then(|| name(kind()))
}

pub fn require_installed(root: &Path, opts: &Options) -> Result<(), String> {
    if let Some(mgr) = manager(kind()) {
        if opts.cross.is_some() {
            return Err(format!(
                "This cross target does not use {} dependencies. Install the target packages in its sysroot.",
                name(kind())
            ));
        }
        if !mgr.ready(root, opts)? {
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
    if let Some(mgr) = manager(kind())
        && !mgr.ready(root, opts)?
    {
        ui::status(
            "Installing",
            &format!("{} dependencies for {}", name(kind()), opts.profile()),
        );
        mgr.install(root, opts, &[], mgr.automatic_flags())?;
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
    let mgr = manager(kind()).ok_or(
        "No dependency manager selected. Add a conanfile.txt, vcpkg.json, or spack.yaml manifest.",
    )?;
    mgr.install(root, opts, packages, flags)
}
