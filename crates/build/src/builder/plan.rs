//! Build inputs, code generation, and the editor compilation database.

use super::compile::{
    CompileClass, base_includes, compile_class_flags, compile_command, compile_header_units,
    compile_units, source_flags,
};
use super::jobs::{Job, auxiliary_outputs, outputs_up_to_date, run_jobs};
use super::{mtime, object_path, path_str};
use crate::project::{Kind, Project, Target};
use easypp_core::{
    generated,
    layout::{BIN_DIR, BUILD_DIR, ExecutableSelection, TESTS_DIR},
    options::Options,
};
use easypp_deps::{
    codegen::{self, Stage, Step as CodegenStep},
    protobuf, qt,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Written at the project root, where every LSP looks for it.
pub const COMPILE_DB: &str = "compile_commands.json";

#[derive(Hash, serde::Serialize)]
struct CompileEntry<'a> {
    directory: &'a str,
    file: String,
    output: String,
    arguments: Vec<String>,
}

#[derive(serde::Deserialize, serde::Serialize)]
struct DatabaseStamp {
    entries: u64,
    modified: SystemTime,
    size: u64,
    preserved: Vec<PathBuf>,
}

impl DatabaseStamp {
    fn current(&self, entries: u64, root: &Path) -> bool {
        self.entries == entries
            && fs::symlink_metadata(COMPILE_DB).is_ok_and(|info| {
                info.is_file()
                    && info.len() == self.size
                    && info.modified().ok() == Some(self.modified)
            })
            && self.preserved.iter().all(|file| root.join(file).is_file())
    }

    fn record(path: &Path, entries: u64, preserved: Vec<PathBuf>) {
        if let Ok(info) = fs::symlink_metadata(COMPILE_DB)
            && info.is_file()
            && let Ok(modified) = info.modified()
            && let Ok(content) = serde_json::to_string(&Self {
                entries,
                modified,
                size: info.len(),
                preserved,
            })
        {
            let _ = generated::write_if_changed(path, &content);
        }
    }
}

/// A library or program with everything needed to build it, including the
/// files Qt's code generators produce for it.
pub(super) struct Component {
    /// Own sources plus generated ones, such as moc_*.cpp.
    pub(super) sources: Vec<PathBuf>,
    /// Generated qrc_*.cpp: linked straight into programs, never archived.
    pub(super) resources: Vec<PathBuf>,
    /// Compiler flags for the component, including generated include paths.
    pub(super) cflags: Vec<String>,
    pub(super) plan: codegen::Plan,
}

impl Component {
    pub(super) fn produces_library(&self, opts: &Options) -> bool {
        !self.sources.is_empty() || (opts.shared && !self.resources.is_empty())
    }
}

pub(crate) fn gen_dir(opts: &Options, key: &str) -> PathBuf {
    opts.dir().join("gen").join(key)
}

pub(super) fn moc_predefines_path(opts: &Options) -> PathBuf {
    gen_dir(opts, "easypp").join("moc_predefs.h")
}

pub(crate) fn lib_key(name: &str) -> String {
    format!("libs/{name}")
}

pub(super) fn target_key(target: &Target) -> String {
    executable_key(target.kind, &target.name)
}

pub(crate) fn executable_key(kind: Kind, name: &str) -> String {
    let sub = match kind {
        Kind::Bin => "bin",
        Kind::Test => "tests",
    };
    format!("{sub}/{name}")
}

pub fn qml_typeinfo_path(opts: &Options, target: &Target) -> PathBuf {
    gen_dir(opts, &target_key(target)).join(qt::QML_TYPEINFO)
}

fn component(
    project: &Project,
    opts: &Options,
    (key, collect_qml_metatypes): (&str, bool),
    sources: &[PathBuf],
    system_cflags: &[String],
    inputs: &codegen::Inputs,
    closure: &[String],
) -> Component {
    let gen_dir = gen_dir(opts, key);
    let mut cflags = system_cflags.to_vec();
    cflags.extend(inputs.include_flags(&gen_dir));
    // Headers of used libraries may include their generated headers.
    for lib in closure {
        cflags.extend(project.generated.include_flag(&project.libs[lib].dir));
        cflags.extend(
            project.libs[lib]
                .codegen
                .public_include_flags(&self::gen_dir(opts, &lib_key(lib))),
        );
    }
    let mut moc_flags = base_includes();
    moc_flags.extend(cflags.iter().cloned());
    // moc gets explicit compiler flags but has no compiler default include paths.
    let mut moc_flags = qt::moc_flags(&moc_flags);
    if inputs.uses_moc() {
        moc_flags.extend(
            project
                .compiler_include_dirs
                .iter()
                .map(|dir| format!("-I{}", dir.display())),
        );
    }
    let foreign_qml_metatypes = if inputs.qt.qml_module().is_some() {
        closure
            .iter()
            .filter(|lib| project.libs[*lib].codegen.qt.has_moc_headers())
            .map(|lib| self::gen_dir(opts, &lib_key(lib)).join(qt::QML_METATYPES))
            .collect()
    } else {
        Vec::new()
    };
    let plan = inputs.plan(&codegen::Context {
        release: opts.release,
        tools: &project.tools,
        gen_dir: &gen_dir,
        moc_flags: &moc_flags,
        moc_predefines: &moc_predefines_path(opts),
        collect_qml_metatypes,
        foreign_qml_metatypes: &foreign_qml_metatypes,
    });
    Component {
        sources: sources
            .iter()
            .cloned()
            .chain(plan.sources().map(Path::to_path_buf))
            .collect(),
        resources: plan.resources().map(Path::to_path_buf).collect(),
        cflags,
        plan,
    }
}

pub struct BuildPlan<'a> {
    pub(super) project: &'a Project,
    pub(super) opts: &'a Options,
    pub(super) libs: BTreeMap<&'a str, Component>,
    programs: HashMap<(Kind, &'a str), Component>,
}

impl<'a> BuildPlan<'a> {
    pub fn new(project: &'a Project, opts: &'a Options) -> Self {
        let qml_dependencies: HashSet<_> = project
            .libs
            .values()
            .filter(|lib| lib.codegen.qt.qml_module().is_some())
            .flat_map(|lib| &lib.closure)
            .chain(
                project
                    .targets()
                    .filter(|target| target.codegen.qt.qml_module().is_some())
                    .flat_map(|target| &target.libs),
            )
            .map(String::as_str)
            .collect();
        let libs = project
            .libs
            .values()
            .map(|lib| {
                let name = lib.name.as_str();
                (
                    name,
                    component(
                        project,
                        opts,
                        (&lib_key(name), qml_dependencies.contains(name)),
                        &lib.sources,
                        &lib.cflags,
                        &lib.codegen,
                        &lib.closure,
                    ),
                )
            })
            .collect();
        let programs = project
            .targets()
            .map(|target| {
                let key = (target.kind, target.name.as_str());
                (
                    key,
                    component(
                        project,
                        opts,
                        (&target_key(target), false),
                        &target.sources,
                        &target.cflags,
                        &target.codegen,
                        &target.libs,
                    ),
                )
            })
            .collect();
        Self {
            project,
            opts,
            libs,
            programs,
        }
    }

    pub(super) fn program<'s>(&'s self, target: &'s Target) -> &'s Component {
        &self.programs[&(target.kind, target.name.as_str())]
    }

    pub(super) fn components(&self) -> impl Iterator<Item = &Component> {
        self.libs
            .values()
            .chain(self.project.targets().map(|target| self.program(target)))
    }

    /// Generate framework sources and compile module providers for editor tools.
    pub fn generate(&self) -> Result<(), String> {
        let (project, opts) = (self.project, self.opts);
        let plans: Vec<_> = self.components().collect();
        run_codegen(project, &plans, opts)?;

        let units = || {
            self.components().flat_map(|component| {
                component
                    .sources
                    .iter()
                    .map(|src| (src.as_path(), component.cflags.as_slice()))
            })
        };
        compile_header_units(
            project,
            opts,
            units().filter(|(src, _)| !project.modules.provides(src)),
        )?;
        compile_units(
            project,
            opts,
            units()
                .filter(|(src, _)| project.modules.provides(src))
                .chain(project.modules.standard_sources()),
        )
    }

    fn editor_sources<'b>(&self, component: &'b Component) -> impl Iterator<Item = &'b PathBuf> {
        component
            .sources
            .iter()
            .filter(|src| src.starts_with("src") || self.project.generated.owner(src).is_some())
    }

    fn editor_entries<'b>(&self, directory: &'b str) -> Vec<CompileEntry<'b>> {
        self.components()
            .flat_map(|component| {
                self.editor_sources(component).map(|src| {
                    let obj = object_path(self.opts, src);
                    CompileEntry {
                        directory,
                        file: path_str(src),
                        output: path_str(&obj),
                        arguments: compile_command(
                            self.project,
                            self.opts,
                            src,
                            &obj,
                            &component.cflags,
                        ),
                    }
                })
            })
            .collect()
    }

    fn hash_editor_templates(&self, directory: &str, key: &mut DefaultHasher) {
        directory.hash(key);
        let output = self.opts.dir();
        output.hash(key);
        let generated = output.join("gen");
        for component in self.components() {
            let mut classes = HashMap::new();
            for src in self.editor_sources(component) {
                let class = CompileClass::of(src, &generated);
                let arguments = classes.entry(class).or_insert_with(|| {
                    let mut flags = DefaultHasher::new();
                    compile_class_flags(self.project, self.opts, class, &component.cflags, false)
                        .hash(&mut flags);
                    flags.finish()
                });
                src.hash(key);
                arguments.hash(key);
                for flag in self.project.compile_options(src) {
                    flag.hash(key);
                }
            }
        }
    }

    /// Rewrites the editor's compilation database when its contents change.
    /// Returns the number of entries when the file was written.
    pub fn write_compile_commands(&self) -> Result<Option<usize>, String> {
        let (project, opts) = (self.project, self.opts);
        let directory = path_str(&project.root);
        let path = Path::new(COMPILE_DB);
        let active = (!project.modules.is_empty()).then(|| self.editor_entries(&directory));
        let stamp = opts.cache_dir().join("compile-db-v1.json");
        let mut key = DefaultHasher::new();
        if let Some(active) = &active {
            active.hash(&mut key);
        } else {
            self.hash_editor_templates(&directory, &mut key);
        }
        project.executables.binaries.hash(&mut key);
        project.executables.tests.hash(&mut key);
        project.executables.name.hash(&mut key);
        let key = key.finish();
        // Older versions wrote it under build/, where a stale copy can confuse editors.
        let _ = generated::remove_file(&Path::new(BUILD_DIR).join(COMPILE_DB));
        if opts.cache
            && let Ok(file) = generated::open_regular(&stamp)
            && let Ok(previous) =
                serde_json::from_reader::<_, DatabaseStamp>(std::io::BufReader::new(file))
            && previous.current(key, &project.root)
        {
            return Ok(None);
        }

        let previous = fs::read_to_string(path).ok();
        let mut entries: Vec<_> = active
            .unwrap_or_else(|| self.editor_entries(&directory))
            .into_iter()
            .map(serde_json::to_value)
            .collect::<Result<_, _>>()
            .map_err(|e| format!("cannot serialize {COMPILE_DB}: {e}"))?;
        let mut preserved = Vec::new();
        if project.executables != ExecutableSelection::ALL
            && let Some(previous) = &previous
            && let Ok(previous) = serde_json::from_str::<Vec<serde_json::Value>>(previous)
        {
            entries.extend(previous.into_iter().filter(|entry| {
                if entry["directory"].as_str() != Some(&directory) {
                    return false;
                }
                let Some(file) = entry["file"].as_str().map(Path::new) else {
                    return false;
                };
                let unselected = (!project.executables.binaries && file.starts_with(BIN_DIR))
                    || (!project.executables.tests && file.starts_with(TESTS_DIR));
                let other_name = project.executables.name.as_ref().is_some_and(|name| {
                    [BIN_DIR, TESTS_DIR].into_iter().any(|dir| {
                        file.strip_prefix(dir)
                            .ok()
                            .and_then(|path| path.iter().next())
                            .and_then(|entry| {
                                easypp_core::source::executable_name(
                                    &project.root.join(dir).join(entry),
                                )
                            })
                            .is_some_and(|entry| entry != *name)
                    })
                });
                let keep = (unselected || other_name) && project.root.join(file).is_file();
                if keep {
                    preserved.push(file.to_path_buf());
                }
                keep
            }));
        }
        let mut content = serde_json::to_string_pretty(&entries)
            .map_err(|e| format!("cannot serialize {COMPILE_DB}: {e}"))?;
        content.push('\n');

        let changed = previous.as_deref() != Some(content.as_str());
        if changed {
            generated::publish(path, &content, true)
                .map_err(|e| format!("cannot write {COMPILE_DB}: {e}"))?;
        }
        if opts.cache {
            DatabaseStamp::record(&stamp, key, preserved);
        }
        Ok(changed.then_some(entries.len()))
    }
}

/// The step that records the compiler's predefined macros for moc.
pub(super) fn moc_predefines(opts: &Options) -> CodegenStep {
    let output = moc_predefines_path(opts);
    let mut cmd = source_flags(opts, Path::new("predefines.cpp"), &[], &["-fPIC".into()]);
    // The build runner supplies an empty stdin. Ask the same compiler as
    // the library so moc sees its platform and C++ feature macros.
    cmd.extend(["-dM", "-E", "-x", "c++", "-", "-o"].map(String::from));
    cmd.push(path_str(&output));
    let compiler = cmd.remove(0);
    CodegenStep::new("moc predefines", &compiler, &compiler, output)
        .dependencies([])
        .args(cmd)
}

pub(super) fn run_codegen(
    project: &Project,
    plans: &[&Component],
    opts: &Options,
) -> Result<(), String> {
    for file in plans.iter().flat_map(|component| &component.plan.files) {
        generated::write_if_changed(&file.path, &file.contents)
            .map_err(|e| format!("cannot write generated input {}: {e}", file.path.display()))?;
    }
    let share = super::generated_share(opts);
    let mut project_steps: Vec<_> = project
        .gettext
        .iter()
        .map(|catalog| catalog.step(&share, &project.tools))
        .collect();
    if plans.iter().any(|component| component.plan.uses("moc")) {
        project_steps.push(moc_predefines(opts));
    }
    for stage in Stage::ALL {
        run_generated(
            project,
            opts,
            project_steps
                .iter()
                .filter(|step| step.stage == stage)
                .chain(
                    plans
                        .iter()
                        .flat_map(|component| component.plan.stage(stage)),
                ),
        )?;
    }
    Ok(())
}

fn run_generated<'a>(
    project: &Project,
    opts: &Options,
    steps: impl Iterator<Item = &'a CodegenStep>,
) -> Result<(), String> {
    let jobs = steps
        .filter(|s| {
            !outputs_up_to_date(&s.output, &s.additional_outputs, &s.cmd, &s.inputs)
                || s.depfile
                    .as_ref()
                    .is_some_and(|path| depfile_stale(path, &s.output, s.tool))
                || (s.track_auxiliary
                    && auxiliary_outputs(&s.output)
                        .is_none_or(|paths| paths.iter().any(|path| !path.is_file())))
        })
        .map(|s| Job {
            verb: "Generating",
            label: format!("{} {}", s.tool, s.input.display()),
            output: s.output.clone(),
            additional_outputs: s.additional_outputs.clone(),
            cmd: s.cmd.iter().map(Into::into).collect(),
            compiler: false,
            stdout: s.stdout,
            track_auxiliary: s.track_auxiliary,
        })
        .collect();
    run_jobs(jobs, opts, Some(project))
}

fn depfile_stale(path: &Path, output: &Path, tool: &str) -> bool {
    let (Some(built), Ok(contents)) = (mtime(output), fs::read_to_string(path)) else {
        return true;
    };
    let stale = |input: &Path| mtime(input).is_none_or(|modified| modified > built);
    match tool {
        "protoc" => protobuf::depfile_paths(&contents).is_none_or(|mut inputs| inputs.any(stale)),
        "qsb" => qt::shaders::depfile_paths(&contents).is_none_or(|mut inputs| inputs.any(stale)),
        _ => easypp_core::depfile::paths(&contents)
            .iter()
            .any(|input| stale(input)),
    }
}
