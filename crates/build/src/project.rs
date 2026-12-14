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

mod include_probe;
mod includes;

use self::{include_probe::IncludeProbe, includes::Resolver};
use crate::{
    builder::generator_hook::{self, Generated},
    cache::Cache,
};
use easypp_core::{
    layout::{
        BIN_DIR, BUILD_DIR, ExecutableSelection, LIBS_DIR, TESTS_DIR, THIRDPARTY_DIR,
        sorted_entries, walk,
    },
    options::Options,
    project_config::{self, SoapBinding},
    source::{Lang, executable_name, thirdparty_files},
    ui,
};
use easypp_deps::{
    codegen, dependency, gettext, grammar, qt,
    system::{SysDep, System},
};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

pub use crate::builder::generator_hook::{
    GeneratorExport, SCRIPT as GENERATOR_SCRIPT, exists as has_generator,
};

#[derive(Debug)]
pub struct Library {
    pub name: String,
    /// Relative to the project root, e.g. `src/libs/greeting`.
    pub dir: PathBuf,
    pub sources: Vec<PathBuf>,
    /// Internal libraries this library includes headers from.
    pub deps: BTreeSet<String>,
    /// System libraries this library includes headers from.
    pub system: BTreeSet<SysDep>,
    pub(crate) header_libraries: BTreeMap<String, Option<SysDep>>,
    /// Compiler flags for this library, including flags for transitive system
    /// dependencies and private definitions for its own sources.
    pub cflags: Vec<String>,
    /// Linker flags used when this library is built as a shared object.
    pub link_flags: Vec<String>,
    /// Every internal library this one uses, directly or not.
    pub closure: Vec<String>,
    /// Inputs of code generators.
    pub codegen: codegen::Inputs,
    /// A folder in src/thirdparty with sources: compiled without -Werror.
    pub third_party: bool,
}

impl Library {
    fn new(name: String, dir: PathBuf, files: &[PathBuf], third_party: bool) -> Self {
        Self {
            name,
            dir,
            sources: files
                .iter()
                .filter(|f| Lang::of(f).is_some())
                .cloned()
                .collect(),
            deps: BTreeSet::new(),
            system: BTreeSet::new(),
            header_libraries: BTreeMap::new(),
            cflags: Vec::new(),
            link_flags: Vec::new(),
            closure: Vec::new(),
            codegen: codegen::Inputs::default(),
            third_party,
        }
    }

    /// Header-only libraries produce no archive.
    pub fn has_objects(&self) -> bool {
        !self.sources.is_empty()
            || !self.codegen.grammar.is_empty()
            || !self.codegen.gdbus.is_empty()
            || !self.codegen.protobuf.is_empty()
            || !self.codegen.soap.is_empty()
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
    pub sources: Vec<PathBuf>,
    /// Every internal library needed (transitively), in static-link order:
    /// a library always comes before the libraries it depends on.
    pub libs: Vec<String>,
    /// Every system library needed, its own first, then those of `libs`.
    pub system: Vec<SysDep>,
    pub(crate) header_libraries: BTreeMap<String, Option<SysDep>>,
    /// Compiler and linker flags for `system`.
    pub cflags: Vec<String>,
    pub link_flags: Vec<String>,
    /// Inputs of code generators.
    pub codegen: codegen::Inputs,
}

#[derive(Debug)]
pub struct Project {
    pub cuda: Option<crate::cuda::Toolkit>,
    pub root: PathBuf,
    pub version: Option<String>,
    compile: Vec<project_config::CompileRule>,
    pub libs: BTreeMap<String, Library>,
    /// Library names with dependencies before dependents (build order).
    pub lib_order: Vec<String>,
    pub bins: Vec<Target>,
    pub tests: Vec<Target>,
    /// Third-party include folders, passed with `-isystem`.
    pub system_includes: Vec<PathBuf>,
    /// The compiler's implicit header search paths, needed by standalone preprocessors.
    pub(crate) compiler_include_dirs: Vec<PathBuf>,
    pub(crate) generated: Generated,
    /// The code generators some component or catalog needs.
    pub tools: codegen::Tools,
    pub gettext: Vec<gettext::Catalog>,
    pub modules: crate::modules::Modules,
    pub(crate) executables: ExecutableSelection,
}

impl Project {
    pub fn compile_options<'a>(&'a self, source: &'a Path) -> impl Iterator<Item = &'a String> {
        project_config::compile_options(&self.compile, source)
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

    pub fn codegen_inputs(&self) -> impl Iterator<Item = &codegen::Inputs> {
        self.libs
            .values()
            .map(|lib| &lib.codegen)
            .chain(self.targets().map(|target| &target.codegen))
    }

    pub fn system_dependencies(&self) -> impl Iterator<Item = &SysDep> {
        self.libs
            .values()
            .flat_map(|lib| &lib.system)
            .chain(self.targets().flat_map(|target| &target.system))
    }

    /// Libraries whose metatypes must be available to a named QML module.
    pub fn qml_dependencies(&self) -> BTreeSet<&str> {
        self.libs
            .values()
            .map(|lib| (&lib.codegen, &lib.closure))
            .chain(self.targets().map(|target| (&target.codegen, &target.libs)))
            .filter(|(inputs, _)| inputs.qt.qml_module().is_some())
            .flat_map(|(_, libs)| libs)
            .map(String::as_str)
            .collect()
    }

    pub fn has_cuda_sources(&self) -> bool {
        crate::cuda::contains_sources(
            self.libs
                .values()
                .flat_map(|lib| &lib.sources)
                .chain(self.targets().flat_map(|target| &target.sources)),
        )
    }

    pub fn target_has_cuda_sources(&self, target: &Target) -> bool {
        crate::cuda::contains_sources(
            target
                .sources
                .iter()
                .chain(target.libs.iter().flat_map(|lib| &self.libs[lib].sources)),
        )
    }
}

/// Discovers the project at `root` (the current directory), using the cache
/// unless disabled. The cache is released before returning.
pub fn load(root: &Path, opts: &Options) -> Result<Project, String> {
    load_selected(root, opts, ExecutableSelection::ALL)
}

pub fn load_selected(
    root: &Path,
    opts: &Options,
    executables: ExecutableSelection,
) -> Result<Project, String> {
    load_project(root, opts, executables, || Ok(Generated::default()))
}

/// Discovers a project after making its custom generated inputs available.
pub fn load_for_build(
    root: &Path,
    opts: &Options,
    executables: ExecutableSelection,
) -> Result<Project, String> {
    load_project(root, opts, executables.clone(), || {
        generator_hook::generate(root, opts, &executables, |_| {})
    })
}

/// Prepare the files that source discovery needs and preserve the declared jobs.
pub fn load_for_export(
    root: &Path,
    opts: &Options,
    executables: ExecutableSelection,
) -> Result<Project, String> {
    load_project(root, opts, executables.clone(), || {
        generator_hook::generate_for_export(root, opts, &executables)
    })
}

/// Publish watched inputs as soon as the hook declares them, even on a failed build.
pub fn load_for_watch(
    root: &Path,
    opts: &Options,
    inputs: &mut BTreeSet<PathBuf>,
) -> Result<Project, String> {
    let project = load_project(root, opts, ExecutableSelection::ALL, || {
        generator_hook::generate(root, opts, &ExecutableSelection::ALL, |generated| {
            inputs.clear();
            inputs.insert(PathBuf::from(GENERATOR_SCRIPT));
            inputs.extend(generated.inputs().cloned());
        })
    })?;
    let generators = project
        .libs
        .values()
        .map(|lib| &lib.codegen)
        .chain(project.targets().map(|target| &target.codegen));
    inputs.extend(
        generators
            .flat_map(|codegen| &codegen.soap)
            .flat_map(|binding| {
                std::iter::once(binding.path())
                    .chain(binding.imports().iter().map(PathBuf::as_path))
            })
            .filter(|path| !path.starts_with("src"))
            .map(Path::to_path_buf),
    );
    Ok(project)
}

fn load_project(
    root: &Path,
    opts: &Options,
    executables: ExecutableSelection,
    generate: impl FnOnce() -> Result<Generated, String>,
) -> Result<Project, String> {
    if let Some(target) = &opts.cross {
        target.check_sysroot()?;
    }
    dependency::require_installed(root, opts)?;
    let generated = generate()?;
    let mut cache = if opts.cache {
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
    let project = discover(root, opts, cache.as_mut(), None, executables, generated)?;
    if let Some(cuda) = &project.cuda {
        if let Some(cache) = &cache {
            cuda.restore(cache)?;
        } else if !opts.cache && Path::new(BUILD_DIR).join("easypp.db").is_file() {
            let database = Cache::open(Path::new(BUILD_DIR))?;
            cuda.restore(&database)?;
        }
    }
    if opts.verbose {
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
        ExecutableSelection::ALL,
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

fn component_compile_flags(
    system: &System,
    opts: &Options,
    deps: &BTreeSet<SysDep>,
    library: Option<&str>,
) -> Vec<String> {
    let mut flags = system.compile_flags(deps);
    if opts.shared
        && let Some(name) = library
    {
        flags.push(format!("-D{}", shared_export_symbol(name)));
    }
    flags
}

/// Discovers the project from the current directory. With a cache,
/// unchanged files are not re-read and the system is not re-detected.
fn discover(
    root: &Path,
    opts: &Options,
    mut cache: Option<&mut Cache>,
    check_header: Option<HeaderCheck<'_>>,
    executables: ExecutableSelection,
    generated: Generated,
) -> Result<Project, String> {
    // Libraries.
    let mut configuration = project_config::read(root)?;
    let mut libs = BTreeMap::new();
    let mut inventory = HashMap::new();
    for entry in sorted_entries(Path::new(LIBS_DIR)) {
        if project_config::excluded(&configuration.exclude, &entry) {
            continue;
        }
        if !entry.is_dir() {
            if Lang::of(&entry).is_some() {
                ui::warn(&format!(
                    "ignoring {}: library code must live in a folder, e.g. src/libs/<name>/",
                    entry.display()
                ));
            }
            continue;
        }
        let files = component_files(
            &entry,
            generated.files(&entry),
            &configuration.exclude,
            Path::new(""),
        );
        let lib = Library::new(file_name(&entry), entry.clone(), &files, false);
        inventory.insert(entry, files);
        libs.insert(lib.name.clone(), lib);
    }

    // Third-party: each folder (or its include/ sub-folder) is a system include
    // path, and each folder is a library: header-only, or compiled from the
    // sources in it or its src/ (see thirdparty_files).
    let mut system_includes = Vec::new();
    let thirdparty = Path::new(THIRDPARTY_DIR);
    if thirdparty.is_dir() {
        system_includes.push(thirdparty.to_path_buf());
        for entry in sorted_entries(thirdparty) {
            if !entry.is_dir() || project_config::excluded(&configuration.exclude, &entry) {
                continue;
            }
            let include = entry.join("include");
            system_includes.push(if include.is_dir() {
                include
            } else {
                entry.clone()
            });

            let name = file_name(&entry);
            if libs.contains_key(&name) {
                return Err(format!(
                    "src/libs/{name} and src/thirdparty/{name} have the same name; rename one"
                ));
            }
            let mut files = thirdparty_files(&entry);
            files.retain(|file| !project_config::excluded(&configuration.exclude, file));
            libs.insert(
                name.clone(),
                Library::new(name, entry.clone(), &files, true),
            );
            inventory.insert(entry, files);
        }
    }

    for lib in libs.values() {
        configuration
            .compile
            .extend(project_config::library_compile_rules(root, &lib.dir)?);
    }

    let index = cache.as_mut().map(|c| c.take_index()).unwrap_or_default();
    let configured_includes = if opts.cross.is_none() {
        easypp_core::toolchain::preprocessor_include_dirs()
    } else {
        Vec::new()
    };
    let resolver = Resolver::new(
        &libs,
        &system_includes,
        index,
        generated.library_root(),
        configured_includes,
    );
    let system = match cache.as_mut() {
        Some(c) => c.system(opts.cross.as_ref()),
        None => System::detect(opts.cross.as_ref()),
    };

    for lib in libs.values_mut().filter(|lib| lib.third_party) {
        // Vendored example programs are not part of the library.
        lib.sources.retain(|s| !resolver.defines_main(s));
    }
    let includes = IncludeProbe::new(
        opts,
        &system,
        &system_includes,
        generated.library_root(),
        &configuration.compile,
        cache.is_some(),
    );
    let mut programs = Vec::new();
    for (enabled, kind, directory) in [
        (executables.binaries, Kind::Bin, BIN_DIR),
        (executables.tests, Kind::Test, TESTS_DIR),
    ] {
        if enabled {
            programs.extend(
                target_layouts(
                    Path::new(directory),
                    executables.name.as_deref(),
                    &generated,
                    &configuration.exclude,
                    Path::new(""),
                )?
                .into_iter()
                .map(|layout| (kind, layout)),
            );
        }
    }
    let files_by_component: HashMap<&Path, &[PathBuf]> = inventory
        .iter()
        .map(|(entry, files)| (entry.as_path(), files.as_slice()))
        .chain(
            programs
                .iter()
                .map(|(_, layout)| (layout.entry.as_path(), layout.files.as_slice())),
        )
        .collect();
    let mut scan_flags = HashMap::new();
    let modules = crate::modules::Modules::discover(
        libs.values()
            .flat_map(|lib| {
                lib.sources
                    .iter()
                    .cloned()
                    .map(|src| (src, Some(lib.name.clone())))
            })
            .chain(
                programs
                    .iter()
                    .flat_map(|(_, layout)| layout.sources.iter().cloned())
                    .map(|src| (src, None)),
            ),
        opts,
        system.snapshot(),
        cache.is_some(),
        |src, owner| {
            let component = owner
                .map(|name| libs[name].dir.as_path())
                .unwrap_or_else(|| {
                    generated
                        .owner(src)
                        .or_else(|| {
                            src.ancestors().find(|path| {
                                path.parent().is_some_and(|parent| {
                                    parent == Path::new(BIN_DIR) || parent == Path::new(TESTS_DIR)
                                })
                            })
                        })
                        .unwrap_or(src)
                });
            let flags = scan_flags
                .entry(component.to_path_buf())
                .or_insert_with(|| {
                    // Resolve ordinary includes first so the scanner sees installed
                    // package headers and any defines those packages supply.
                    let empty = crate::modules::Modules::default();
                    let mut pending = vec![component.to_path_buf()];
                    let mut visited = HashSet::new();
                    let mut dependencies = BTreeSet::new();
                    while let Some(path) = pending.pop() {
                        if !visited.insert(path.clone()) {
                            continue;
                        }
                        let files = files_by_component[path.as_path()];
                        let scan = resolver.scan(
                            files,
                            None,
                            &empty,
                            None,
                            None,
                            generated.include_dir(&path),
                        );
                        dependencies.extend(
                            scan.external
                                .iter()
                                .filter_map(|header| system.resolve(header)),
                        );
                        pending.extend(scan.libs.iter().map(|name| libs[name].dir.clone()));
                    }
                    let mut flags: Vec<_> = generated.include_flags(component).collect();
                    flags.extend(component_compile_flags(&system, opts, &dependencies, owner));
                    flags
                });
            let mut flags = crate::builder::source_flags(opts, src, &system_includes, flags);
            flags.extend(project_config::compile_options(&configuration.compile, src).cloned());
            flags
        },
    )?;
    let mut scans: Vec<_> = libs
        .values()
        .map(|lib| {
            let files = &inventory[&lib.dir];
            let scan = resolver.scan(
                files,
                Some(&lib.name),
                &modules,
                check_header.map(|check| (&system, check)),
                Some(&lib.sources),
                generated.include_dir(&lib.dir),
            );
            (lib.name.clone(), files, scan)
        })
        .collect();
    resolver.expand_macros(
        &includes,
        scans.iter_mut().map(|(name, _, scan)| {
            let flags = (!scan.macro_sources.is_empty())
                .then(|| includes.codegen_include(&crate::builder::lib_key(name)))
                .into_iter()
                .collect();
            (Some(name.as_str()), scan, flags)
        }),
    );
    for (name, files, mut scan) in scans {
        let codegen = codegen::Inputs::discover(
            &libs[&name].dir,
            files,
            scan.moc,
            &mut scan.external,
            &system,
            &configuration.soap,
        )?;
        let header_libraries = header_libraries(&system, scan.external, &name, &libs)?;
        let lib = libs.get_mut(&name).unwrap();
        lib.deps = scan.libs;
        lib.deps
            .extend(modules.libraries(&lib.sources, Some(&lib.name))?);
        lib.header_libraries = header_libraries;
        lib.system = lib.header_libraries.values().flatten().cloned().collect();
        if crate::cuda::contains_sources(&lib.sources) {
            lib.system.insert(SysDep::CudaRuntime);
        }
        lib.system.extend(codegen.packages(&system)?);
        lib.codegen = codegen;
    }
    let lib_order = topo_order(&libs)?;

    let lib_cflags: Vec<(String, Vec<String>, Vec<String>)> = libs
        .values()
        .map(|lib| {
            let closure = link_order(&lib.deps, &libs, &lib_order);
            let mut used = lib.system.clone();
            for dep in &closure {
                used.extend(libs[dep].system.iter().cloned());
            }
            let mut flags: Vec<_> = generated.include_flags(&lib.dir).collect();
            flags.extend(component_compile_flags(
                &system,
                opts,
                &used,
                Some(&lib.name),
            ));
            (lib.name.clone(), flags, closure)
        })
        .collect();
    for (name, cflags, closure) in lib_cflags {
        let lib = libs.get_mut(&name).unwrap();
        lib.cflags = cflags;
        lib.closure = closure;
    }
    let ctx = Context {
        resolver: &resolver,
        system: &system,
        libs: &libs,
        lib_order: &lib_order,
        modules: &modules,
        includes: &includes,
        check_header,
        generated: &generated,
        soap: &configuration.soap,
    };
    let (mut bins, mut tests) = discover_targets(&ctx, programs)?;

    includes.save();

    if let Some(c) = cache
        && let Err(e) = c.save(&system, resolver.into_index())
    {
        ui::warn(&format!("could not update the build cache: {e}"));
    }

    let gettext = gettext::discover()?;
    let components = libs.values().map(|l| (l.name.as_str(), &l.codegen)).chain(
        bins.iter()
            .chain(&tests)
            .map(|t| (t.name.as_str(), &t.codegen)),
    );
    if opts.cross.is_some() && components.clone().any(|(_, inputs)| inputs.uses_qt()) {
        return Err("Qt and KDE code generation are not available for cross targets.".into());
    }
    let uses_qt = libs
        .values()
        .flat_map(|l| l.system.iter())
        .chain(bins.iter().chain(&tests).flat_map(|t| t.system.iter()))
        .any(qt::is_qt);
    let tools = codegen::Tools::resolve(
        components
            .flat_map(|(name, inputs)| inputs.needs().into_iter().map(move |need| (name, need)))
            .chain(gettext::needs(&gettext).map(|need| ("po", need))),
        uses_qt,
    )?;
    let sdk_metatypes = tools
        .find(codegen::Tool::QmlTypeRegistrar)
        .and_then(qt::sdk_metatypes_directory);
    for name in &lib_order {
        let lib = &libs[name];
        let qml = sdk_metatypes
            .as_deref()
            .filter(|_| lib.codegen.qt.qml_module().is_some());
        if !opts.shared && qml.is_none() {
            continue;
        }
        let mut deps = Vec::new();
        for dep in lib
            .system
            .iter()
            .chain(lib.closure.iter().flat_map(|name| &libs[name].system))
        {
            if !deps.contains(dep) {
                deps.push(dep.clone());
            }
        }
        let flags = system.link_flags(&deps);
        let lib = libs.get_mut(name).unwrap();
        if let Some(directory) = qml {
            lib.codegen.qt.set_sdk_metatypes(directory, &flags);
        }
        if opts.shared {
            lib.link_flags = flags;
        }
    }
    if let Some(directory) = sdk_metatypes {
        for target in bins.iter_mut().chain(&mut tests) {
            if target.codegen.qt.qml_module().is_some() {
                target
                    .codegen
                    .qt
                    .set_sdk_metatypes(&directory, &target.link_flags);
            }
        }
    }

    let cuda = (libs
        .values()
        .any(|lib| lib.system.contains(&SysDep::CudaRuntime))
        || bins
            .iter()
            .chain(&tests)
            .any(|target| target.system.contains(&SysDep::CudaRuntime)))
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
        crate::cuda::Toolkit::discover()
    })
    .transpose()?;
    if let Some(cuda) = &cuda
        && !system_includes.contains(&cuda.include)
    {
        system_includes.push(cuda.include.clone());
    }
    Ok(Project {
        cuda,
        root: root.to_path_buf(),
        version: configuration.version,
        compile: configuration.compile,
        libs,
        lib_order,
        bins,
        tests,
        system_includes,
        compiler_include_dirs: system.snapshot().include_dirs.clone(),
        generated,
        tools,
        gettext,
        modules,
        executables,
    })
}

struct Context<'a> {
    resolver: &'a Resolver,
    system: &'a System,
    libs: &'a BTreeMap<String, Library>,
    lib_order: &'a [String],
    modules: &'a crate::modules::Modules,
    includes: &'a IncludeProbe<'a>,
    check_header: Option<HeaderCheck<'a>>,
    generated: &'a Generated,
    soap: &'a [SoapBinding],
}

struct TargetLayout {
    name: String,
    entry: PathBuf,
    files: Vec<PathBuf>,
    sources: Vec<PathBuf>,
}

fn component_files(
    entry: &Path,
    generated: &[PathBuf],
    exclude: &[project_config::SourcePattern],
    root: &Path,
) -> Vec<PathBuf> {
    let mut files = if entry.is_dir() {
        walk(entry)
    } else {
        vec![entry.to_path_buf()]
    };
    files
        .retain(|file| !project_config::excluded(exclude, file.strip_prefix(root).unwrap_or(file)));
    files.extend_from_slice(generated);
    files
}

fn target_layouts(
    dir: &Path,
    selected: Option<&str>,
    generated: &Generated,
    exclude: &[project_config::SourcePattern],
    root: &Path,
) -> Result<Vec<TargetLayout>, String> {
    let mut targets = Vec::new();
    let mut seen: HashMap<String, PathBuf> = HashMap::new();

    for entry in sorted_entries(dir) {
        let Some(name) = executable_name(&entry) else {
            continue;
        };
        if selected.is_some_and(|selected| selected != name) {
            continue;
        }
        let relative = entry.strip_prefix(root).unwrap_or(&entry);
        if project_config::excluded(exclude, relative) {
            continue;
        }
        let files = component_files(&entry, generated.files(relative), exclude, root);
        let sources: Vec<PathBuf> = files
            .iter()
            .filter(|f| Lang::of(f).is_some())
            .cloned()
            .collect();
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
        targets.push(TargetLayout {
            name,
            entry,
            files,
            sources,
        });
    }
    Ok(targets)
}

pub fn test_names(root: &Path, opts: &Options) -> Result<Vec<String>, String> {
    let generated = generator_hook::declared_files(root, opts)?;
    let configuration = project_config::read(root)?;
    Ok(target_layouts(
        &root.join(TESTS_DIR),
        None,
        &generated,
        &configuration.exclude,
        root,
    )?
    .into_iter()
    .map(|target| target.name)
    .collect())
}

fn discover_targets(
    ctx: &Context,
    programs: Vec<(Kind, TargetLayout)>,
) -> Result<(Vec<Target>, Vec<Target>), String> {
    let mut scans: Vec<_> = programs
        .into_iter()
        .map(|(kind, layout)| {
            let scan = ctx.resolver.scan(
                &layout.files,
                None,
                ctx.modules,
                ctx.check_header.map(|check| (ctx.system, check)),
                Some(&layout.sources),
                ctx.generated.include_dir(&layout.entry),
            );
            (kind, layout, scan)
        })
        .collect();
    ctx.resolver.expand_macros(
        ctx.includes,
        scans.iter_mut().map(|(kind, layout, scan)| {
            let mut flags = Vec::new();
            if !scan.macro_sources.is_empty() {
                let libraries = link_order(&scan.libs, ctx.libs, ctx.lib_order);
                let dependencies = libraries
                    .iter()
                    .flat_map(|name| ctx.libs[name].system.iter().cloned())
                    .collect();
                flags = ctx.system.compile_flags(&dependencies);
                flags.push(
                    ctx.includes
                        .codegen_include(&crate::builder::executable_key(*kind, &layout.name)),
                );
                for name in libraries {
                    flags.extend(ctx.includes.library_includes(&ctx.libs[&name]));
                }
            }
            (None, scan, flags)
        }),
    );

    let mut bins = Vec::new();
    let mut tests = Vec::new();
    for (
        kind,
        TargetLayout {
            name,
            entry,
            files,
            sources,
        },
        mut scan,
    ) in scans
    {
        let mut dependencies = scan.libs;
        dependencies.extend(ctx.modules.libraries(&sources, None)?);
        let libs = link_order(&dependencies, ctx.libs, ctx.lib_order);
        // A single-file target owns only itself.
        let codegen = codegen::Inputs::discover(
            &entry,
            &files,
            scan.moc,
            &mut scan.external,
            ctx.system,
            ctx.soap,
        )?;

        let mut system: Vec<SysDep> = Vec::new();
        let header_libraries = header_libraries(ctx.system, scan.external, &name, ctx.libs)?;
        let own = header_libraries.values().flatten().cloned();
        let from_libs = libs.iter().flat_map(|l| ctx.libs[l].system.iter().cloned());
        for dep in own.chain(from_libs) {
            // A GoogleTest/Catch2 test without its own main() gets the
            // framework's (gtest_main, catch2-with-main).
            let deps = if scan.defines_main {
                vec![dep]
            } else {
                ctx.system.with_main(&dep)
            };
            for dep in deps {
                if !system.contains(&dep) {
                    system.push(dep);
                }
            }
        }
        let cuda = crate::cuda::contains_sources(&sources).then_some(SysDep::CudaRuntime);
        for dep in codegen.packages(ctx.system)?.into_iter().chain(cuda) {
            if !system.contains(&dep) {
                system.push(dep);
            }
        }
        let mut cflags: Vec<_> = ctx.generated.include_flags(&entry).collect();
        cflags.extend(ctx.system.compile_flags(&system.iter().cloned().collect()));
        let link_flags = ctx.system.link_flags(&system);

        let targets = match kind {
            Kind::Bin => &mut bins,
            Kind::Test => &mut tests,
        };
        let dir = if entry.is_dir() {
            entry.clone()
        } else {
            entry.parent().unwrap().to_path_buf()
        };
        targets.push(Target {
            name,
            kind,
            entry,
            dir,
            sources,
            libs,
            system,
            header_libraries,
            cflags,
            link_flags,
            codegen,
        });
    }
    Ok((bins, tests))
}

fn header_libraries(
    system: &System,
    headers: BTreeSet<String>,
    component: &str,
    local_libraries: &BTreeMap<String, Library>,
) -> Result<BTreeMap<String, Option<SysDep>>, String> {
    let snapshot = system.snapshot();
    let mut libraries = BTreeMap::new();
    for header in headers {
        system.check_header_provider(&header)?;
        let dependency = system.resolve(&header);
        if let Some(installed) = &dependency
            && let Some(local) = system
                .inferred_library_names(&header, installed)
                .iter()
                .find_map(|name| local_libraries.get(name))
        {
            return Err(format!(
                "{component} needs <{header}>, but provider {} links an installed library with the same name as '{}'. Use a header from {} or generate it as part of this build.",
                installed.label(),
                local.name,
                local.dir.display()
            ));
        }
        let is_system_header = || {
            snapshot
                .include_dirs
                .iter()
                .find(|dir| dir.join(&header).is_file())
                .is_some_and(|dir| !snapshot.builtin_dirs.contains(dir))
        };
        if dependency.is_some() || is_system_header() {
            libraries.insert(header, dependency);
        }
    }
    Ok(libraries)
}

/// All libraries reachable from `direct`, ordered dependents-first for the linker.
fn link_order(
    direct: &BTreeSet<String>,
    libs: &BTreeMap<String, Library>,
    lib_order: &[String],
) -> Vec<String> {
    let mut needed = HashSet::new();
    let mut stack: Vec<&String> = direct.iter().collect();
    while let Some(name) = stack.pop() {
        if needed.insert(name.clone()) {
            stack.extend(libs[name].deps.iter());
        }
    }
    lib_order
        .iter()
        .rev()
        .filter(|n| needed.contains(*n))
        .cloned()
        .collect()
}

/// Orders libraries so that dependencies come first; fails on cycles.
fn topo_order(libs: &BTreeMap<String, Library>) -> Result<Vec<String>, String> {
    #[derive(Clone, Copy, PartialEq)]
    enum State {
        Visiting,
        Done,
    }

    fn visit(
        name: &str,
        libs: &BTreeMap<String, Library>,
        state: &mut HashMap<String, State>,
        path: &mut Vec<String>,
        out: &mut Vec<String>,
    ) -> Result<(), String> {
        match state.get(name) {
            Some(State::Done) => return Ok(()),
            Some(State::Visiting) => {
                let start = path.iter().position(|p| p == name).unwrap();
                let mut cycle = path[start..].to_vec();
                cycle.push(name.to_string());
                return Err(format!(
                    "circular dependency between libraries: {}\n       \
                     Move the shared code into its own library that both can use.",
                    cycle.join(" -> ")
                ));
            }
            None => {}
        }
        state.insert(name.to_string(), State::Visiting);
        path.push(name.to_string());
        for dep in &libs[name].deps {
            visit(dep, libs, state, path, out)?;
        }
        path.pop();
        state.insert(name.to_string(), State::Done);
        out.push(name.to_string());
        Ok(())
    }

    let mut state = HashMap::new();
    let mut out = Vec::new();
    for name in libs.keys() {
        visit(name, libs, &mut state, &mut Vec::new(), &mut out)?;
    }
    Ok(out)
}

fn file_name(path: &Path) -> String {
    path.file_name().unwrap().to_string_lossy().into_owned()
}
