//! Project discovery: finds libraries, executables and tests by looking at the
//! folder layout, and works out which internal and system libraries each one
//! needs by scanning `#include` directives.
//!
//! ```text
//! project_root/
//!     src/
//!         thirdparty/     header-only third-party code (added with -isystem)
//!         libs/<name>/    one static library per folder
//!         bin/            one executable per file (or per sub-folder)
//!         tests/          one test executable per file (or per sub-folder)
//! ```

mod abi;
pub use abi::recognized_abi_flags;
mod include_probe;
mod includes;

use crate::{
    builder::generator_hook,
    cache::{Cache, IncludeIndex},
};
use easypp_core::{
    layout::{
        BIN_DIR, ExecutableSelection, FIRMWARE_DIR, KERNEL_DIR, LIBS_DIR, NameFilter, TESTS_DIR,
        THIRDPARTY_DIR, sorted_entries, walk,
    },
    options::Options,
    project_config,
    source::{Lang, executable_name, thirdparty_files, thirdparty_include_root},
    toolchain, ui,
};
use easypp_deps::{
    codegen, dependency, gettext, grammar, qt,
    system::{Flags, SysDep, System},
};
use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

pub use crate::builder::generator_hook::{
    GENERATOR_RUNNER, Generated, Generation, GeneratorExport, SCRIPT as GENERATOR_SCRIPT,
    exists as has_generator,
};

/// All components participating in one invocation of the generator graph.
pub struct BuildSelection {
    pub userspace: Option<ExecutableSelection>,
    pub firmware: bool,
    pub kernel: bool,
}

impl BuildSelection {
    pub const USERSPACE: Self = Self {
        userspace: Some(ExecutableSelection::ALL),
        firmware: false,
        kernel: false,
    };

    pub(crate) fn includes(&self, root: &Path, opts: &Options, path: &Path) -> bool {
        if path.starts_with(FIRMWARE_DIR) {
            return self.firmware
                && opts
                    .board
                    .as_ref()
                    .is_none_or(|board| path.ends_with(board));
        }
        if path.starts_with(KERNEL_DIR) {
            return self.kernel;
        }
        (self.firmware && path.starts_with(LIBS_DIR))
            || self
                .userspace
                .as_ref()
                .is_some_and(|s| s.includes(root, path))
    }
}

/// Discovered inputs shared by libraries, programs and tests.
#[derive(Debug, Default)]
pub struct BuildInputs {
    pub sources: Vec<PathBuf>,
    /// Transitive project libraries in static-link order (dependents first).
    pub libs: Vec<String>,
    /// Direct libraries and their public closure, in linker order.
    pub compile_libs: Vec<String>,
    /// Dependencies used to compile this component, excluding static link-only inputs.
    pub compile_system: Vec<SysDep>,
    /// Direct dependencies for libraries. Executables retain the full runtime
    /// closure in static link order, including private shared-library dependencies.
    pub system: Vec<SysDep>,
    pub(crate) header_libraries: BTreeMap<String, Option<SysDep>>,
    pub cflags: Vec<String>,
    pub link_flags: Vec<String>,
    pub codegen: codegen::Inputs,
    /// A Unity test without main() gets a generated runner.
    pub unity: Option<crate::unity::Runner>,
}

impl BuildInputs {
    pub fn linked_libs(&self, shared: bool) -> &[String] {
        if shared {
            &self.compile_libs
        } else {
            &self.libs
        }
    }
}

/// One representative use per dependency. A public use wins over any
/// number of implementation uses, including other headers of the same package.
#[derive(Debug)]
pub struct Origin {
    pub file: PathBuf,
    pub public: bool,
}

#[derive(Default, Debug)]
pub struct Visibility {
    pub libraries: BTreeMap<String, Origin>,
    pub system: BTreeMap<SysDep, Origin>,
    pub conservative: bool,
}

impl Visibility {
    pub fn private_lib(&self, name: &str) -> bool {
        !self.conservative && self.libraries.get(name).is_some_and(|o| !o.public)
    }

    pub fn private_system(&self, dep: &SysDep) -> bool {
        !self.conservative && self.system.get(dep).is_some_and(|o| !o.public)
    }
}

pub fn private_header(relative: &Path) -> bool {
    relative.starts_with("private")
}

#[derive(Debug)]
pub struct Library {
    pub name: String,
    /// Relative to the project root, e.g. 'src/libs/greeting'.
    pub dir: PathBuf,
    /// Build-tree header search root, shared by native and exported targets.
    pub include_root: PathBuf,
    /// Direct project dependencies, also used to compute link order.
    pub deps: BTreeSet<String>,
    pub visibility: Visibility,
    pub abi_flags: Vec<String>,
    /// Link-only arguments for static consumers via pkg-config.
    pub private_link_flags: Vec<String>,
    /// Private providers whose search paths pkgconf can refresh at link time.
    pub private_link_packages: BTreeSet<String>,
    /// Flags for direct CMake-only dependencies that have no pkg-config entry.
    pub native_flags: Flags,
    pub build: BuildInputs,
    /// A folder in src/thirdparty with sources: compiled without -Werror.
    pub third_party: bool,
}

impl Library {
    fn new(name: String, dir: PathBuf, files: &[PathBuf], third_party: bool) -> Self {
        let include_root = if third_party {
            thirdparty_include_root(&dir)
        } else {
            LIBS_DIR.into()
        };
        Self {
            name,
            dir,
            include_root,
            build: BuildInputs {
                sources: compilation_sources(files),
                ..Default::default()
            },
            deps: BTreeSet::new(),
            visibility: Visibility::default(),
            abi_flags: Vec::new(),
            private_link_flags: Vec::new(),
            private_link_packages: BTreeSet::new(),
            native_flags: Flags::default(),
            third_party,
        }
    }

    pub fn public_libs(&self) -> impl Iterator<Item = &String> {
        self.deps
            .iter()
            .filter(|dep| !self.visibility.private_lib(dep))
    }

    pub fn private_libs(&self) -> impl Iterator<Item = &String> {
        self.deps
            .iter()
            .filter(|dep| self.visibility.private_lib(dep))
    }

    pub fn private_system(&self) -> impl Iterator<Item = &SysDep> + Clone {
        self.build
            .system
            .iter()
            .filter(|dep| self.visibility.private_system(dep))
    }

    pub fn public_system(&self) -> impl Iterator<Item = &SysDep> + Clone {
        self.build
            .system
            .iter()
            .filter(|dep| !self.visibility.private_system(dep))
    }

    /// Header-only libraries produce no archive.
    pub fn has_objects(&self) -> bool {
        !self.build.sources.is_empty()
            || !self.build.codegen.grammar.is_empty()
            || !self.build.codegen.gdbus.is_empty()
            || !self.build.codegen.protobuf.is_empty()
            || !self.build.codegen.soap.is_empty()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Kind {
    Bin,
    Test,
}

#[derive(Debug)]
pub struct Target {
    pub name: String,
    pub kind: Kind,
    /// The component's source directory or single-file entry point.
    pub entry: PathBuf,
    /// Source directory relative to the project root.
    pub dir: PathBuf,
    pub build: BuildInputs,
}

#[derive(Debug, Default)]
pub struct Project {
    pub cuda: Option<crate::cuda::Toolkit>,
    pub root: PathBuf,
    pub version: Option<String>,
    compile: Vec<project_config::CompileRule>,
    exclude: Vec<project_config::SourcePattern>,
    pub libs: BTreeMap<String, Library>,
    /// Library names with dependencies before dependents (build order).
    pub lib_order: Vec<String>,
    pub bins: Vec<Target>,
    pub tests: Vec<Target>,
    /// Third-party include folders, passed with `-isystem`.
    pub system_includes: Vec<PathBuf>,
    /// The compiler's implicit header search paths, needed by standalone preprocessors.
    pub(crate) compiler_include_dirs: Vec<PathBuf>,
    pub(crate) compiler_lib_dirs: Vec<PathBuf>,
    /// Nested include directories per input, with whether to search locally too.
    pub(crate) nested_include_dirs: HashMap<PathBuf, Vec<(PathBuf, bool)>>,
    pub cmake_packages: BTreeMap<String, String>,
    pub package_abi: BTreeMap<String, Vec<String>>,
    pub generated: Generated,
    /// The code generators some component or catalog needs.
    pub tools: codegen::Tools,
    pub gettext: Vec<gettext::Catalog>,
    pub modules: crate::modules::Modules,
    pub(crate) executables: ExecutableSelection,
}

impl Project {
    pub fn exclusions(&self) -> &[project_config::SourcePattern] {
        &self.exclude
    }

    pub fn compile_options<'a>(&'a self, source: &'a Path) -> impl Iterator<Item = &'a String> {
        project_config::compile_options(&self.compile, source)
    }

    /// Compiler and linker response files used by the selected targets and
    /// libraries. Keep missing paths so watch can notice their creation.
    pub fn response_files<'a>(
        &'a self,
        opts: &Options,
        targets: impl IntoIterator<Item = &'a Target>,
    ) -> BTreeMap<PathBuf, Option<String>> {
        let mut responses = if opts.cross.is_none() {
            toolchain::host_response_files()
        } else {
            toolchain::response_files(
                [Lang::C, Lang::Cpp]
                    .into_iter()
                    .flat_map(|lang| toolchain::driver(opts, lang).args()),
            )
        };
        let components = self
            .libs
            .values()
            .map(|lib| &lib.build)
            .chain(targets.into_iter().map(|t| &t.build));
        responses.extend(toolchain::response_files(components.flat_map(|build| {
            build.cflags.iter().chain(&build.link_flags).chain(
                build
                    .sources
                    .iter()
                    .flat_map(|src| self.compile_options(src)),
            )
        })));
        responses
    }

    /// Handwritten and generated inputs for a source component.
    pub fn component_files(&self, entry: &Path) -> Vec<PathBuf> {
        component_files(entry, &self.generated, &self.exclude, Path::new(""))
    }

    pub fn generator_export(&self) -> Option<&GeneratorExport> {
        self.generated.export.as_ref()
    }

    pub fn generated_files<'a>(
        &'a self,
        component: &Path,
    ) -> impl Iterator<Item = (&'a Path, &'a Path)> {
        let directory = self.generated.include_dir(component);
        self.generated
            .files(component)
            .iter()
            .filter_map(move |file| Some((file.strip_prefix(directory?).ok()?, file.as_path())))
    }

    pub fn targets(&self) -> impl Iterator<Item = &Target> {
        self.bins.iter().chain(&self.tests)
    }

    pub fn build_inputs(&self) -> impl Iterator<Item = &BuildInputs> {
        self.libs
            .values()
            .map(|lib| &lib.build)
            .chain(self.targets().map(|t| &t.build))
    }

    pub fn codegen_inputs(&self) -> impl Iterator<Item = &codegen::Inputs> {
        self.build_inputs().map(|build| &build.codegen)
    }

    pub fn system_dependencies(&self) -> impl Iterator<Item = &SysDep> {
        self.build_inputs().flat_map(|build| &build.system)
    }

    /// Libraries whose metatypes must be available to a named QML module.
    pub fn qml_dependencies(&self) -> BTreeSet<&str> {
        self.build_inputs()
            .filter(|build| build.codegen.qt.qml_module().is_some())
            .flat_map(|build| &build.libs)
            .map(String::as_str)
            .collect()
    }

    pub fn has_cuda_sources(&self) -> bool {
        crate::cuda::contains_sources(self.build_inputs().flat_map(|build| &build.sources))
    }

    /// The component itself followed by its libraries in link order.
    pub fn linked_inputs<'a>(
        &'a self,
        build: &'a BuildInputs,
    ) -> impl Iterator<Item = &'a BuildInputs> + Clone {
        std::iter::once(build).chain(build.libs.iter().map(|name| &self.libs[name].build))
    }

    pub fn target_has_cuda_sources(&self, target: &Target) -> bool {
        crate::cuda::contains_sources(
            self.linked_inputs(&target.build)
                .flat_map(|build| &build.sources),
        )
    }
}

/// Discovers the project at `root` (the current directory), using the cache
/// unless disabled. The cache is released before returning.
pub fn load(root: &Path, opts: &Options) -> Result<Project, String> {
    load_selected(root, opts, &BuildSelection::USERSPACE, Generation::Skip)
}

/// Run the selected generators once, before any backend discovers its sources.
pub fn load_selected(
    root: &Path,
    opts: &Options,
    selection: &BuildSelection,
    generation: Generation,
) -> Result<Project, String> {
    if selection.userspace.is_some() {
        dependency::require_installed(root, opts)?;
    }
    let generated = generator_hook::generate(root, opts, selection, generation)?;
    let mut cache = if opts.cache && selection.userspace.is_some() {
        match Cache::open(&opts.cache_dir()) {
            Ok(cache) => Some(cache),
            Err(e) => {
                ui::warn(&format!(
                    "build cache unavailable ({e}); continuing without it"
                ));
                None
            }
        }
    } else {
        None
    };
    let project = discover(root, opts, cache.as_mut(), None, selection, generated)?;
    if let Some(cuda) = &project.cuda {
        if let Some(cache) = &cache {
            cuda.restore(cache)?;
        } else if !opts.cache && opts.cache_dir().join("easypp.db").is_file() {
            let database = Cache::open(&opts.cache_dir())?;
            cuda.restore(&database)?;
        }
    }
    if opts.verbose && selection.userspace.is_some() {
        match &cache {
            Some(c) if c.redetected() => {
                eprintln!(
                    "cache: saved the system snapshot to {}",
                    opts.cache_dir().join("easypp.db").display()
                )
            }
            Some(_) => eprintln!(
                "cache: system and include lists from {}",
                opts.cache_dir().join("easypp.db").display()
            ),
            None => eprintln!("cache: not used"),
        }
    }
    Ok(project)
}

/// Discovers the project without using the cache and reports the system
/// headers it encounters to the caller.
pub fn inspect_headers(
    root: &Path,
    opts: &Options,
    check: impl Fn(&System, &str, &Path),
) -> Result<Project, String> {
    discover(
        root,
        opts,
        None,
        Some(&check),
        &BuildSelection::USERSPACE,
        Generated::default(),
    )
}

type HeaderCheck<'a> = &'a dyn Fn(&System, &str, &Path);

/// CMake's default preprocessor symbol for a shared library target.
pub fn shared_export_symbol(name: &str) -> String {
    let identifier = name.replace(|c: char| !c.is_ascii_alphanumeric() && c != '_', "_");
    let prefix = if name.starts_with(|c: char| c.is_ascii_digit()) {
        "_"
    } else {
        ""
    };
    format!("{prefix}{identifier}_EXPORTS")
}

/// Discovers the project from the current directory. With a cache,
/// unchanged files are not re-read and the system is not re-detected.
fn discover(
    root: &Path,
    opts: &Options,
    mut cache: Option<&mut Cache>,
    check_header: Option<HeaderCheck<'_>>,
    selection: &BuildSelection,
    generated: Generated,
) -> Result<Project, String> {
    // Libraries.
    let configuration = project_config::read_with_libraries(root, selection.userspace.is_some())?;
    let mut libs = BTreeMap::<String, Library>::new();
    let mut inventory = HashMap::new();
    let mut system_includes = Vec::new();
    for (base, third_party) in [(LIBS_DIR, false), (THIRDPARTY_DIR, true)] {
        if selection.userspace.is_none() && (third_party || !selection.firmware) {
            continue;
        }
        let base = Path::new(base);
        if third_party && base.is_dir() {
            system_includes.push(base.to_owned());
        }
        let entries = if third_party {
            configuration.vendors(Path::new(""))
        } else {
            sorted_entries(base)
        };
        for entry in entries {
            if project_config::excluded(&configuration.exclude, &entry) {
                continue;
            }
            if !entry.is_dir() {
                if !third_party && Lang::of(&entry).is_some() {
                    ui::warn(&format!(
                        "ignoring {}: library code must live in a folder, e.g. src/libs/<name>/",
                        entry.display()
                    ));
                }
                continue;
            }
            if selection.userspace.is_none() {
                continue;
            }
            let name = file_name(&entry);
            if third_party && libs.contains_key(&name) {
                return Err(format!(
                    "{} and {} have the same name; rename one",
                    libs[&name].dir.display(),
                    entry.display()
                ));
            }
            let files = component_files(&entry, &generated, &configuration.exclude, Path::new(""));
            let lib = Library::new(name, entry.clone(), &files, third_party);
            if third_party {
                system_includes.push(lib.include_root.clone());
            }
            inventory.insert(entry, files);
            libs.insert(lib.name.clone(), lib);
        }
    }

    let Some(executables) = selection.userspace.clone() else {
        // Platform-only builds use their own toolchains and skip host package probes.
        return Ok(Project {
            root: root.into(),
            generated,
            compile: configuration.compile,
            exclude: configuration.exclude,
            version: configuration.version,
            ..Project::default()
        });
    };

    let index = cache.as_mut().map(|c| c.take_index()).unwrap_or_default();
    let configured_includes = if opts.cross.is_none() {
        easypp_core::toolchain::preprocessor_include_dirs()
    } else {
        Vec::new()
    };
    let system = match cache.as_mut() {
        Some(c) => c.system(opts.cross.as_ref()),
        None => System::detect(opts.cross.as_ref()),
    };

    let mut collect = |enabled, kind| {
        if enabled {
            collect_targets(
                kind,
                &executables.filter,
                &generated,
                &configuration.exclude,
                Path::new(""),
                &mut inventory,
            )
        } else {
            Ok(Vec::new())
        }
    };
    let mut bins = collect(executables.binaries, Kind::Bin)?;
    let mut tests = collect(executables.tests, Kind::Test)?;
    let generated_root = generated.library_root();
    let discovery = Discovery {
        canonical_root: includes::canonical(root),
        opts,
        system: &system,
        system_includes: &system_includes,
        generated: &generated,
        config: &configuration,
        generated_root,
        canonical_generated_root: generated_root.and_then(|path| path.canonicalize().ok()),
        library_dirs: libs
            .values()
            .map(|l| (l.name.clone(), (l.dir.clone(), includes::canonical(&l.dir))))
            .collect(),
        configured_includes,
        index: RefCell::new(index),
        check_header,
        inventory,
        cache: cache.is_some().then(OnceCell::new),
    };
    for lib in libs.values_mut().filter(|lib| lib.third_party) {
        // Vendored example programs are not part of the library.
        lib.build.sources.retain(|s| !discovery.defines_main(s));
    }
    let modules = discovery.modules(&libs, bins.iter().chain(&tests))?;
    let mut scans: Vec<_> = libs
        .values_mut()
        .map(|lib| {
            let scan = discovery.scan(&lib.dir, &modules, Some(&lib.name), Some(&lib.build));
            (lib, scan)
        })
        .collect();
    discovery.expand_macros(scans.iter_mut().map(|(lib, scan)| {
        let flags = (!scan.macro_sources.is_empty())
            .then(|| discovery.codegen_include(&crate::builder::lib_key(&lib.name)))
            .into_iter()
            .collect();
        (lib.dir.as_path(), Some(lib.name.as_str()), scan, flags)
    }))?;
    for (lib, mut scan) in scans {
        lib.visibility = std::mem::take(&mut scan.visibility);
        let (deps, packages) = discovery.resolve(&lib.dir, &lib.name, &mut lib.build, scan)?;
        lib.deps = deps;
        lib.deps.extend(
            modules.libraries(&lib.build.sources, Some(&lib.name), |name, src| {
                includes::record(
                    &mut lib.visibility.libraries,
                    name.to_owned(),
                    src,
                    modules.provides(src),
                );
            })?,
        );
        // Generated interfaces and vendor layouts may have consumers the
        // textual scan cannot see. Header-only libraries have no private link.
        lib.visibility.conservative |= lib.third_party
            || !lib.has_objects()
            || !lib.build.codegen.is_empty()
            || !generated.files(&lib.dir).is_empty();
        let mut direct: BTreeSet<_> = lib
            .build
            .header_libraries
            .values()
            .flatten()
            .cloned()
            .collect();
        direct.extend(packages);
        lib.build.system = direct.into_iter().collect();
        lib.native_flags = system.native_flags(&lib.public_system().cloned().collect());
    }
    let lib_order = topo_order(&libs)?;

    // Program probes also need the compile flags and generated headers of their libraries.
    let mut scans: Vec<_> = bins
        .iter_mut()
        .chain(&mut tests)
        .map(|target| {
            let scan = discovery.scan(&target.entry, &modules, None, Some(&target.build));
            (target, scan)
        })
        .collect();
    discovery.expand_macros(scans.iter_mut().map(|(target, scan)| {
        let mut flags = Vec::new();
        if !scan.macro_sources.is_empty() {
            let libraries = link_order(&scan.libs, &libs, &lib_order, true);
            let dependencies = libraries
                .iter()
                .flat_map(|name| libs[name].public_system().cloned())
                .collect();
            flags = system.compile_flags(&dependencies);
            flags.push(discovery.codegen_include(&crate::builder::target_key(target)));
            for name in libraries {
                flags.extend(discovery.library_includes(&libs[&name]));
            }
        }
        (target.entry.as_path(), None, scan, flags)
    }))?;
    for (target, scan) in scans {
        let build = &mut target.build;
        let defines_main = scan.defines_main;
        if !defines_main
            && target.kind == Kind::Test
            && let Some(include) = discovery.unity_include(&target.entry)
        {
            let runner = crate::unity::Runner::discover(&target.entry, include, &build.sources);
            let test = target.entry.display();
            for name in &runner.skipped {
                ui::warn(&format!(
                    "{test}: {name} is static, so the generated Unity runner cannot call it; \
                     remove `static` or define main()"
                ));
            }
            if runner.tests.is_empty() {
                ui::warn(&format!(
                    "{test} includes {} but defines no test functions such as `void test_name(void)`",
                    crate::unity::HEADER
                ));
            }
            build.unity = Some(runner);
        }
        let (mut deps, packages) = discovery.resolve(&target.entry, &target.name, build, scan)?;
        deps.extend(modules.libraries(&build.sources, None, |_, _| {})?);
        build.libs = link_order(&deps, &libs, &lib_order, false);
        build.compile_libs = link_order(&deps, &libs, &lib_order, true);
        let dependencies = |libraries: &[String], public_only: bool| {
            let inherited = libraries.iter().flat_map(|name| {
                let lib = &libs[name];
                lib.build
                    .system
                    .iter()
                    .filter(move |dep| !public_only || !lib.visibility.private_system(dep))
            });
            let deps = build.header_libraries.values().flatten().chain(inherited);
            // Only dependencies from includes or libraries can supply a missing main().
            let mut ordered: Vec<_> = if defines_main {
                deps.cloned().collect()
            } else {
                deps.flat_map(|dep| system.with_main(dep)).collect()
            };
            ordered.extend(packages.iter().cloned());
            let mut used = BTreeSet::new();
            ordered.retain(|dep| used.insert(dep.clone()));
            ordered
        };
        build.compile_system = dependencies(&build.compile_libs, true);
        // The launcher needs to know about MPI and Qt even when a shared
        // library is the only component that uses them.
        build.system = dependencies(&build.libs, false);
    }

    discovery.save();
    let nested_include_dirs = discovery.index.borrow().nested_include_dirs(root);
    if let Some(c) = cache
        && let Err(e) = c.save(&system, discovery.index.take())
    {
        ui::warn(&format!("could not update the build cache: {e}"));
    }

    let gettext = gettext::discover()?;
    let components = libs
        .values()
        .map(|lib| (lib.name.as_str(), &lib.build))
        .chain(
            bins.iter()
                .chain(&tests)
                .map(|t| (t.name.as_str(), &t.build)),
        );
    if opts.cross.is_some() && components.clone().any(|(_, build)| build.codegen.uses_qt()) {
        return Err("Qt and KDE code generation are not available for cross targets.".into());
    }
    let mut dependencies = components.clone().flat_map(|(_, build)| &build.system);
    let package_abi = abi::package_flags(&system, dependencies.clone());
    let uses_cuda = dependencies.clone().any(|dep| *dep == SysDep::CudaRuntime);
    let uses_qt = dependencies.any(qt::is_qt);
    let tools = codegen::Tools::resolve(
        components
            .flat_map(|(name, build)| {
                build
                    .codegen
                    .needs()
                    .into_iter()
                    .map(move |need| (name, need))
            })
            .chain(gettext::needs(&gettext).map(|need| ("po", need))),
        uses_qt,
    )?;
    let sdk_metatypes = tools
        .find(codegen::Tool::QmlTypeRegistrar)
        .and_then(qt::sdk_metatypes_directory);
    let resolve_flags =
        |build: &mut BuildInputs, entry: &Path, library: Option<&str>, abi: &[String]| {
            // Keep first-use order for linking and sorted dependencies for compiler flags.
            let visible = build.compile_system.iter().cloned().collect();
            build.cflags = discovery.compile_flags(entry, &visible, library);
            for flag in abi {
                if !build.cflags.contains(flag) {
                    build.cflags.push(flag.clone());
                }
            }
            let link = library.is_none() || opts.shared;
            let qml = sdk_metatypes
                .as_deref()
                .filter(|_| build.codegen.qt.qml_module().is_some());
            if link || qml.is_some() {
                let ordered = if library.is_some() || opts.shared {
                    &build.compile_system
                } else {
                    &build.system
                };
                let flags = system.link_flags(ordered);
                if let Some(directory) = qml {
                    build.codegen.qt.set_sdk_metatypes(directory, &flags);
                }
                if link {
                    build.link_flags = flags;
                }
            }
        };
    for name in &lib_order {
        let lib = &libs[name];
        let closure = link_order(&lib.deps, &libs, &lib_order, false);
        let visible = link_order(&lib.deps, &libs, &lib_order, true);
        let mut compile_system: Vec<_> = lib
            .build
            .system
            .iter()
            .chain(visible.iter().flat_map(|name| libs[name].public_system()))
            .cloned()
            .collect();
        let (private_link_flags, private_link_packages) = if opts.shared {
            Default::default()
        } else {
            static_link_only(lib, &closure, &libs, &lib_order, &system)
        };
        let mut used = BTreeSet::new();
        compile_system.retain(|dep| used.insert(dep.clone()));
        let abi = discovery
            .abi_flags(
                &lib.build.sources,
                &lib.build.system,
                &visible,
                &libs,
                &package_abi,
            )
            .map_err(|e| format!("{name}: {e}"))?;
        let lib = libs.get_mut(name).unwrap();
        lib.abi_flags = abi;
        lib.private_link_flags = private_link_flags;
        lib.private_link_packages = private_link_packages;
        lib.build.libs = closure;
        lib.build.compile_libs = visible;
        lib.build.compile_system = compile_system;
        resolve_flags(&mut lib.build, &lib.dir, Some(name), &lib.abi_flags);
    }
    for target in bins.iter_mut().chain(&mut tests) {
        let abi = discovery
            .abi_flags(
                &target.build.sources,
                &target.build.compile_system,
                &target.build.compile_libs,
                &libs,
                &package_abi,
            )
            .map_err(|e| format!("{}: {e}", target.name))?;
        resolve_flags(&mut target.build, &target.entry, None, &abi);
    }

    let cuda = uses_cuda
        .then(|| {
            if !cfg!(target_os = "linux") {
                return Err("CUDA builds currently require Linux.".into());
            }
            if opts.shared {
                return Err("CUDA projects currently require --linkage static.".into());
            }
            if opts.cross.is_some() {
                return Err("CUDA builds are not available for cross targets.".into());
            }
            crate::cuda::Toolkit::discover(opts)
        })
        .transpose()?;
    if let Some(cuda) = &cuda
        && !system_includes.contains(&cuda.include)
    {
        system_includes.push(cuda.include.clone());
    }
    let snapshot = system.into_snapshot();
    Ok(Project {
        cuda,
        root: root.to_path_buf(),
        version: configuration.version,
        compile: configuration.compile,
        exclude: configuration.exclude,
        libs,
        lib_order,
        bins,
        tests,
        system_includes,
        compiler_include_dirs: snapshot.include_dirs,
        compiler_lib_dirs: snapshot.lib_dirs,
        nested_include_dirs,
        cmake_packages: snapshot.cmake_packages,
        package_abi,
        generated,
        tools,
        gettext,
        modules,
        executables,
    })
}

type Inventory = HashMap<PathBuf, Vec<PathBuf>>;

struct Discovery<'a> {
    canonical_root: PathBuf,
    opts: &'a Options,
    system: &'a System,
    system_includes: &'a [PathBuf],
    generated: &'a Generated,
    config: &'a project_config::Configuration,
    generated_root: Option<&'a Path>,
    canonical_generated_root: Option<PathBuf>,
    /// Library name to its relative and canonical directories.
    library_dirs: BTreeMap<String, (PathBuf, PathBuf)>,
    configured_includes: Vec<PathBuf>,
    index: RefCell<IncludeIndex>,
    check_header: Option<HeaderCheck<'a>>,
    inventory: Inventory,
    cache: Option<OnceCell<RefCell<include_probe::ProbeCache>>>,
}

impl Discovery<'_> {
    fn modules<'a>(
        &self,
        libs: &'a BTreeMap<String, Library>,
        programs: impl Iterator<Item = &'a Target>,
    ) -> Result<crate::modules::Modules, String> {
        use crate::modules::{Modules, Source};
        let libraries = libs
            .values()
            .map(|l| (&l.dir, Some(l.name.as_str()), &l.build));
        let programs = programs.map(|t| (&t.entry, None, &t.build));
        let sources = libraries
            .chain(programs)
            .flat_map(|(component, library, build)| {
                build.sources.iter().map(move |path| Source {
                    path,
                    component,
                    library,
                })
            });
        // The module scanner needs the defines and include directories of reachable
        // packages. Scan each component only once, even for shared dependencies.
        let empty = Modules::default();
        let mut scans = HashMap::new();
        let mut flags = HashMap::new();
        Modules::discover(
            sources,
            self.opts,
            self.system.snapshot(),
            self.cache.is_some(),
            |src| {
                let flags = flags.entry(src.component).or_insert_with(|| {
                    let mut pending = vec![src.component];
                    let mut visited = HashSet::new();
                    let mut dependencies = BTreeSet::new();
                    while let Some(path) = pending.pop() {
                        if !visited.insert(path) {
                            continue;
                        }
                        let scan = scans
                            .entry(path)
                            .or_insert_with(|| self.scan(path, &empty, None, None));
                        dependencies.extend(
                            scan.external
                                .iter()
                                .filter_map(|header| self.system.resolve(header)),
                        );
                        pending.extend(scan.libs.iter().map(|name| libs[name].dir.as_path()));
                    }
                    self.compile_flags(src.component, &dependencies, src.library)
                });
                self.source_flags(src.path, flags)
            },
        )
    }

    fn resolve(
        &self,
        entry: &Path,
        name: &str,
        build: &mut BuildInputs,
        mut scan: includes::Scan,
    ) -> Result<(BTreeSet<String>, Vec<SysDep>), String> {
        build.codegen = codegen::Inputs::discover(
            entry,
            &self.inventory[entry],
            scan.moc,
            &mut scan.external,
            self.system,
            &self.config.soap,
        )?;
        build.header_libraries = self.header_libraries(scan.external, name)?;
        let mut packages = build.codegen.packages(self.system)?;
        if crate::cuda::contains_sources(&build.sources) {
            packages.push(SysDep::CudaRuntime);
        }
        Ok((scan.libs, packages))
    }
}

fn compilation_sources(files: &[PathBuf]) -> Vec<PathBuf> {
    files
        .iter()
        .filter(|file| Lang::of(file).is_some())
        .cloned()
        .collect()
}

fn component_files(
    entry: &Path,
    generated: &Generated,
    exclude: &[project_config::SourcePattern],
    root: &Path,
) -> Vec<PathBuf> {
    let relative = entry.strip_prefix(root).unwrap_or(entry);
    let mut files = if relative.starts_with(THIRDPARTY_DIR) {
        thirdparty_files(entry)
    } else if entry.is_dir() {
        walk(entry)
    } else {
        vec![entry.to_path_buf()]
    };
    files
        .retain(|file| !project_config::excluded(exclude, file.strip_prefix(root).unwrap_or(file)));
    files.extend_from_slice(generated.files(relative));
    files
}

fn collect_targets(
    kind: Kind,
    filter: &NameFilter,
    generated: &Generated,
    exclude: &[project_config::SourcePattern],
    root: &Path,
    inventory: &mut Inventory,
) -> Result<Vec<Target>, String> {
    let dir = root.join(match kind {
        Kind::Bin => BIN_DIR,
        Kind::Test => TESTS_DIR,
    });
    let mut targets = Vec::new();
    let mut seen: HashMap<String, PathBuf> = HashMap::new();

    for entry in sorted_entries(&dir) {
        let Some(name) = executable_name(&entry) else {
            continue;
        };
        if !filter.matches(&name) {
            continue;
        }
        let relative = entry.strip_prefix(root).unwrap_or(&entry);
        if project_config::excluded(exclude, relative) {
            continue;
        }
        let files = component_files(&entry, generated, exclude, root);
        let sources = compilation_sources(&files);
        if sources.is_empty()
            && !files
                .iter()
                .any(|path| grammar::Generator::from_path(path).is_some())
        {
            ui::warn(&format!(
                "ignoring {}: it contains no C/C++ sources or Flex/Bison grammars",
                entry.display()
            ));
            continue;
        }
        if let Some(other) = seen.insert(name.clone(), entry.clone()) {
            return Err(format!(
                "{} and {} would both produce an executable named '{name}'",
                other.display(),
                entry.display()
            ));
        }
        inventory.insert(entry.clone(), files);
        targets.push(Target {
            name,
            kind,
            dir: if entry.is_dir() {
                entry.clone()
            } else {
                dir.clone()
            },
            entry,
            build: BuildInputs {
                sources,
                ..Default::default()
            },
        });
    }
    Ok(targets)
}

pub fn test_names(root: &Path, opts: &Options, filter: &NameFilter) -> Result<Vec<String>, String> {
    let generated = generator_hook::declared_files(root, opts)?;
    let configuration = project_config::read(root)?;
    Ok(collect_targets(
        Kind::Test,
        filter,
        &generated,
        &configuration.exclude,
        root,
        &mut Inventory::new(),
    )?
    .into_iter()
    .map(|target| target.name)
    .collect())
}

/// A static-only .pc must work with plain --libs. Requires.private would
/// still propagate compiler flags, so flatten just the hidden link edges.
fn static_link_only(
    lib: &Library,
    closure: &[String],
    libs: &BTreeMap<String, Library>,
    order: &[String],
    system: &System,
) -> (Vec<String>, BTreeSet<String>) {
    let mut flags = Vec::new();
    let mut external: Vec<_> = lib.private_system().cloned().collect();
    if lib.private_libs().next().is_some() {
        let public = lib.public_libs().cloned().collect();
        let exposed: HashSet<_> = link_order(&public, libs, order, true).into_iter().collect();
        for name in closure.iter().filter(|name| !exposed.contains(*name)) {
            let dep = &libs[name];
            if dep.has_objects() {
                flags.push(format!("-l{name}"));
            }
            external.extend(dep.build.system.iter().cloned());
        }
    }
    flags.extend(
        system
            .link_flags(&external)
            .into_iter()
            .filter(|flag| flag != "-Wl,--as-needed"),
    );
    // Retain concrete flags for pkg-config implementations that ignore
    // Requires.internal. pkgconf can also find a subsequently moved SDK.
    let packages = external
        .iter()
        .filter_map(|dep| system.relocatable_link_package(dep))
        .map(str::to_owned)
        .collect();
    (flags, packages)
}

/// All libraries reachable from `direct`, ordered dependents-first for the linker.
fn link_order(
    direct: &BTreeSet<String>,
    libs: &BTreeMap<String, Library>,
    lib_order: &[String],
    public_only: bool,
) -> Vec<String> {
    // In reverse build order each library is visited before its dependencies.
    let mut needed: HashSet<_> = direct.iter().collect();
    let mut order = Vec::new();
    for name in lib_order.iter().rev() {
        if needed.contains(name) {
            let lib = &libs[name];
            needed.extend(
                lib.deps
                    .iter()
                    .filter(|dep| !public_only || !lib.visibility.private_lib(dep)),
            );
            order.push(name.clone());
        }
    }
    order
}

/// Orders libraries so that dependencies come first; fails on cycles.
fn topo_order(libs: &BTreeMap<String, Library>) -> Result<Vec<String>, String> {
    fn visit<'a>(
        name: &'a str,
        libs: &'a BTreeMap<String, Library>,
        state: &mut HashMap<&'a str, Option<usize>>,
        path: &mut Vec<&'a str>,
        out: &mut Vec<String>,
    ) -> Result<(), String> {
        // Active libraries record their position in the path. Completed ones have no position.
        if let Some(position) = state.get(name) {
            let Some(start) = *position else {
                return Ok(());
            };
            return Err(format!(
                "circular dependency between libraries: {} -> {name}\n       \
                 Move the shared code into its own library that both can use.",
                path[start..].join(" -> ")
            ));
        }
        state.insert(name, Some(path.len()));
        path.push(name);
        for dep in &libs[name].deps {
            visit(dep, libs, state, path, out)?;
        }
        path.pop();
        state.insert(name, None);
        out.push(name.to_owned());
        Ok(())
    }

    let mut state = HashMap::new();
    let mut path = Vec::new();
    let mut out = Vec::new();
    for name in libs.keys() {
        visit(name, libs, &mut state, &mut path, &mut out)?;
    }
    Ok(out)
}

fn file_name(path: &Path) -> String {
    path.file_name().unwrap().to_string_lossy().into_owned()
}
