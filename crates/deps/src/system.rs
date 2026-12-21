//! System libraries.
//!
//! An `#include` that is not part of the project is looked up in the
//! compiler's own search folders (`/usr/local/include`, `/usr/include`, ...),
//! and mapped to a library:
//!
//! 1. a pkg-config package whose name matches the header (`<SDL2/SDL.h>` ->
//!    `sdl2`, `<curl/curl.h>` -> `libcurl`), or whose private include folder
//!    contains it (`<SDL.h>` lives in `/usr/include/SDL2`, owned by `sdl2`);
//! 2. otherwise a library in the linker's search path, such as `libfoo.so`,
//!    `libfoo.dylib`, `libfoo.dll.a`, `foo.lib` or `libfoo.a` for `<foo.h>`.
//!
//! Flags for packages come from `pkg-config` (which follows `Requires:`), or
//! from the `.pc` file itself when `pkg-config` is not installed. On Linux
//! the linker drops unnecessary shared libraries with `--as-needed`.

mod discovery;
mod scripts;

use self::discovery::query_pkg_flags;
pub use self::discovery::{Package, Snapshot, package_metadata, watched_packages};
pub(crate) use self::discovery::{pkg_config_command, pkg_variable, query_pkg_flag};

use easypp_core::{
    cross,
    source::{Lang, OPENMP_PRAGMA},
    toolchain, ui,
};
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};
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

fn pinned_package(name: &str) -> bool {
    HEADER_PROVIDERS
        .as_ref()
        .is_ok_and(|pins| pins.values().any(|pin| pin == name))
}

fn pinned_first<'a>(
    deps: impl Iterator<Item = &'a SysDep> + Clone,
) -> impl Iterator<Item = &'a SysDep> {
    let is_pinned = |dep: &&SysDep| matches!(dep, SysDep::Pkg(name) if pinned_package(name));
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
        include_dir: Option<PathBuf>,
    },
    /// OpenMP: `-fopenmp` when compiling and linking. Found from `<omp.h>` or
    /// from any `#pragma omp` line, since pragmas need no header.
    OpenMp,
    CudaRuntime,
    /// An installed CMake package matching a namespaced include.
    Component {
        package: String,
        component: String,
        include_dir: PathBuf,
        library: Option<String>,
    },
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
            SysDep::Component {
                package,
                component,
                library,
                ..
            } => library.as_ref().map_or_else(
                || format!("{package}::{component} (headers)"),
                |name| format!("-l{name}"),
            ),
            SysDep::Lib {
                name, dir: None, ..
            } => format!("-l{name}"),
            SysDep::Lib {
                name,
                dir: Some(dir),
                ..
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
    by_name: HashMap<String, usize>,
    by_exact_name: HashMap<String, usize>,
    versioned_packages: HashMap<String, (Vec<u32>, usize)>,
    managed_packages: Vec<usize>,
    resolved: RefCell<HashMap<String, Option<SysDep>>>,
    pkg_flags: RefCell<HashMap<String, Flags>>,
    component_flags: RefCell<HashMap<String, Vec<String>>>,
    component_packages: RefCell<HashMap<(PathBuf, String), Option<String>>>,
}

/// Conventional library directories next to an SDK's include directory,
/// including multiarch subdirectories on the compiler's library search path.
pub fn sdk_library_dirs<'a>(
    prefix: &Path,
    search: &'a [PathBuf],
) -> impl Iterator<Item = PathBuf> + 'a {
    let lib = prefix.join("lib");
    [lib.clone(), prefix.join("lib64")].into_iter().chain(
        search
            .iter()
            .filter(move |dir| dir.parent() == Some(&lib))
            .cloned(),
    )
}

fn has_library(dir: &Path, name: &str) -> bool {
    let suffixes: &[&str] = if cfg!(target_os = "macos") {
        &["dylib", "a"]
    } else if cfg!(windows) {
        &["dll.a", "a", "lib", "dll"]
    } else {
        &["so", "a"]
    };
    suffixes.iter().any(|ext| {
        dir.join(format!("lib{name}.{ext}")).is_file()
            || (cfg!(windows) && dir.join(format!("{name}.{ext}")).is_file())
    })
}

fn flag_dirs<'a>(flags: &'a [String], prefix: &'a str) -> impl Iterator<Item = &'a Path> {
    flags
        .iter()
        .filter_map(move |arg| arg.strip_prefix(prefix))
        .map(Path::new)
}

fn header_in_flags(flags: &[String], include: &str) -> Option<PathBuf> {
    flag_dirs(flags, "-I")
        .map(|dir| dir.join(include))
        .find(|path| path.is_file())
}

impl Package {
    fn has_header(&self, include: &str) -> bool {
        self.include_dirs
            .iter()
            .any(|dir| dir.join(include).is_file())
    }
}

impl Snapshot {
    fn into_system(self) -> System {
        System::new(self, HashMap::new(), HashMap::new())
    }
}

impl System {
    /// Asks the compiler and pkg-config from scratch.
    pub fn detect(cross: Option<&cross::Target>) -> System {
        cross
            .map_or_else(Snapshot::detect, Snapshot::detect_cross)
            .into_system()
    }

    pub fn detect_cached_host() -> System {
        Snapshot::detect_with_host_cache().into_system()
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
            snapshot,
            by_name,
            by_exact_name,
            versioned_packages,
            managed_packages,
            resolved: RefCell::new(resolved),
            pkg_flags: RefCell::new(pkg_flags),
            component_flags: RefCell::new(HashMap::new()),
            component_packages: RefCell::default(),
        }
    }

    pub fn into_snapshot(self) -> Snapshot {
        self.snapshot
    }

    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    /// CMake configs can appear or disappear inside an existing SDK directory.
    /// Keep these lookups local to this run instead of persisting stale answers.
    pub fn answers(&self) -> Answers {
        let mut headers = self.resolved.borrow().clone();
        let packages = self.component_packages.borrow();
        let namespaces: BTreeSet<_> = packages.keys().map(|(_, name)| name.as_str()).collect();
        if !namespaces.is_empty() {
            headers.retain(|include, _| {
                !include
                    .split_once('/')
                    .is_some_and(|(name, _)| namespaces.contains(name))
            });
        }
        (headers, self.pkg_flags.borrow().clone())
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
            SysDep::Component {
                library: Some(name),
                ..
            } => std::slice::from_ref(name),
            _ => &[],
        }
    }

    fn compiler_header_dir(&self, include: &str) -> Option<&PathBuf> {
        self.snapshot
            .include_dirs
            .iter()
            .find(|dir| dir.join(include).is_file())
    }

    /// Headers found by the compiler outside its built-in and standard library paths.
    pub fn is_system_header(&self, include: &str) -> bool {
        self.compiler_header_dir(include)
            .is_some_and(|dir| !self.snapshot.builtin_dirs.contains(dir))
    }

    /// Check whether the current compiler and dependency resolver can use a header.
    pub fn has_header(&self, include: &str) -> bool {
        if let Some(name) = pinned_provider(include) {
            // A pin can expose headers through Requires, which the raw .pc
            // reader cannot see. Use the same expanded flags as the build.
            return self.by_exact_name.contains_key(name)
                && self
                    .try_flags_for(name)
                    .is_ok_and(|(flags, _)| header_in_flags(&flags, include).is_some());
        }
        let compiler_header = self.compiler_header_dir(include).is_some();
        match self.resolve(include) {
            Some(SysDep::Pkg(name)) => {
                let package = &self.snapshot.packages[self.by_exact_name[&name]];
                (compiler_header || package.has_header(include))
                    && self.try_flags_for(&name).is_ok()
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
            (Lang::C, "probe.c", "-std=c23"),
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
        matches.sort_by(|a, b| compare_header_matches(include, a, b));
        let provider_header = pinned_provider(include)
            .filter(|_| selected.is_some())
            .and_then(|name| header_in_flags(&self.flags_for(name).0, include))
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
            .compiler_header_dir(include)
            .map(|dir| dir.join(include));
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
                self.exact_package(name),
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
            if self
                .by_exact_name
                .get(&name)
                .is_some_and(|&index| self.snapshot.packages[index].has_header(include))
            {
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
                    include_dir: None,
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
            .filter(|p| p.has_header(include));
        if let Some(first) = managed_matches.next() {
            // Components such as gtest and gmock can share an include directory.
            let names: Vec<_> = candidates(include).into_iter().map(normalize).collect();
            let rank = |p: &Package| {
                let key = normalize(&p.name);
                names.iter().position(|name| *name == key)
            };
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
        if let Some(dir) = self.compiler_header_dir(include) {
            if self.snapshot.builtin_dirs.contains(dir) {
                return (None, "compiler builtin header");
            }
            if let Some(pkg) = self.package_named_like(include) {
                return (
                    Some(pkg),
                    "header is in compiler search paths; provider matches its name",
                );
            }
            let provider = self.infer_library(include, dir);
            if matches!(provider, Some(SysDep::Component { .. })) {
                return (
                    provider,
                    "installed CMake package matches the include namespace",
                );
            }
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
        // SDL), then a package named for the include prefix when SDKs
        // share a directory, then the fewest folders, then the shortest
        // name (gtk4 over gtk4-x11, which share gtk-4.0).
        let provider = self
            .header_matches(include)
            .filter(|(package, _)| !crate::qt::is_unsupported_package(&package.name))
            .min_by(|a, b| compare_header_matches(include, a, b))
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
            SysDep::Lib {
                name,
                dir,
                include_dir,
            } if matches!(name.as_str(), "gtest" | "gmock") => vec![
                SysDep::Lib {
                    name: format!("{name}_main"),
                    include_dir: include_dir.clone(),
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
                self.package(c)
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
        self.package(&module_library(include)?)
    }

    fn infer_library(&self, include: &str, include_dir: &Path) -> Option<SysDep> {
        let module = module_library(include);
        let found = module
            .as_deref()
            .into_iter()
            .chain(candidates(include))
            .find_map(|name| {
                let dir = self
                    .snapshot
                    .lib_dirs
                    .iter()
                    .find(|dir| has_library(dir, name))?;
                Some((name, dir))
            });
        // Keep explicit linker directories and monolithic libraries intact.
        // A package can also export components that have no native library.
        if let Some((namespace, component)) = module_parts(include)
            && include_dir.ends_with("include")
            && found.is_none_or(|(name, dir)| {
                module.as_deref() == Some(name) && self.snapshot.default_lib_dirs.contains(dir)
            })
            && component
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_')
            && let Some(package) = self.component_package(include_dir.parent()?, namespace)
        {
            return Some(SysDep::Component {
                package,
                component: component.into(),
                include_dir: include_dir.to_owned(),
                library: found.map(|(name, _)| name.to_owned()),
            });
        }
        let (name, dir) = found?;
        Some(SysDep::Lib {
            name: name.into(),
            include_dir: Some(include_dir.to_owned()),
            dir: (!self.snapshot.default_lib_dirs.contains(dir)).then(|| dir.clone()),
        })
    }

    fn component_package(&self, prefix: &Path, namespace: &str) -> Option<String> {
        // Several components (and many headers) can share one package.
        self.component_packages
            .borrow_mut()
            .entry((prefix.to_owned(), namespace.to_owned()))
            .or_insert_with(|| self.snapshot.component_package(prefix, namespace))
            .clone()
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
                SysDep::Lib { .. } | SysDep::Component { .. } | SysDep::CudaRuntime => {}
            }
        }
        // Qt is built with QT_REDUCE_RELOCATIONS: code using it must be -fPIC.
        if deps.iter().any(crate::qt::is_qt) {
            push_unique(&mut out, "-fPIC".into());
        }
        out
    }

    /// Reuse the discovered packages when writing metadata for CMake-only providers.
    pub fn native_flags(&self, deps: &BTreeSet<SysDep>) -> Flags {
        let native: BTreeSet<_> = deps
            .iter()
            .filter(|dep| matches!(dep, SysDep::Pkg(name) if crate::kde::is_native(name)))
            .cloned()
            .collect();
        if native.is_empty() {
            return Flags::default();
        }
        let compile = self.compile_flags(&native);
        (
            compile,
            self.link_flags(&native.into_iter().collect::<Vec<_>>()),
        )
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
        if header_in_flags(&self.flags_for(name).0, include).is_none() {
            return Err(format!(
                "pkg-config package {name:?} pinned for <{include}> by EASYPP_HEADER_PROVIDERS does not expose that header through its include flags"
            ));
        }
        Ok(())
    }

    /// Linker flags, in the order given (dependents before dependencies).
    pub fn link_flags(&self, deps: &[SysDep]) -> Vec<String> {
        if deps
            .iter()
            .all(|dep| matches!(dep, SysDep::Component { library: None, .. }))
        {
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
                        let option = if cfg!(target_os = "linux") {
                            "-Wl,--disable-new-dtags,-rpath"
                        } else {
                            "-Wl,-rpath"
                        };
                        for dir in flag_dirs(&flags, "-L").filter(|dir| dir.is_absolute()) {
                            all.push(format!("{option},{}", dir.display()));
                        }
                    } else {
                        all.extend(self.component_link_flags(name, &flags));
                    }
                    all.extend(flags);
                }
                SysDep::Lib { name, dir, .. } => {
                    if let Some(dir) = dir {
                        all.push(format!("-L{}", dir.display()));
                        if !cfg!(windows) {
                            all.push(format!("-Wl,-rpath,{}", dir.display()));
                        }
                    }
                    all.push(format!("-l{name}"));
                }
                SysDep::OpenMp => all.push("-fopenmp".into()),
                SysDep::Component { library, .. } => {
                    all.extend(library.iter().map(|name| format!("-l{name}")))
                }
                SysDep::CudaRuntime => {}
            }
        }
        dedup_link_flags(all)
    }

    /// Some projects publish their headers under one include directory, but
    /// split their symbols across several pkg-config packages. Offer those
    /// libraries to the linker as candidates; --as-needed drops unused ones.
    fn component_link_flags(&self, name: &str, libs: &[String]) -> Vec<String> {
        if !cfg!(target_os = "linux") || !self.snapshot.pkg_config || pinned_package(name) {
            return Vec::new();
        }
        if let Some(flags) = self.component_flags.borrow().get(name) {
            return flags.clone();
        }
        let base = &self.snapshot.packages[self.by_exact_name[name]];
        let mut flags = Vec::new();
        if let [base_library] = base.declared_libraries.as_slice() {
            let base_flag = format!("-l{base_library}");
            let mut pkg_flags = self.pkg_flags.borrow_mut();
            for package in &self.snapshot.packages {
                if package.name.len() <= name.len()
                    || !package.name.starts_with(name)
                    || package.cflags != base.cflags
                    || crate::dependency::provider(&package.name).is_some()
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
                if !pkg_flags.contains_key(&package.name) {
                    let Ok(expanded) = query_pkg_flags(&package.name, pkg_config_command) else {
                        continue;
                    };
                    pkg_flags.insert(package.name.clone(), expanded);
                }
                let expanded = &pkg_flags[&package.name].1;
                // Require a link to the base package and reject components
                // with extra link flags or search paths of their own.
                if expanded.contains(&base_flag)
                    && expanded.contains(&flag)
                    && expanded
                        .iter()
                        .all(|arg| arg == &flag || libs.contains(arg))
                    && flag_dirs(libs, "-L")
                        .chain(self.snapshot.lib_dirs.iter().map(PathBuf::as_path))
                        .any(|dir| has_library(dir, library))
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

    /// Packages whose library search paths can be refreshed by pkgconf.
    /// Some versions also copy Cflags from Requires.internal with --static.
    /// Never opt in a package that supplies definitions or compiler options.
    pub fn relocatable_link_package<'a>(&self, dep: &'a SysDep) -> Option<&'a str> {
        let SysDep::Pkg(name) = dep else { return None };
        if !self.snapshot.pkg_config || crate::kde::is_native(name) || pinned_package(name) {
            return None;
        }
        let (compile, link) = self.try_flags_for(name).ok()?;
        (compile.iter().all(|arg| arg.starts_with("-I"))
            && link.iter().any(|arg| arg.starts_with("-L")))
        .then_some(name)
    }

    fn flags_for(&self, name: &str) -> Flags {
        self.try_flags_for(name).unwrap_or_else(|e| {
            ui::warn(&format!(
                "pkg-config failed for '{name}', using its .pc file as is: {e}"
            ));
            let package = &self.snapshot.packages[self.by_exact_name[name]];
            (package.cflags.clone(), package.libs.clone())
        })
    }

    // Probes must not mistake fallback flags for a successful pkg-config query.
    fn try_flags_for(&self, name: &str) -> Result<Flags, String> {
        if let Some(flags) = self.pkg_flags.borrow().get(name) {
            return Ok(flags.clone());
        }
        let package = &self.snapshot.packages[self.by_exact_name[name]];
        let flags = if let Some(module) = crate::qt::private_module(name) {
            let (mut cflags, libs) = self.flags_for(&format!("Qt6{module}"));
            let version = package.include_dirs[0].file_name().unwrap();
            let private_includes: Vec<_> = flag_dirs(&cflags, "-I")
                .filter_map(|dir| discovery::qt_private_dir(dir, version))
                .flat_map(|dir| {
                    let module = dir.parent().unwrap().file_name().unwrap();
                    let legacy = dir.join(module);
                    [dir, legacy]
                })
                .map(|dir| format!("-I{}", dir.display()))
                .collect();
            cflags.extend(private_includes);
            (cflags, libs)
        } else if self.snapshot.pkg_config && !crate::kde::is_native(name) {
            query_pkg_flags(name, pkg_config_command)?
        } else {
            (package.cflags.clone(), package.libs.clone())
        };
        self.pkg_flags
            .borrow_mut()
            .insert(name.to_string(), flags.clone());
        Ok(flags)
    }
}

/// Names a header might be named after: `SDL2/SDL.h` -> [SDL2, SDL].
fn candidates(include: &str) -> Vec<&str> {
    let path = Path::new(include);
    // Xlib extensions share the X11 include tree but have distinct link libraries.
    let mut out = match include {
        "X11/Xlib-xcb.h" => vec!["x11-xcb", "X11-xcb"],
        "X11/extensions/sync.h" => vec!["xext", "Xext"],
        "X11/extensions/scrnsaver.h" => vec!["xscrnsaver", "Xss"],
        _ => Vec::new(),
    };
    let mut stem = path.file_stem().and_then(|name| name.to_str());
    if include.starts_with("X11/extensions/") {
        out.extend(stem.take());
    }
    if include.contains('/')
        && let Some(first) = path.components().next()
    {
        out.extend(first.as_os_str().to_str());
    }
    // A bare basename (e.g. json.pc for <vendor/json.hpp>) is not
    // evidence of ownership. Keep the namespace for nested headers.
    if !include.contains('/') {
        out.extend(stem);
    }
    if include == "bzlib.h" {
        // The bzip2 pkg-config package links libbz2. Some installs ship
        // the header and library without a .pc file.
        out.extend(["bzip2", "bz2"]);
    }
    out.dedup();
    out
}

/// `prefix_module` for `<prefix/module.hpp>` or `<prefix/module/...>`, the
/// naming used by Boost (`libboost_json`) and Abseil (`libabsl_strings`).
fn module_library(include: &str) -> Option<String> {
    let (prefix, module) = module_parts(include)?;
    Some(format!("{prefix}_{module}"))
}

fn module_parts(include: &str) -> Option<(&str, &str)> {
    let mut parts = Path::new(include).components();
    let prefix = parts.next()?.as_os_str().to_str()?;
    let second = Path::new(parts.next()?.as_os_str());
    let module = second.file_stem()?.to_str()?;
    Some((prefix, module))
}

/// Rank matches by path depth, include version, GTK variant and package specificity.
fn compare_header_matches(
    include: &str,
    (left, left_dir): &(&Package, &Path),
    (right, right_dir): &(&Package, &Path),
) -> Ordering {
    right_dir
        .components()
        .count()
        .cmp(&left_dir.components().count())
        .then_with(|| include_version(right, right_dir).cmp(&include_version(left, left_dir)))
        .then_with(|| gtk_variant(right_dir).cmp(&gtk_variant(left_dir)))
        .then_with(|| {
            let prefix = include.split_once('/').map(|(name, _)| name);
            let matches = |p: &Package| prefix.is_some_and(|s| p.name.eq_ignore_ascii_case(s));
            matches(right).cmp(&matches(left))
        })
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

/// Read versions from include folders such as gtk-4.0, glibmm-2.68 and SDL2.
/// Package names can be misleading (gdk-x11-3.0 would give version 11).
fn folder_version(dir: &Path) -> Vec<u32> {
    dir.file_name()
        .map_or_else(Vec::new, |name| version(&name.to_string_lossy()))
}

/// The first number in a name, as a version: `gtk-3.0` -> [3, 0].
fn version(name: &str) -> Vec<u32> {
    name.trim_start_matches(|c: char| !c.is_ascii_digit())
        .split(|c: char| !c.is_ascii_digit() && c != '.')
        .next()
        .unwrap_or_default()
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

fn is_numeric_version(version: &str) -> bool {
    version
        .split('.')
        .all(|part| !part.is_empty() && part.bytes().all(|ch| ch.is_ascii_digit()))
}

pub(crate) fn library_artifact_name(path: &str) -> Option<&str> {
    let file = Path::new(path).file_name()?.to_str()?;
    let stem = [".so", ".dll.a", ".a", ".dylib", ".lib", ".dll", ".tbd"]
        .into_iter()
        .find_map(|suffix| file.strip_suffix(suffix))
        .or_else(|| {
            let (stem, version) = file.rsplit_once(".so.")?;
            is_numeric_version(version).then_some(stem)
        })?;
    let name = stem.strip_prefix("lib").unwrap_or(stem);
    (!name.is_empty()).then_some(name)
}

enum LinkInput<'a> {
    Search(&'a Path),
    Library(&'a str),
    Script(&'a str),
    VersionScript(&'a str),
    File(&'a str),
}

fn linker_arguments(flags: &[String]) -> impl Iterator<Item = LinkInput<'_>> {
    let mut flags = flags.iter().map(String::as_str);
    std::iter::from_fn(move || {
        loop {
            let arg = flags.next()?;
            let (option, value) = arg
                .split_once('=')
                .map_or((arg, None), |(key, value)| (key, Some(value)));
            let item = match option {
                "--version-script" => LinkInput::VersionScript(value.or_else(|| flags.next())?),
                "--script" | "--default-script" => {
                    LinkInput::Script(value.or_else(|| flags.next())?)
                }
                "--library-path" => LinkInput::Search(Path::new(value.or_else(|| flags.next())?)),
                "--library" => LinkInput::Library(value.or_else(|| flags.next())?),
                // Section address options also start with -T.
                "-Ttext" | "-Tdata" | "-Tbss" | "-Ttext-segment" | "-Trodata-segment"
                | "-Tldata-segment" | "-F" | "-R" | "-u" | "-framework" | "-Xlinker" | "-o"
                | "-rpath" | "--rpath" | "-rpath-link" | "--rpath-link" | "-soname"
                | "--soname" | "-install_name" | "--out-implib" | "-Map" => {
                    value.or_else(|| flags.next())?;
                    continue;
                }
                "-T" | "-dT" if value.is_none() => LinkInput::Script(flags.next()?),
                "-L" if value.is_none() => LinkInput::Search(Path::new(flags.next()?)),
                "-l" if value.is_none() => LinkInput::Library(flags.next()?),
                _ if arg.starts_with("-T") => LinkInput::Script(&arg[2..]),
                _ if arg.starts_with("-L") => LinkInput::Search(Path::new(&arg[2..])),
                _ if arg.starts_with("-l") => LinkInput::Library(&arg[2..]),
                _ if !arg.starts_with('-') => LinkInput::File(arg),
                _ => continue,
            };
            return Some(item);
        }
    })
}

/// Explicit library directories in the order seen by the linker.
pub fn library_search_dirs(flags: &[String]) -> impl Iterator<Item = &Path> {
    linker_arguments(flags).filter_map(|input| match input {
        LinkInput::Search(path) => Some(path),
        _ => None,
    })
}

/// Windows SDKs can be linked by a direct import archive or DLL path,
/// without adding its directory to the linker's search path.
pub fn dll_search_dirs(flags: &[String]) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for input in linker_arguments(flags) {
        let dir = match input {
            LinkInput::Search(dir) => dir,
            LinkInput::File(file) => {
                let path = Path::new(file);
                if !path.extension().is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("lib")
                        || ext.eq_ignore_ascii_case("a")
                        || ext.eq_ignore_ascii_case("dll")
                }) {
                    continue;
                }
                let Some(parent) = path.parent() else {
                    continue;
                };
                parent
            }
            LinkInput::Library(_) | LinkInput::Script(_) | LinkInput::VersionScript(_) => continue,
        };
        if let Some(prefix) = dir.parent()
            && dir.file_name().is_some_and(|name| {
                name.eq_ignore_ascii_case("lib") || name.eq_ignore_ascii_case("lib64")
            })
        {
            dirs.push(prefix.join("bin"));
        }
        dirs.push(dir.to_owned());
    }
    dirs
}

/// Watch explicit search directories too: removing a candidate can
/// change the selected library even when all remaining files are old.
/// Return the script that prevents reliable dependency tracking on failure.
pub fn link_inputs(flags: &[String], native: bool) -> Result<Vec<PathBuf>, PathBuf> {
    let flags = toolchain::expanded_link_flags(flags);
    let mut inputs = Vec::new();
    let mut dirs = Vec::new();
    let mut names = Vec::new();
    let mut scripts = Vec::new();
    let mut version_scripts = Vec::new();
    for arg in linker_arguments(&flags) {
        match arg {
            LinkInput::File(file)
                if library_artifact_name(file).is_some()
                    || file.ends_with(".o")
                    || file.ends_with(".obj") =>
            {
                inputs.push(PathBuf::from(file))
            }
            LinkInput::File(path) if path.ends_with(".ld") || path.ends_with(".lds") => {
                scripts.push(PathBuf::from(path));
            }
            LinkInput::Script(path) => scripts.push(PathBuf::from(path)),
            LinkInput::VersionScript(path) => version_scripts.push(PathBuf::from(path)),
            LinkInput::File(_) => (),
            LinkInput::Search(dir) => dirs.push(dir.to_owned()),
            LinkInput::Library(name) => {
                if let Some(exact) = name.strip_prefix(':') {
                    names.push(exact.to_owned());
                } else {
                    names.extend(
                        ["so", "a", "dylib", "dll.a"].map(|ext| format!("lib{name}.{ext}")),
                    );
                    if cfg!(windows) {
                        names.extend(
                            ["a", "dll.a", "lib", "dll"].map(|ext| format!("{name}.{ext}")),
                        );
                        names.extend(["lib", "dll"].map(|ext| format!("lib{name}.{ext}")));
                    }
                }
            }
        }
    }
    if native
        && (!names.is_empty() || !scripts.is_empty() || !version_scripts.is_empty())
        && let Some(paths) = std::env::var_os("LIBRARY_PATH")
    {
        dirs.extend(std::env::split_paths(&paths));
    }
    scripts::add_inputs(scripts, &dirs, &mut inputs)?;
    for map in version_scripts {
        let path = scripts::resolve(map, &dirs, &mut inputs);
        inputs.push(path);
    }
    if !names.is_empty() {
        for dir in dirs {
            let parent = dir
                .ancestors()
                .find(|p| p.is_dir())
                .unwrap_or(Path::new("."));
            inputs.push(parent.to_owned());
            inputs.extend(
                names
                    .iter()
                    .map(|name| dir.join(name))
                    .filter(|path| path.is_file()),
            );
        }
    }
    Ok(inputs)
}

fn declared_library_names(flags: &[String]) -> Vec<String> {
    let mut names = Vec::new();
    for arg in linker_arguments(flags) {
        let name = match arg {
            LinkInput::Library(name) => match name.strip_prefix(':') {
                Some(file) => library_artifact_name(file),
                None => (!name.is_empty()).then_some(name),
            },
            LinkInput::File(path) => library_artifact_name(path),
            LinkInput::Search(_) | LinkInput::Script(_) | LinkInput::VersionScript(_) => None,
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
    let mut keep = vec![true; flags.len()];
    let mut last = HashMap::new();
    for (i, flag) in flags.iter().enumerate() {
        let operand = i > 0 && takes_operand(&flags[i - 1]);
        if flag.starts_with("-L") && flag.len() > 2 || flag == "-fopenmp" {
            keep[i] = last.insert(flag, i).is_none() || operand;
        } else if !operand
            && (flag.starts_with("-l") && flag.len() > 2
                || !flag.starts_with('-')
                    && (flag.ends_with(".a") || flag.ends_with(".so") || flag.contains(".so.")))
            && let Some(previous) = last.insert(flag, i)
        {
            keep[previous] = false;
        }
    }
    flags
        .into_iter()
        .zip(keep)
        .filter_map(|(flag, keep)| keep.then_some(flag))
        .collect()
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

    fn packages<'a>(dir: &Path, names: impl IntoIterator<Item = &'a str>) -> Snapshot {
        Snapshot {
            include_dirs: vec![dir.to_owned()],
            packages: names
                .into_iter()
                .map(|name| Package {
                    name: name.into(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn dll_paths_include_direct_link_inputs_in_order() {
        let flags = [
            "-Lfirst/lib",
            "-lcodec",
            "SDK path/lib64/libcodec.dll.a",
            "-L",
            "other",
            "third/LIB/codec.LIB",
            "last/codec.dll",
            "-Xlinker",
            "ignored/option.lib",
            "objects/app.obj",
        ];
        assert_eq!(
            dll_search_dirs(&flags.map(str::to_owned)),
            [
                "first/bin",
                "first/lib",
                "SDK path/bin",
                "SDK path/lib64",
                "other",
                "third/bin",
                "third/LIB",
                "last"
            ]
            .map(PathBuf::from)
        );
    }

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
    fn distinguishes_linker_scripts_from_addresses_and_output_files() {
        let flags = [
            "-Wl,-Ttext=0x10000,-Tdata,0x20000,-Tbss=0x30000",
            "-Wl,-Ttext-segment=0x40000,-Map,output.ld",
            "-Wl,--default-script=default",
            "-Ttextual",
            "values.ld",
            "memory.lds",
            "--version-script",
            "symbols.lib",
        ]
        .map(str::to_owned);
        assert_eq!(
            link_inputs(&flags, false).unwrap(),
            [
                "default",
                "textual",
                "values.ld",
                "memory.lds",
                "symbols.lib"
            ]
            .map(PathBuf::from)
        );
        assert!(dll_search_dirs(&flags).is_empty());
        assert!(declared_library_names(&flags).is_empty());
    }

    #[test]
    fn distinguishes_forwarded_inputs_from_linker_option_values() {
        let flags = [
            "-Wl,-soname,libapi.so",
            "-Wl,-rpath,libdir.so",
            "-Xlinker",
            "--out-implib",
            "-Xlinker",
            "libapi.dll.a",
            "-Wl,libvendor.a",
            "file,with,commas.o",
        ];
        assert_eq!(
            link_inputs(&flags.map(str::to_owned), false).unwrap(),
            [
                PathBuf::from("libvendor.a"),
                PathBuf::from("file,with,commas.o")
            ]
        );
    }

    #[test]
    fn header_name_candidates() {
        assert_eq!(candidates("SDL2/SDL.h"), vec!["SDL2"]);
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
            ..Default::default()
        };
        for (base, extension) in [("Core", "3DCore"), ("Gui", "3DInput")] {
            let base = package(&format!("Qt6{base}"), &format!("/usr/include/qt6/Qt{base}"));
            let extension = package(
                &format!("Qt6{extension}"),
                &format!("/usr/include/qt6/Qt{extension}"),
            );
            assert_eq!(
                compare_header_matches(
                    "QtGlobal",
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
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for v in ["foo-3.0", "foo-4.0", "extra"] {
            fs::create_dir_all(root.join(v).join("foo")).unwrap();
            fs::write(root.join(v).join("foo/foo.h"), "").unwrap();
        }
        let package = |name: &str, dirs: &[&str]| Package {
            name: name.into(),
            include_dirs: dirs.iter().map(|d| root.join(d)).collect(),
            ..Default::default()
        };
        let system = Snapshot {
            packages: vec![
                package("foo-3.0", &["foo-3.0"]),
                package("foo-4.0", &["foo-4.0", "extra"]),
            ],
            ..Default::default()
        }
        .into_system();
        assert_eq!(
            system.resolve("foo/foo.h"),
            Some(SysDep::Pkg("foo-4.0".into()))
        );
    }

    #[test]
    #[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
    fn exact_package_names_win_over_normalized_aliases() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("foo-bar.h"), "").unwrap();
        let system = packages(root, ["foobar", "foo-bar"]).into_system();
        assert_eq!(
            system.resolve("foo-bar.h"),
            Some(SysDep::Pkg("foo-bar".into()))
        );
        assert_eq!(system.package("foobar"), Some(SysDep::Pkg("foobar".into())));
        assert_eq!(system.package("FooBar"), Some(SysDep::Pkg("foobar".into())));
    }

    #[test]
    #[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
    fn shared_x11_include_tree_selects_the_extension_package() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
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
        let names = ["x11", "xcb"]
            .into_iter()
            .chain(cases.iter().map(|(_, package)| *package));
        let system = packages(root, names).into_system();
        for (header, package) in cases {
            assert_eq!(system.resolve(header), Some(SysDep::Pkg(package.into())));
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
    fn resolves_packages_with_versioned_pkg_config_filenames() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let header = "plist/plist.h";
        fs::create_dir_all(root.join("plist")).unwrap();
        fs::write(root.join(header), "").unwrap();
        let system =
            packages(root, ["libplist++-2.0", "libplist-1.10", "libplist-2.0"]).into_system();
        assert_eq!(
            system.resolve(header),
            Some(SysDep::Pkg("libplist-2.0".into()))
        );
    }

    #[test]
    #[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
    fn component_metadata_follows_multiarch_search_paths_and_config_changes() {
        let sdk = tempfile::tempdir().unwrap();
        let include = sdk.path().join("include");
        let lib = sdk.path().join("lib/test-triplet");
        let config = lib.join("cmake/Quartz-2.0/QuartzConfig.cmake");
        let header = "quartz/view/detail.hpp";
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        fs::create_dir_all(include.join("quartz/view")).unwrap();
        fs::write(include.join(header), "").unwrap();
        let mut snapshot = packages(&include, ["view", "detail"]);
        snapshot.lib_dirs.push(lib);
        let mut answers = Answers::default();
        for installed in [false, true, false] {
            if installed {
                fs::write(&config, "").unwrap();
            } else if config.exists() {
                fs::remove_file(&config).unwrap();
            }
            let system = System::new(snapshot.clone(), answers.0, answers.1);
            assert_eq!(
                system.resolve(header),
                installed.then(|| SysDep::Component {
                    package: "Quartz".into(),
                    component: "view".into(),
                    include_dir: include.clone(),
                    library: None,
                })
            );
            answers = system.answers();
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
    fn boost_components_ignore_unrelated_packages_and_libraries() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let include = root.join("include");
        fs::create_dir_all(include.join("boost/system")).unwrap();
        fs::create_dir_all(root.join("lib/cmake/Boost-1.92.0")).unwrap();
        fs::write(root.join("lib/cmake/Boost-1.92.0/BoostConfig.cmake"), "").unwrap();
        let mut snapshot = packages(
            &include,
            ["asio", "json", "program_options", "system_error"],
        );
        snapshot.lib_dirs.push(root.to_owned());
        snapshot.default_lib_dirs.push(root.to_owned());
        for header in [
            "asio.hpp",
            "json.hpp",
            "program_options.hpp",
            "system/system_error.hpp",
        ] {
            fs::write(include.join("boost").join(header), "").unwrap();
        }
        for lib in [
            "boost_json",
            "boost_program_options",
            "asio",
            "system_error",
        ] {
            fs::write(root.join(format!("lib{lib}.a")), "").unwrap();
        }
        let system = snapshot.clone().into_system();
        for (header, component, compiled) in [
            ("asio.hpp", "asio", false),
            ("system/system_error.hpp", "system", false),
            ("json.hpp", "json", true),
            ("program_options.hpp", "program_options", true),
        ] {
            let header = format!("boost/{header}");
            let dep = system.resolve(&header).unwrap();
            let names = compiled.then(|| format!("boost_{component}"));
            let flags = system.link_flags(std::slice::from_ref(&dep));
            if compiled {
                assert!(flags.contains(&format!("-lboost_{component}")));
            } else {
                assert!(flags.is_empty());
            }
            assert_eq!(
                system.inferred_library_names(&header, &dep),
                names.as_slice()
            );
            assert_eq!(
                dep,
                SysDep::Component {
                    package: "Boost".into(),
                    component: component.into(),
                    include_dir: include.clone(),
                    library: names,
                }
            );
        }
        snapshot.default_lib_dirs.clear();
        assert_eq!(
            snapshot.clone().into_system().resolve("boost/json.hpp"),
            Some(SysDep::Lib {
                name: "boost_json".into(),
                include_dir: Some(include.clone()),
                dir: Some(root.to_owned()),
            })
        );
        snapshot.packages.push(Package {
            name: "boost_json".into(),
            ..Default::default()
        });
        assert_eq!(
            snapshot.into_system().resolve("boost/json.hpp"),
            Some(SysDep::Pkg("boost_json".into()))
        );
    }

    #[test]
    #[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
    fn resolves_bzip2_with_or_without_pkg_config_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("bzlib.h"), "").unwrap();
        fs::write(root.join("libbz2.a"), "").unwrap();
        let mut snapshot = packages(root, ["bzip2"]);
        snapshot.lib_dirs.push(root.to_owned());
        snapshot.default_lib_dirs.push(root.to_owned());
        snapshot.packages[0].libs.push("-lbz2".into());
        snapshot.packages[0].declared_libraries.push("bz2".into());
        let system = snapshot.clone().into_system();
        assert_eq!(system.resolve("bzlib.h"), Some(SysDep::Pkg("bzip2".into())));

        snapshot.packages.clear();
        let system = snapshot.into_system();
        assert_eq!(
            system.resolve("bzlib.h"),
            Some(SysDep::Lib {
                name: "bz2".into(),
                include_dir: Some(root.to_owned()),
                dir: None,
            })
        );
    }

    #[test]
    fn link_flags_are_deduplicated() {
        for paired in [
            ["-Wl,-rpath", "-Wl,/a", "-Wl,-rpath", "-Wl,/b"],
            ["-L/a", "-Xlinker", "-L/a", "-lm"],
            ["-Xlinker", "-lm", "-la", "-lm"],
        ] {
            assert_eq!(dedup_link_flags(paired.map(String::from).into()), paired);
        }
        let system = Snapshot::default().into_system();
        let local = SysDep::Lib {
            name: "foo".into(),
            include_dir: None,
            dir: Some("/usr/local/lib".into()),
        };
        // Static order: a, z, b, z must become a, b, z (z after both users).
        let lib = |n: &str| SysDep::Lib {
            name: n.into(),
            include_dir: None,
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
            system.link_flags(&[local, lib("m"), lib("m")]),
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
