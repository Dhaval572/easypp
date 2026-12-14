//! System libraries (Linux only).
//!
//! An `#include` that is not part of the project is looked up in the
//! compiler's own search folders (`/usr/local/include`, `/usr/include`, ...),
//! and mapped to a library:
//!
//! 1. a pkg-config package whose name matches the header (`<SDL2/SDL.h>` ->
//!    `sdl2`, `<curl/curl.h>` -> `libcurl`), or whose private include folder
//!    contains it (`<SDL.h>` lives in `/usr/include/SDL2`, owned by `sdl2`);
//! 2. otherwise a `lib<name>.so` / `lib<name>.a` in `/usr/lib`, `/usr/lib64`,
//!    `/usr/local/lib`, ... (`<foo/foo.h>` or `<foo.h>` -> `-lfoo`).
//!
//! Flags for packages come from `pkg-config` (which follows `Requires:`), or
//! from the `.pc` file itself when `pkg-config` is not installed. System
//! libraries are linked with `--as-needed`, so a guess that turns out to be
//! unnecessary is dropped by the linker and costs nothing.

mod discovery;

use self::discovery::query_pkg_flags;
pub use self::discovery::{Package, Snapshot, package_metadata};
pub(crate) use self::discovery::{pkg_config_command, split_flags};

use easypp_core::{
    cross,
    source::{Lang, OPENMP_PRAGMA},
    toolchain, ui,
};
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::LazyLock;

static HEADER_PROVIDERS: LazyLock<Result<BTreeMap<String, String>, String>> = LazyLock::new(|| {
    let variable = toolchain::HEADER_PROVIDERS;
    let Some(value) = std::env::var_os(variable).filter(|value| !value.is_empty()) else {
        return Ok(BTreeMap::new());
    };
    let value = value
        .to_str()
        .ok_or_else(|| format!("{variable} must be UTF-8"))?;
    let pins: BTreeMap<String, String> = serde_json::from_str(value).map_err(|error| {
        format!("{variable} must be a JSON object mapping headers to pkg-config names: {error}")
    })?;
    for (header, package) in &pins {
        if header.is_empty()
            || header.contains(['<', '>', '"', '\\', '\n', '\r', '\0'])
            || !Path::new(header)
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
        {
            return Err(format!("{variable} has an invalid header name {header:?}"));
        }
        if package.is_empty()
            || package.starts_with('-')
            || !package
                .bytes()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'.' | b'_' | b'+' | b'-'))
        {
            return Err(format!(
                "{variable} has an invalid pkg-config name {package:?}"
            ));
        }
    }
    Ok(pins)
});

pub fn validate_header_providers() -> Result<(), String> {
    HEADER_PROVIDERS.as_ref().map(|_| ()).map_err(Clone::clone)
}

fn pinned_provider(header: &str) -> Option<&'static str> {
    HEADER_PROVIDERS
        .as_ref()
        .ok()?
        .get(header)
        .map(String::as_str)
}

fn pinned_first<'a>(
    deps: impl Iterator<Item = &'a SysDep> + Clone,
) -> impl Iterator<Item = &'a SysDep> {
    let is_pinned = |dep: &&SysDep| match dep {
        SysDep::Pkg(name) => HEADER_PROVIDERS
            .as_ref()
            .is_ok_and(|pins| pins.values().any(|pin| pin == name)),
        _ => false,
    };
    deps.clone()
        .filter(is_pinned)
        .chain(deps.filter(move |dep| !is_pinned(dep)))
}

#[derive(
    Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum SysDep {
    /// A pkg-config package, by `.pc` file name.
    Pkg(String),
    /// A plain `-l<name>`. `dir` is set when the linker does not search it by default.
    Lib {
        name: String,
        dir: Option<PathBuf>,
    },
    /// OpenMP: `-fopenmp` when compiling and linking. Found from `<omp.h>` or
    /// from any `#pragma omp` line, since pragmas need no header.
    OpenMp,
    CudaRuntime,
}

pub struct HeaderResolution {
    pub provider: Option<SysDep>,
    pub rule: &'static str,
    pub provider_header: Option<PathBuf>,
    pub other_packages: Vec<HeaderCandidate>,
    pub compiler_header: Option<PathBuf>,
}

pub struct HeaderCandidate {
    pub name: String,
    pub header: PathBuf,
    pub unsupported: bool,
}

impl SysDep {
    /// Whether this dependency supplies an MPI implementation.
    pub fn is_mpi(&self) -> bool {
        match self {
            Self::Pkg(name) => easypp_core::source::MPI_PACKAGES.contains(&name.as_str()),
            Self::Lib { name, .. } => matches!(name.as_str(), "mpi" | "mpich"),
            _ => false,
        }
    }

    pub fn label(&self) -> String {
        match self {
            SysDep::Pkg(name) if let Some(manager) = crate::dependency::provider(name) => {
                format!("{name} ({manager})")
            }
            SysDep::Pkg(name) => name.clone(),
            SysDep::OpenMp => "openmp".into(),
            SysDep::CudaRuntime => "CUDA runtime".into(),
            SysDep::Lib { name, dir: None } => format!("-l{name}"),
            SysDep::Lib {
                name,
                dir: Some(dir),
            } => format!("-l{name} ({})", dir.display()),
        }
    }
}

/// Headers that live in libc but whose code is in a separate library.
fn libc_extra(include: &str) -> Option<&'static str> {
    match include {
        "math.h" | "complex.h" | "tgmath.h" | "fenv.h" => Some("m"),
        _ => None,
    }
}

/// Compile flags and link flags.
pub type Flags = (Vec<String>, Vec<String>);

pub type Answers = (HashMap<String, Option<SysDep>>, HashMap<String, Flags>);

pub struct System {
    snapshot: Snapshot,
    default_lib_dirs: HashSet<PathBuf>,
    by_name: HashMap<String, usize>,
    by_exact_name: HashMap<String, usize>,
    versioned_packages: HashMap<String, (Vec<u32>, usize)>,
    managed_packages: Vec<usize>,
    resolved: RefCell<HashMap<String, Option<SysDep>>>,
    pkg_flags: RefCell<HashMap<String, Flags>>,
    component_flags: RefCell<HashMap<String, Vec<String>>>,
}

impl System {
    /// Asks the compiler and pkg-config from scratch.
    pub fn detect(cross: Option<&cross::Target>) -> System {
        let snapshot = cross.map_or_else(Snapshot::detect, Snapshot::detect_cross);
        System::new(snapshot, HashMap::new(), HashMap::new())
    }

    pub fn detect_cached_host() -> System {
        Self::new(
            Snapshot::detect_with_host_cache(),
            HashMap::new(),
            HashMap::new(),
        )
    }

    /// Builds the lookup state from a snapshot and previously resolved answers.
    pub fn new(
        snapshot: Snapshot,
        resolved: HashMap<String, Option<SysDep>>,
        pkg_flags: HashMap<String, Flags>,
    ) -> System {
        let mut by_name = HashMap::new();
        let mut by_exact_name = HashMap::new();
        let mut versioned_packages = HashMap::new();
        for (i, package) in snapshot.packages.iter().enumerate() {
            if !crate::qt::is_unsupported_package(&package.name) {
                by_name.entry(normalize(&package.name)).or_insert(i);
                by_exact_name.entry(package.name.clone()).or_insert(i);
                if let Some((base, version)) = package_api_version(&package.name) {
                    let entry = versioned_packages
                        .entry(base.to_ascii_lowercase())
                        .or_insert_with(|| (version.clone(), i));
                    if version > entry.0 {
                        *entry = (version, i);
                    }
                }
            }
        }
        let managed_packages = crate::dependency::metadata_files()
            .iter()
            .filter_map(|path| path.file_stem()?.to_str())
            .filter_map(|name| by_exact_name.get(name).copied())
            .collect();
        System {
            default_lib_dirs: snapshot.default_lib_dirs.iter().cloned().collect(),
            snapshot,
            by_name,
            by_exact_name,
            versioned_packages,
            managed_packages,
            resolved: RefCell::new(resolved),
            pkg_flags: RefCell::new(pkg_flags),
            component_flags: RefCell::new(HashMap::new()),
        }
    }

    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    /// Every header and package answered so far, for the cache.
    pub fn answers(&self) -> Answers {
        (
            self.resolved.borrow().clone(),
            self.pkg_flags.borrow().clone(),
        )
    }

    pub fn package(&self, name: &str) -> Option<SysDep> {
        self.by_exact_name
            .get(name)
            .or_else(|| self.by_name.get(&normalize(name)))
            .map(|&i| SysDep::Pkg(self.snapshot.packages[i].name.clone()))
    }

    pub(crate) fn exact_package(&self, name: &str) -> Option<SysDep> {
        self.by_exact_name
            .get(name)
            .map(|&i| SysDep::Pkg(self.snapshot.packages[i].name.clone()))
    }

    /// The system library behind an `#include`, if any.
    pub fn resolve(&self, include: &str) -> Option<SysDep> {
        if let Some(hit) = self.resolved.borrow().get(include) {
            return hit.clone();
        }
        let (dep, _) = self.lookup(include);
        self.resolved
            .borrow_mut()
            .insert(include.to_string(), dep.clone());
        dep
    }

    /// Direct linker names for an inferred header provider. Explicit pins and
    /// compiler runtime libraries do not imply a copy of a project library.
    pub fn inferred_library_names<'a>(&'a self, include: &str, dep: &'a SysDep) -> &'a [String] {
        if pinned_provider(include).is_some() {
            return &[];
        }
        match dep {
            SysDep::Pkg(name) => self.by_exact_name.get(name).map_or(&[], |&index| {
                &self.snapshot.packages[index].declared_libraries
            }),
            SysDep::Lib { name, .. } if libc_extra(include).is_none() => std::slice::from_ref(name),
            _ => &[],
        }
    }

    /// Check whether the current compiler and dependency resolver can use a header.
    pub fn has_header(&self, include: &str) -> bool {
        if pinned_provider(include).is_some() && self.check_header_provider(include).is_err() {
            return false;
        }
        let compiler_header = self
            .snapshot
            .include_dirs
            .iter()
            .any(|dir| dir.join(include).is_file());
        match self.resolve(include) {
            Some(SysDep::Pkg(name)) => {
                (compiler_header
                    || self.snapshot.packages.iter().any(|package| {
                        package.name == name
                            && package
                                .include_dirs
                                .iter()
                                .any(|dir| dir.join(include).is_file())
                    }))
                    && (!self.snapshot.pkg_config
                        || crate::kde::is_native(&name)
                        || crate::qt::private_module(&name).is_some()
                        || query_pkg_flags(&name, pkg_config_command).is_ok())
            }
            // A standalone mpi.h does not identify a usable MPI installation.
            _ => compiler_header && include != "mpi.h",
        }
    }

    /// Validate an Lmod candidate using the same dependency flags as a build.
    pub fn links_header(
        &self,
        include: &str,
        scratch: &Path,
        diagnose: bool,
    ) -> Result<(), Vec<String>> {
        self.check_header_provider(include)
            .map_err(|error| vec![error])?;
        if include.contains(['\n', '\r', '>', '\0']) {
            return Err(vec!["invalid header name".into()]);
        }
        let deps: Vec<_> = self.resolve(include).into_iter().collect();
        let compile = self.compile_flags(&deps.iter().cloned().collect());
        let link = self.link_flags(&deps);
        let output = scratch.join("probe");
        let mut errors = Vec::new();
        let stderr = scratch.join("probe.stderr");
        for (lang, filename, standard) in [
            (Lang::Cpp, "probe.cpp", "-std=c++23"),
            (Lang::C, "probe.c", "-std=c17"),
        ] {
            let input = scratch.join(filename);
            if let Err(error) = fs::write(
                &input,
                format!("#include <{include}>\nint main(void) {{ return 0; }}\n"),
            ) {
                return Err(vec![format!("cannot write probe source: {error}")]);
            }
            let capture = diagnose
                .then(|| fs::File::create(&stderr))
                .and_then(Result::ok);
            let captured = capture.is_some();
            let compiler = toolchain::host(lang);
            let status = compiler
                .command()
                .arg(standard)
                .args(toolchain::compile_flags(lang))
                .args(&compile)
                .arg(input)
                .args(toolchain::link_flags())
                .args(&link)
                .arg("-o")
                .arg(&output)
                .stdout(Stdio::null())
                .stderr(capture.map_or_else(Stdio::null, Stdio::from))
                .status();
            if status.as_ref().is_ok_and(|status| status.success()) {
                return Ok(());
            }
            if diagnose {
                let mut bytes = Vec::new();
                if captured && let Ok(file) = fs::File::open(&stderr) {
                    let _ = file.take(4096).read_to_end(&mut bytes);
                }
                let detail = String::from_utf8_lossy(&bytes);
                if detail.trim().is_empty() {
                    let status =
                        status.map_or_else(|error| error.to_string(), |status| status.to_string());
                    errors.push(format!("{compiler}: {status}"));
                } else {
                    errors.push(format!("{compiler}: {}", detail.trim_end()));
                }
            }
        }
        Err(errors)
    }

    /// Describe the same resolution rule used by a build.
    pub fn explain_header(&self, include: &str) -> HeaderResolution {
        let (provider, rule) = self.lookup(include);
        let selected = match &provider {
            Some(SysDep::Pkg(name)) => Some(name.as_str()),
            _ => None,
        };
        let mut matches: Vec<_> = self.header_matches(include).collect();
        matches.sort_by(compare_header_matches);
        let provider_header = pinned_provider(include)
            .filter(|_| selected.is_some())
            .and_then(|name| self.pinned_header(include, name))
            .or_else(|| {
                matches
                    .iter()
                    .find(|(package, _)| Some(package.name.as_str()) == selected)
                    .map(|(_, directory)| directory.join(include))
            });
        let mut seen = BTreeSet::new();
        let other_packages = matches
            .into_iter()
            .filter(|(package, _)| Some(package.name.as_str()) != selected)
            .filter(|(package, _)| seen.insert(package.name.as_str()))
            .map(|(package, directory)| HeaderCandidate {
                name: package.name.clone(),
                header: directory.join(include),
                unsupported: crate::qt::is_unsupported_package(&package.name),
            })
            .collect();
        let compiler_header = self
            .snapshot
            .include_dirs
            .iter()
            .map(|dir| dir.join(include))
            .find(|path| path.is_file());
        HeaderResolution {
            provider,
            rule,
            provider_header,
            other_packages,
            compiler_header,
        }
    }

    fn header_matches<'a>(
        &'a self,
        include: &'a str,
    ) -> impl Iterator<Item = (&'a Package, &'a Path)> + 'a {
        self.snapshot
            .packages
            .iter()
            .flat_map(|package| {
                package
                    .include_dirs
                    .iter()
                    .map(move |dir| (package, dir.as_path()))
            })
            .filter(move |(_, dir)| dir.join(include).is_file())
    }

    fn lookup(&self, include: &str) -> (Option<SysDep>, &'static str) {
        if let Some(name) = pinned_provider(include) {
            return (
                self.by_exact_name
                    .contains_key(name)
                    .then(|| SysDep::Pkg(name.into())),
                "provider pinned by EASYPP_HEADER_PROVIDERS",
            );
        }
        if include == "mpi.h"
            && let Some(dep) = easypp_core::source::MPI_PACKAGES
                .iter()
                .find_map(|name| self.package(name))
        {
            return (Some(dep), "MPI package precedence");
        }
        if matches!(include, "cuda_runtime.h" | "cuda_runtime_api.h") {
            return (Some(SysDep::CudaRuntime), "CUDA runtime header");
        }
        // <omp.h> ships with the compiler, so it would otherwise count as a built-in.
        if include == "omp.h" || include == OPENMP_PRAGMA {
            return (Some(SysDep::OpenMp), "OpenMP header or pragma");
        }
        if let Some((module, _)) = include.split_once("/private/")
            && let Some(module) = module.strip_prefix("Qt")
        {
            let name = format!("Qt6::{module}Private");
            let present = self.by_exact_name.get(&name).is_some_and(|&index| {
                self.snapshot.packages[index]
                    .include_dirs
                    .iter()
                    .any(|dir| dir.join(include).is_file())
            });
            if present {
                return (Some(SysDep::Pkg(name)), "version-matched Qt private header");
            }
        }
        if let Some(dep) = self.qt_module(include) {
            return (Some(dep), "Qt module name");
        }
        if let Some(name) = libc_extra(include) {
            return (
                Some(SysDep::Lib {
                    name: name.into(),
                    dir: None,
                }),
                "C library header with a separate linker library",
            );
        }

        // Prefer a selected managed package that actually ships this header.
        // This also covers headers that have a system copy under /usr/include.
        let mut managed_matches = self
            .managed_packages
            .iter()
            .map(|&i| &self.snapshot.packages[i])
            .filter(|p| p.include_dirs.iter().any(|dir| dir.join(include).is_file()));
        if let Some(first) = managed_matches.next() {
            // Components such as gtest and gmock can share an include directory.
            let names: Vec<_> = candidates(include)
                .iter()
                .map(|name| normalize(name))
                .collect();
            let rank = |p: &Package| names.iter().position(|name| *name == normalize(&p.name));
            let package = std::iter::once(first)
                .chain(managed_matches)
                .min_by_key(|p| rank(p).unwrap_or(usize::MAX))
                .unwrap();
            return (
                Some(SysDep::Pkg(package.name.clone())),
                "selected managed package supplies the header",
            );
        }

        // In the compiler's default folders: guess the library from the header's name.
        if let Some(dir) = self
            .snapshot
            .include_dirs
            .iter()
            .find(|d| d.join(include).is_file())
        {
            if self.snapshot.builtin_dirs.contains(dir) {
                return (None, "compiler builtin header");
            }
            let provider = self
                .package_named_like(include)
                .or_else(|| self.library_file_named_like(include));
            let rule = if provider.is_some() {
                "header is in compiler search paths; provider matches its name"
            } else {
                "header is in compiler search paths; no separate library was inferred"
            };
            return (provider, rule);
        }

        // Elsewhere: the package whose own include folder holds it. When several
        // do (gtk+-2.0, gtk+-3.0 and gtk4 all have <gtk/gtk.h>), always take the
        // latest version: prefer the most specific (deepest) folder, then the
        // highest version in the folder's name (gtk-4.0 over gtk-3.0, SDL2 over
        // SDL), then the package with the fewest folders, then the shortest
        // name (gtk4 over gtk4-x11, which share gtk-4.0).
        let provider = self
            .header_matches(include)
            .filter(|(package, _)| !crate::qt::is_unsupported_package(&package.name))
            .min_by(compare_header_matches)
            .map(|(p, _)| SysDep::Pkg(p.name.clone()));
        let rule = if provider.is_some() {
            "package header match ranked by include path specificity and version"
        } else {
            "no compiler header or eligible package supplied this include"
        };
        (provider, rule)
    }

    /// For a program without main(): a test framework's variant that provides
    /// one (gtest -> gtest_main, catch2 -> catch2-with-main); otherwise `dep`.
    pub fn with_main(&self, dep: &SysDep) -> Vec<SysDep> {
        let main_of = |name: &str| match name {
            "gtest" => Some("gtest_main"),
            "gmock" => Some("gmock_main"),
            "catch2" | "Catch2" => Some("catch2-with-main"),
            _ => None,
        };
        match dep {
            SysDep::Pkg(name) => match main_of(name).and_then(|name| self.package(name)) {
                Some(package) => vec![package],
                None => vec![dep.clone()],
            },
            // No pkg-config file: libgtest_main.so next to libgtest.so.
            SysDep::Lib { name, dir } if matches!(name.as_str(), "gtest" | "gmock") => vec![
                SysDep::Lib {
                    name: format!("{name}_main"),
                    dir: dir.clone(),
                },
                dep.clone(),
            ],
            _ => vec![dep.clone()],
        }
    }

    /// `<QtWidgets/QPushButton>` or `<QtWidgets>` -> Qt6Widgets.
    /// Every Qt package lists the shared `include/qt6` folder, so the generic
    /// rules cannot tell the modules apart.
    fn qt_module(&self, include: &str) -> Option<SysDep> {
        let module = include.split('/').next()?;
        let rest = module.strip_prefix("Qt")?;
        if !rest.starts_with(|c: char| c.is_ascii_uppercase()) {
            return None;
        }
        self.package(&format!("Qt6{rest}"))
    }

    fn package_named_like(&self, include: &str) -> Option<SysDep> {
        // A module such as <xcb/sync.h> has its own package (xcb-sync).
        self.module_package(include).or_else(|| {
            candidates(include).into_iter().find_map(|c| {
                self.package(&c)
                    .or_else(|| self.package(&format!("lib{c}")))
                    .or_else(|| {
                        let name = c.to_ascii_lowercase();
                        let (_, index) = self
                            .versioned_packages
                            .get(&name)
                            .or_else(|| self.versioned_packages.get(&format!("lib{name}")))?;
                        Some(SysDep::Pkg(self.snapshot.packages[*index].name.clone()))
                    })
            })
        })
    }

    fn module_package(&self, include: &str) -> Option<SysDep> {
        if Path::new(include).components().count() != 2 {
            return None;
        }
        self.package(&module_library(include)?)
    }

    fn library_file_named_like(&self, include: &str) -> Option<SysDep> {
        // `<boost/json.hpp>` -> libboost_json: try the module library first.
        let names = module_library(include)
            .into_iter()
            .chain(candidates(include));
        for name in names {
            for dir in &self.snapshot.lib_dirs {
                let found = ["so", "a"]
                    .iter()
                    .any(|ext| dir.join(format!("lib{name}.{ext}")).is_file());
                if found {
                    let dir = (!self.default_lib_dirs.contains(dir)).then(|| dir.clone());
                    return Some(SysDep::Lib { name, dir });
                }
            }
        }
        None
    }

    /// Compiler flags for packages. `-I` becomes `-isystem`, so warnings inside
    /// system headers do not trip `-Werror`.
    pub fn compile_flags(&self, deps: &BTreeSet<SysDep>) -> Vec<String> {
        let mut out = Vec::new();
        for dep in pinned_first(deps.iter()) {
            match dep {
                SysDep::Pkg(name) => {
                    for flag in self.flags_for(name).0 {
                        match flag.strip_prefix("-I") {
                            Some(dir) => push_pair(&mut out, "-isystem", dir),
                            None => push_unique(&mut out, flag),
                        }
                    }
                }
                SysDep::OpenMp => push_unique(&mut out, "-fopenmp".into()),
                SysDep::Lib { .. } | SysDep::CudaRuntime => {}
            }
        }
        // Qt is built with QT_REDUCE_RELOCATIONS: code using it must be -fPIC.
        if deps.iter().any(crate::qt::is_qt) {
            push_unique(&mut out, "-fPIC".into());
        }
        out
    }

    fn pinned_header(&self, include: &str, name: &str) -> Option<PathBuf> {
        self.flags_for(name)
            .0
            .iter()
            .filter_map(|flag| flag.strip_prefix("-I"))
            .map(|dir| Path::new(dir).join(include))
            .find(|path| path.is_file())
    }

    pub fn check_header_provider(&self, include: &str) -> Result<(), String> {
        let Some(name) = pinned_provider(include) else {
            return Ok(());
        };
        if !self.by_exact_name.contains_key(name) {
            return Err(format!(
                "pkg-config package {name:?} pinned for <{include}> by EASYPP_HEADER_PROVIDERS is unavailable"
            ));
        }
        if self.pinned_header(include, name).is_none() {
            return Err(format!(
                "pkg-config package {name:?} pinned for <{include}> by EASYPP_HEADER_PROVIDERS does not expose that header through its include flags"
            ));
        }
        Ok(())
    }

    /// Linker flags, in the order given (dependents before dependencies).
    pub fn link_flags(&self, deps: &[SysDep]) -> Vec<String> {
        if deps.is_empty() {
            return Vec::new();
        }
        let mut all = Vec::new();
        if cfg!(target_os = "linux") {
            all.push("-Wl,--as-needed".into());
        }
        // Search the pinned package's library paths first, including when a
        // different package exposes a library with the same basename.
        for dep in pinned_first(deps.iter()) {
            match dep {
                SysDep::Pkg(name) => {
                    let flags = self.flags_for(name).1;
                    if !cfg!(windows) && crate::dependency::provider(name).is_some() {
                        // RPATH also covers indirect shared libraries in manager prefixes.
                        all.extend(
                            flags
                                .iter()
                                .filter_map(|f| f.strip_prefix("-L"))
                                .filter(|d| Path::new(d).is_absolute())
                                .map(|d| {
                                    if cfg!(target_os = "linux") {
                                        format!("-Wl,--disable-new-dtags,-rpath,{d}")
                                    } else {
                                        format!("-Wl,-rpath,{d}")
                                    }
                                }),
                        );
                    }
                    all.extend(self.component_link_flags(name, &flags));
                    all.extend(flags);
                }
                SysDep::Lib { name, dir } => {
                    if let Some(dir) = dir {
                        all.push(format!("-L{}", dir.display()));
                        if !cfg!(windows) {
                            all.push(format!("-Wl,-rpath,{}", dir.display()));
                        }
                    }
                    all.push(format!("-l{name}"));
                }
                SysDep::OpenMp => all.push("-fopenmp".into()),
                SysDep::CudaRuntime => {}
            }
        }
        dedup_link_flags(all)
    }

    /// Some projects publish their headers under one include directory, but
    /// split their symbols across several pkg-config packages. Offer those
    /// libraries to the linker as candidates; --as-needed drops unused ones.
    fn component_link_flags(&self, name: &str, libs: &[String]) -> Vec<String> {
        if !cfg!(target_os = "linux")
            || !self.snapshot.pkg_config
            || crate::dependency::provider(name).is_some()
            || HEADER_PROVIDERS
                .as_ref()
                .is_ok_and(|pins| pins.values().any(|pin| pin == name))
        {
            return Vec::new();
        }
        if let Some(flags) = self.component_flags.borrow().get(name) {
            return flags.clone();
        }
        let base = &self.snapshot.packages[self.by_exact_name[name]];
        let mut flags = Vec::new();
        if let [base_library] = base.declared_libraries.as_slice() {
            let base_flag = format!("-l{base_library}");
            for package in &self.snapshot.packages {
                if crate::dependency::provider(&package.name).is_some()
                    || package.name.len() <= name.len()
                    || !package.name.starts_with(name)
                    || package.cflags != base.cflags
                {
                    continue;
                }
                let [library] = package.declared_libraries.as_slice() else {
                    continue;
                };
                if library == base_library || !library.starts_with(base_library) {
                    continue;
                }
                let flag = format!("-l{library}");
                let cached = self.pkg_flags.borrow().get(&package.name).cloned();
                let Some(expanded) = cached.or_else(|| {
                    let expanded = query_pkg_flags(&package.name, pkg_config_command).ok()?;
                    self.pkg_flags
                        .borrow_mut()
                        .insert(package.name.clone(), expanded.clone());
                    Some(expanded)
                }) else {
                    continue;
                };
                // Require a link to the base package and reject components
                // with extra link flags or search paths of their own.
                if expanded.1.contains(&base_flag)
                    && expanded.1.contains(&flag)
                    && expanded
                        .1
                        .iter()
                        .all(|arg| arg == &flag || libs.contains(arg))
                    && libs
                        .iter()
                        .filter_map(|arg| arg.strip_prefix("-L"))
                        .map(Path::new)
                        .chain(self.snapshot.lib_dirs.iter().map(PathBuf::as_path))
                        .any(|dir| {
                            ["so", "a"]
                                .iter()
                                .any(|ext| dir.join(format!("lib{library}.{ext}")).is_file())
                        })
                {
                    flags.push(flag);
                }
            }
        }
        self.component_flags
            .borrow_mut()
            .insert(name.to_string(), flags.clone());
        flags
    }

    fn flags_for(&self, name: &str) -> Flags {
        if let Some(flags) = self.pkg_flags.borrow().get(name) {
            return flags.clone();
        }
        let from_tool = if let Some(module) = crate::qt::private_module(name) {
            let (mut cflags, libs) = self.flags_for(&format!("Qt6{module}"));
            let package = &self.snapshot.packages[self.by_exact_name[name]];
            let version = package.include_dirs[0].file_name().unwrap();
            let private_includes: Vec<_> = cflags
                .iter()
                .filter_map(|flag| flag.strip_prefix("-I"))
                .filter_map(|dir| discovery::qt_private_dir(Path::new(dir), version))
                .flat_map(|dir| {
                    let module = dir.parent().unwrap().file_name().unwrap();
                    let legacy = dir.join(module);
                    [dir, legacy]
                })
                .map(|dir| format!("-I{}", dir.display()))
                .collect();
            cflags.extend(private_includes);
            Some(Ok((cflags, libs)))
        } else {
            (self.snapshot.pkg_config && !crate::kde::is_native(name))
                .then(|| query_pkg_flags(name, pkg_config_command))
        };
        let flags = match from_tool {
            Some(Ok(flags)) => flags,
            other => {
                if let Some(Err(e)) = other {
                    ui::warn(&format!(
                        "pkg-config failed for '{name}', using its .pc file as is: {e}"
                    ));
                }
                let p = self
                    .snapshot
                    .packages
                    .iter()
                    .find(|p| p.name == name)
                    .unwrap();
                (p.cflags.clone(), p.libs.clone())
            }
        };
        self.pkg_flags
            .borrow_mut()
            .insert(name.to_string(), flags.clone());
        flags
    }
}

/// Names a header might be named after: `SDL2/SDL.h` -> [SDL2, SDL].
fn candidates(include: &str) -> Vec<String> {
    let path = Path::new(include);
    // Xlib extensions share the X11 include tree but have distinct link libraries.
    let aliases: &[&str] = match include {
        "X11/Xlib-xcb.h" => &["x11-xcb", "X11-xcb"],
        "X11/extensions/sync.h" => &["xext", "Xext"],
        "X11/extensions/scrnsaver.h" => &["xscrnsaver", "Xss"],
        _ => &[],
    };
    let mut out: Vec<_> = aliases.iter().map(|name| (*name).to_owned()).collect();
    let mut stem = path
        .file_stem()
        .map(|name| name.to_string_lossy().into_owned());
    if include.starts_with("X11/extensions/") {
        out.extend(stem.take());
    }
    if include.contains('/')
        && let Some(first) = path.components().next()
    {
        out.push(first.as_os_str().to_string_lossy().into_owned());
    }
    out.extend(stem);
    if include == "bzlib.h" {
        // The bzip2 pkg-config package links libbz2. Some installs ship
        // the header and library without a .pc file.
        out.extend(["bzip2".into(), "bz2".into()]);
    }
    out.dedup();
    out
}

/// `prefix_module` for `<prefix/module.hpp>` or `<prefix/module/...>`, the
/// naming used by Boost (`libboost_json`) and Abseil (`libabsl_strings`).
fn module_library(include: &str) -> Option<String> {
    let mut parts = Path::new(include).components();
    let prefix = parts.next()?.as_os_str().to_str()?;
    let second = Path::new(parts.next()?.as_os_str());
    let module = second.file_stem()?.to_str()?;
    Some(format!("{prefix}_{module}"))
}

/// The version in an include folder's name: `/usr/include/gtk-4.0` -> [4, 0],
/// `glibmm-2.68` -> [2, 68], `SDL2` -> [2], `SDL` -> []. (Package names are
/// not reliable for this: `gdk-x11-3.0` would read as version 11.)
// Some packages install parallel GTK variants, e.g. vte-2.91 and vte-2.91-gtk4.
fn compare_header_matches(
    (left, left_dir): &(&Package, &Path),
    (right, right_dir): &(&Package, &Path),
) -> Ordering {
    right_dir
        .components()
        .count()
        .cmp(&left_dir.components().count())
        .then_with(|| include_version(right, right_dir).cmp(&include_version(left, left_dir)))
        .then_with(|| gtk_variant(right_dir).cmp(&gtk_variant(left_dir)))
        .then(left.include_dirs.len().cmp(&right.include_dirs.len()))
        .then(left.name.len().cmp(&right.name.len()))
        .then(left.name.cmp(&right.name))
}

fn include_version(package: &Package, dir: &Path) -> Vec<u32> {
    // Qt module names such as Qt3DCore contain digits unrelated to the
    // installed Qt version. The modules share the selected Qt installation.
    if package.name.starts_with("Qt6") {
        return Vec::new();
    }
    folder_version(dir)
}

fn gtk_variant(dir: &Path) -> u32 {
    dir.file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.rsplit_once("-gtk"))
        .and_then(|(_, version)| version.parse().ok())
        .unwrap_or(0)
}

fn folder_version(dir: &Path) -> Vec<u32> {
    dir.file_name()
        .map_or_else(Vec::new, |name| version(&name.to_string_lossy()))
}

/// The first number in a name, as a version: `gtk-3.0` -> [3, 0].
fn version(name: &str) -> Vec<u32> {
    let Some(start) = name.find(|c: char| c.is_ascii_digit()) else {
        return Vec::new();
    };
    let rest = &name[start..];
    let end = rest
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(rest.len());
    rest[..end]
        .split('.')
        .filter_map(|part| part.parse().ok())
        .collect()
}

/// `gtk+-3.0` -> `gtk30`, `SDL2` -> `sdl2`.
fn normalize(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// pkg-config packages can include an API version in their filename.
fn package_api_version(name: &str) -> Option<(&str, Vec<u32>)> {
    let (base, suffix) = name.rsplit_once('-')?;
    let version = suffix
        .split('.')
        .map(str::parse)
        .collect::<Result<Vec<u32>, _>>()
        .ok()?;
    Some((base, version))
}

pub(crate) fn library_artifact_name(path: &str) -> Option<&str> {
    let file = Path::new(path).file_name()?.to_str()?;
    let stem = [".so", ".dll.a", ".a", ".dylib", ".lib", ".dll", ".tbd"]
        .into_iter()
        .find_map(|suffix| file.strip_suffix(suffix))
        .or_else(|| {
            let (stem, version) = file.rsplit_once(".so.")?;
            version
                .split('.')
                .all(|part| !part.is_empty() && part.bytes().all(|ch| ch.is_ascii_digit()))
                .then_some(stem)
        })?;
    let name = stem.strip_prefix("lib").unwrap_or(stem);
    (!name.is_empty()).then_some(name)
}

fn declared_library_names(flags: &[String]) -> Vec<String> {
    fn from_linker_name(name: &str) -> Option<&str> {
        match name.strip_prefix(':') {
            Some(file) => library_artifact_name(file),
            None => (!name.is_empty()).then_some(name),
        }
    }
    let mut names = Vec::new();
    let mut flags = flags.iter().map(String::as_str);
    while let Some(flag) = flags.next() {
        let name = match flag {
            "-l" => flags.next().and_then(from_linker_name),
            "-L" | "-F" | "-R" | "-T" | "-u" | "-framework" | "-Xlinker" => {
                flags.next();
                None
            }
            _ if flag.starts_with("-l") => from_linker_name(&flag[2..]),
            _ if !flag.starts_with('-') => library_artifact_name(flag),
            _ => None,
        };
        if let Some(name) = name {
            push_unique(&mut names, name.to_owned());
        }
    }
    names
}

/// Removes repeated link flags without breaking static linking: a library
/// (`-lfoo`, `libfoo.a`, `libfoo.so`) keeps its *last* occurrence, so it
/// still comes after every library that needs it. Keep opaque linker options
/// in order, as successive `-Wl` or `-Xlinker` arguments can form a pair.
fn dedup_link_flags(flags: Vec<String>) -> Vec<String> {
    let takes_operand = |flag: &str| matches!(flag, "-Xlinker" | "-L" | "-l" | "-T" | "-u" | "-R");
    let library = |(i, flag): (usize, &String)| {
        (i == 0 || !takes_operand(&flags[i - 1]))
            && (flag.starts_with("-l") && flag.len() > 2
                || !flag.starts_with('-')
                    && (flag.ends_with(".a") || flag.ends_with(".so") || flag.contains(".so.")))
    };
    let mut last = HashMap::new();
    for (i, flag) in flags.iter().enumerate().filter(|&entry| library(entry)) {
        last.insert(flag, i);
    }
    let mut out: Vec<String> = Vec::new();
    for (i, flag) in flags.iter().enumerate() {
        let keep = if library((i, flag)) {
            last[flag] == i
        } else if (i == 0 || !takes_operand(&flags[i - 1]))
            && (flag.starts_with("-L") && flag.len() > 2 || flag == "-fopenmp")
        {
            !out.contains(flag)
        } else {
            true
        };
        if keep {
            out.push(flag.clone());
        }
    }
    out
}

fn push_unique(out: &mut Vec<String>, flag: String) {
    if !out.contains(&flag) {
        out.push(flag);
    }
}

fn push_pair(out: &mut Vec<String>, flag: &str, value: &str) {
    let exists = out.windows(2).any(|w| w[0] == flag && w[1] == value);
    if !exists {
        out.extend([flag.to_string(), value.to_string()]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifies_declared_linker_inputs_by_library_name() {
        let flags = [
            "-L",
            "/opt/lib/libdirectory.so",
            "-lcodec",
            "-l",
            "decoder",
            "-l:libcodec.so.3",
            "/opt/lib/libvendor.so.2.1",
            "/opt/lib/libplug.dll.a",
            "-Wl,-rpath,/opt/lib",
        ];
        assert_eq!(
            declared_library_names(&flags.map(str::to_owned)),
            ["codec", "decoder", "vendor", "plug"]
        );
    }

    #[test]
    fn header_name_candidates() {
        assert_eq!(candidates("SDL2/SDL.h"), vec!["SDL2", "SDL"]);
        assert_eq!(candidates("zlib.h"), vec!["zlib"]);
        assert_eq!(candidates("bzlib.h"), vec!["bzlib", "bzip2", "bz2"]);
        assert_eq!(candidates("fmt/fmt.h"), vec!["fmt"]);
        assert_eq!(normalize("gtk+-3.0"), "gtk30");
        assert_eq!(
            module_library("boost/json.hpp").as_deref(),
            Some("boost_json")
        );
        assert_eq!(
            module_library("boost/program_options/variables_map.hpp").as_deref(),
            Some("boost_program_options")
        );
        assert_eq!(module_library("zlib.h"), None);
    }

    #[test]
    fn reads_versions_from_folder_names() {
        assert_eq!(
            folder_version(Path::new("/usr/include/gtk-3.0")),
            vec![3, 0]
        );
        assert_eq!(folder_version(Path::new("/usr/include/SDL2")), vec![2]);
        assert_eq!(
            folder_version(Path::new("/usr/include/SDL")),
            Vec::<u32>::new()
        );
        assert!(folder_version(Path::new("glibmm-2.68")) > folder_version(Path::new("glibmm-2.4")));
    }

    #[test]
    fn qt_module_numbers_do_not_rank_as_versions() {
        let package = |name: &str, dir: &str| Package {
            name: name.into(),
            include_dirs: vec![PathBuf::from(dir)],
            cflags: vec![],
            libs: vec![],
            declared_libraries: vec![],
        };
        for (base, extension) in [("Core", "3DCore"), ("Gui", "3DInput")] {
            let base = package(&format!("Qt6{base}"), &format!("/usr/include/qt6/Qt{base}"));
            let extension = package(
                &format!("Qt6{extension}"),
                &format!("/usr/include/qt6/Qt{extension}"),
            );
            assert_eq!(
                compare_header_matches(
                    &(&base, &base.include_dirs[0]),
                    &(&extension, &extension.include_dirs[0]),
                ),
                Ordering::Less
            );
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
    fn picks_the_latest_version_of_a_header() {
        // foo-4.0 has more include folders, which used to make foo-3.0 win.
        let root = std::env::temp_dir().join(format!("easypp-latest-{}", std::process::id()));
        for v in ["foo-3.0", "foo-4.0", "extra"] {
            fs::create_dir_all(root.join(v).join("foo")).unwrap();
            fs::write(root.join(v).join("foo/foo.h"), "").unwrap();
        }
        let package = |name: &str, dirs: &[&str]| Package {
            name: name.into(),
            include_dirs: dirs.iter().map(|d| root.join(d)).collect(),
            cflags: vec![],
            libs: vec![],
            declared_libraries: vec![],
        };
        let snapshot = Snapshot {
            include_dirs: vec![],
            builtin_dirs: vec![],
            lib_dirs: vec![],
            default_lib_dirs: vec![],
            pc_dirs: vec![],
            packages: vec![
                package("foo-3.0", &["foo-3.0"]),
                package("foo-4.0", &["foo-4.0", "extra"]),
            ],
            pkg_config: false,
        };
        let system = System::new(snapshot, HashMap::new(), HashMap::new());
        assert_eq!(
            system.resolve("foo/foo.h"),
            Some(SysDep::Pkg("foo-4.0".into()))
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
    fn exact_package_names_win_over_normalized_aliases() {
        let root =
            std::env::temp_dir().join(format!("easypp-exact-package-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("foo-bar.h"), "").unwrap();
        let snapshot = Snapshot {
            include_dirs: vec![root.clone()],
            builtin_dirs: vec![],
            lib_dirs: vec![],
            default_lib_dirs: vec![],
            pc_dirs: vec![],
            packages: ["foobar", "foo-bar"]
                .into_iter()
                .map(|name| Package {
                    name: name.into(),
                    include_dirs: vec![],
                    cflags: vec![],
                    libs: vec![],
                    declared_libraries: vec![],
                })
                .collect(),
            pkg_config: false,
        };
        let system = System::new(snapshot, HashMap::new(), HashMap::new());
        assert_eq!(
            system.resolve("foo-bar.h"),
            Some(SysDep::Pkg("foo-bar".into()))
        );
        assert_eq!(system.package("foobar"), Some(SysDep::Pkg("foobar".into())));
        assert_eq!(system.package("FooBar"), Some(SysDep::Pkg("foobar".into())));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
    fn shared_x11_include_tree_selects_the_extension_package() {
        let root = std::env::temp_dir().join(format!("easypp-x11-packages-{}", std::process::id()));
        let cases = [
            ("X11/Xlib-xcb.h", "x11-xcb"),
            ("X11/extensions/sync.h", "xext"),
            ("X11/extensions/scrnsaver.h", "xscrnsaver"),
            ("X11/extensions/Xfixes.h", "xfixes"),
            ("xcb/sync.h", "xcb-sync"),
        ];
        for (header, _) in cases {
            let header = root.join(header);
            fs::create_dir_all(header.parent().unwrap()).unwrap();
            fs::write(header, "").unwrap();
        }
        let snapshot = Snapshot {
            include_dirs: vec![root.clone()],
            builtin_dirs: vec![],
            lib_dirs: vec![],
            default_lib_dirs: vec![],
            pc_dirs: vec![],
            packages: ["x11", "xcb"]
                .into_iter()
                .chain(cases.iter().map(|(_, package)| *package))
                .map(|name| Package {
                    name: name.into(),
                    include_dirs: vec![],
                    cflags: vec![],
                    libs: vec![],
                    declared_libraries: vec![],
                })
                .collect(),
            pkg_config: false,
        };
        let system = System::new(snapshot, HashMap::new(), HashMap::new());
        for (header, package) in cases {
            assert_eq!(system.resolve(header), Some(SysDep::Pkg(package.into())));
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
    fn resolves_packages_with_versioned_pkg_config_filenames() {
        let root =
            std::env::temp_dir().join(format!("easypp-versioned-packages-{}", std::process::id()));
        let header = "plist/plist.h";
        fs::create_dir_all(root.join("plist")).unwrap();
        fs::write(root.join(header), "").unwrap();
        let snapshot = Snapshot {
            include_dirs: vec![root.clone()],
            builtin_dirs: vec![],
            lib_dirs: vec![],
            default_lib_dirs: vec![],
            pc_dirs: vec![],
            packages: ["libplist++-2.0", "libplist-1.10", "libplist-2.0"]
                .into_iter()
                .map(|name| Package {
                    name: name.into(),
                    include_dirs: vec![],
                    cflags: vec![],
                    libs: vec![],
                    declared_libraries: vec![],
                })
                .collect(),
            pkg_config: false,
        };
        let system = System::new(snapshot, HashMap::new(), HashMap::new());
        assert_eq!(
            system.resolve(header),
            Some(SysDep::Pkg("libplist-2.0".into()))
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
    fn resolves_bzip2_with_or_without_pkg_config_metadata() {
        let root = std::env::temp_dir().join(format!("easypp-bzip2-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("bzlib.h"), "").unwrap();
        fs::write(root.join("libbz2.a"), "").unwrap();
        let mut snapshot = Snapshot {
            include_dirs: vec![root.clone()],
            builtin_dirs: vec![],
            lib_dirs: vec![root.clone()],
            default_lib_dirs: vec![root.clone()],
            pc_dirs: vec![],
            packages: vec![Package {
                name: "bzip2".into(),
                include_dirs: vec![],
                cflags: vec![],
                libs: vec!["-lbz2".into()],
                declared_libraries: vec!["bz2".into()],
            }],
            pkg_config: false,
        };
        let system = System::new(snapshot.clone(), HashMap::new(), HashMap::new());
        assert_eq!(system.resolve("bzlib.h"), Some(SysDep::Pkg("bzip2".into())));

        snapshot.packages.clear();
        let system = System::new(snapshot, HashMap::new(), HashMap::new());
        assert_eq!(
            system.resolve("bzlib.h"),
            Some(SysDep::Lib {
                name: "bz2".into(),
                dir: None,
            })
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn link_flags_are_deduplicated() {
        let paired = ["-Wl,-rpath", "-Wl,/a", "-Wl,-rpath", "-Wl,/b"];
        assert_eq!(dedup_link_flags(paired.map(String::from).into()), paired);
        let snapshot = Snapshot {
            include_dirs: vec![],
            builtin_dirs: vec![],
            lib_dirs: vec![],
            default_lib_dirs: vec![],
            pc_dirs: vec![],
            packages: vec![],
            pkg_config: false,
        };
        let system = System::new(snapshot, HashMap::new(), HashMap::new());
        let m = SysDep::Lib {
            name: "m".into(),
            dir: None,
        };
        let local = SysDep::Lib {
            name: "foo".into(),
            dir: Some("/usr/local/lib".into()),
        };
        // Static order: a, z, b, z must become a, b, z (z after both users).
        let lib = |n: &str| SysDep::Lib {
            name: n.into(),
            dir: None,
        };
        assert_eq!(
            system.link_flags(&[lib("a"), lib("z"), lib("b"), lib("z")]),
            vec!["-Wl,--as-needed", "-la", "-lb", "-lz"]
        );
        assert_eq!(
            dedup_link_flags(
                [
                    "-L/x",
                    "-lfoo",
                    "/p/libbar.a",
                    "-L/x",
                    "-lbaz",
                    "/p/libbar.a"
                ]
                .map(String::from)
                .into()
            ),
            vec!["-L/x", "-lfoo", "-lbaz", "/p/libbar.a"]
        );
        assert_eq!(
            system.link_flags(&[local, m.clone(), m]),
            vec![
                "-Wl,--as-needed",
                "-L/usr/local/lib",
                "-Wl,-rpath,/usr/local/lib",
                "-lfoo",
                "-lm"
            ]
        );
    }
}
