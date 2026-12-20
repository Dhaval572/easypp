//! Build inputs, code generation, and the editor compilation database.

use super::compile::{
    CompileClass, CompileMode, base_includes, compile_class_flags, compile_command, compile_units,
    source_flags,
};
use super::jobs::{Job, auxiliary_outputs, run_jobs};
use super::{mtime, object_path, path_str};
use crate::project::{BuildInputs, Kind, Project, Target};
use easypp_core::{
    generated,
    layout::{BUILD_DIR, ExecutableSelection},
    options::Options,
};
use easypp_deps::{
    codegen::{self, Stage, Step as CodegenStep},
    protobuf, qt,
};
use std::collections::{BTreeMap, HashMap};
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
            && let Ok(content) = generated::encode_cache(
                path,
                &Self {
                    entries,
                    modified,
                    size: info.len(),
                    preserved,
                },
            )
        {
            let _ = generated::write_if_changed(path, &content);
        }
    }
}

/// A library or program with everything needed to build it, including the
/// files Qt's code generators produce for it.
pub(super) struct Component<'a> {
    /// Project sources, including custom generator outputs, before framework codegen.
    originals: &'a [PathBuf],
    /// Compiler flags for the component, including generated include paths.
    pub(super) cflags: Vec<String>,
    pub(super) plan: codegen::Plan,
}

impl Component<'_> {
    pub(super) fn sources(&self) -> impl Iterator<Item = &Path> + Clone {
        self.originals
            .iter()
            .map(PathBuf::as_path)
            .chain(self.plan.sources())
    }

    /// Resource objects are compiled with the component but never put in static archives.
    pub(super) fn all_sources(&self) -> impl Iterator<Item = &Path> + Clone {
        self.sources().chain(self.plan.resources())
    }

    pub(super) fn produces_library(&self, opts: &Options) -> bool {
        self.sources().next().is_some() || (opts.shared && self.plan.resources().next().is_some())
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

pub(crate) fn target_key(target: &Target) -> String {
    let name = &target.name;
    let sub = match target.kind {
        Kind::Bin => "bin",
        Kind::Test => "tests",
    };
    format!("{sub}/{name}")
}

pub fn qml_typeinfo_path(opts: &Options, target: &Target) -> PathBuf {
    gen_dir(opts, &target_key(target)).join(qt::QML_TYPEINFO)
}

fn component<'a>(
    project: &Project,
    opts: &Options,
    key: &str,
    collect_qml_metatypes: bool,
    build: &'a BuildInputs,
) -> Component<'a> {
    let gen_dir = gen_dir(opts, key);
    let inputs = &build.codegen;
    let mut cflags = build.cflags.clone();
    cflags.extend(inputs.include_flags(&gen_dir));
    // Headers of used libraries may include their generated headers.
    let mut foreign_qml_metatypes = Vec::new();
    for name in &build.compile_libs {
        let lib = &project.libs[name];
        let dir = self::gen_dir(opts, &lib_key(name));
        let codegen = &lib.build.codegen;
        cflags.extend(project.generated.include_flag(&lib.dir));
        cflags.extend(codegen.public_include_flags(&dir));
        if inputs.qt.qml_module().is_some() && codegen.qt.has_moc_headers() {
            foreign_qml_metatypes.push(dir.join(qt::QML_METATYPES));
        }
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
    let mut plan = inputs.plan(&codegen::Context {
        release: opts.release,
        tools: &project.tools,
        gen_dir: &gen_dir,
        moc_flags: &moc_flags,
        moc_predefines: &moc_predefines_path(opts),
        collect_qml_metatypes,
        foreign_qml_metatypes: &foreign_qml_metatypes,
    });
    if let Some(runner) = &build.unity {
        plan.write(
            gen_dir.join(runner.file_name()),
            runner.source(),
            codegen::Role::Source,
        );
    }
    Component {
        originals: &build.sources,
        cflags,
        plan,
    }
}

pub struct BuildPlan<'a> {
    pub(super) project: &'a Project,
    pub(super) opts: &'a Options,
    pub(super) libs: BTreeMap<&'a str, Component<'a>>,
    programs: HashMap<(Kind, &'a str), Component<'a>>,
}

impl<'a> BuildPlan<'a> {
    pub fn project(&self) -> &'a Project {
        self.project
    }

    pub fn options(&self) -> &'a Options {
        self.opts
    }

    pub fn new(project: &'a Project, opts: &'a Options) -> Self {
        let qml_dependencies = project.qml_dependencies();
        let libs = project
            .libs
            .iter()
            .map(|(name, lib)| {
                let key = lib_key(name);
                let collect = qml_dependencies.contains(name.as_str());
                (
                    name.as_str(),
                    component(project, opts, &key, collect, &lib.build),
                )
            })
            .collect();
        let programs = project
            .targets()
            .map(|target| {
                let key = (target.kind, target.name.as_str());
                let plan = component(project, opts, &target_key(target), false, &target.build);
                (key, plan)
            })
            .collect();
        Self {
            project,
            opts,
            libs,
            programs,
        }
    }

    /// Sources that contribute objects to the static archive, including generated bindings.
    pub fn archive_sources(&self, name: &str) -> impl Iterator<Item = &Path> {
        self.libs[name].sources()
    }

    pub(super) fn program<'s>(&'s self, target: &'s Target) -> &'s Component<'a> {
        &self.programs[&(target.kind, target.name.as_str())]
    }

    pub(super) fn components(&self) -> impl Iterator<Item = &Component<'a>> {
        self.libs
            .values()
            .chain(self.project.targets().map(|target| self.program(target)))
    }

    /// Generate framework sources and compile module providers for editor tools.
    pub fn generate(&self) -> Result<(), String> {
        let (project, opts) = (self.project, self.opts);
        let plans: Vec<_> = self.components().collect();
        run_codegen(project, &plans, opts)?;

        let units = plans
            .iter()
            .flat_map(|c| c.sources().map(move |src| (src, c.cflags.as_slice())));
        compile_units(
            project,
            opts,
            CompileMode::Editor,
            units.chain(project.modules.standard_sources()),
        )
        .map(drop)
    }

    fn editor_entries<'b>(&self, directory: &'b str) -> Vec<CompileEntry<'b>> {
        self.components()
            .flat_map(|component| {
                component.originals.iter().map(|src| {
                    let obj = object_path(self.opts, src);
                    let (arguments, _) = compile_command(
                        self.project,
                        self.opts,
                        src,
                        &obj,
                        &component.cflags,
                        CompileMode::Editor,
                    );
                    CompileEntry {
                        directory,
                        file: path_str(src),
                        output: path_str(&obj),
                        arguments,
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
            for src in component.originals {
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
        let active = (!project.modules.is_empty()).then(|| self.editor_entries(&directory));
        let stamp = opts.cache_dir().join("compile-db-v2.json");
        let mut key = DefaultHasher::new();
        if let Some(active) = &active {
            active.hash(&mut key);
        } else {
            self.hash_editor_templates(&directory, &mut key);
        }
        project.executables.hash(&mut key);
        let key = key.finish();
        // Older versions wrote it under build/, where a stale copy can confuse editors.
        let _ = generated::remove_file(&Path::new(BUILD_DIR).join(COMPILE_DB));
        if opts.cache
            && let Some(previous) = generated::read_cache::<DatabaseStamp>(&stamp)
            && previous.current(key, &project.root)
        {
            return Ok(None);
        }

        let entries = active.unwrap_or_else(|| self.editor_entries(&directory));
        let (changed, preserved) = write_database(&project.root, opts, entries, |file, output| {
            output.starts_with("firmware")
                || (project.executables != ExecutableSelection::ALL
                    && !project
                        .executables
                        .includes(&project.root, super::generator_hook::component_source(file)))
        })?;
        if opts.cache {
            DatabaseStamp::record(&stamp, key, preserved);
        }
        Ok(changed)
    }
}

/// Record the same arguments used for the build, including cached objects.
#[derive(Default)]
pub struct FirmwareCommands(Vec<(PathBuf, PathBuf, Vec<String>)>);

impl FirmwareCommands {
    pub fn record(&mut self, source: &Path, object: &Path, cmd: &[String]) {
        self.0.push((source.into(), object.into(), cmd.to_vec()));
    }

    pub fn write(self, root: &Path, opts: &Options, board: &str) -> Result<(), String> {
        let directory = path_str(root);
        let entries = self
            .0
            .into_iter()
            .map(|(source, output, arguments)| CompileEntry {
                directory: &directory,
                file: path_str(&source),
                output: path_str(&output),
                arguments,
            })
            .collect();
        let board_dir = Path::new("firmware").join(board);
        write_database(root, opts, entries, |_, output| {
            !output.starts_with(&board_dir)
        })?;
        Ok(())
    }
}

fn write_database(
    root: &Path,
    opts: &Options,
    active: Vec<CompileEntry<'_>>,
    preserve: impl Fn(&Path, &Path) -> bool,
) -> Result<(Option<usize>, Vec<PathBuf>), String> {
    let path = Path::new(COMPILE_DB);
    let previous = fs::read_to_string(path).ok();
    let mut entries = active
        .into_iter()
        .map(serde_json::to_value)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("cannot serialize {COMPILE_DB}: {e}"))?;
    let mut preserved = Vec::new();
    if let Some(previous) = &previous
        && let Ok(previous) = serde_json::from_str::<Vec<serde_json::Value>>(previous)
    {
        let base = opts.environment_dir();
        for entry in previous {
            if entry["directory"] == root.to_string_lossy().as_ref()
                && let Some(file) = entry["file"].as_str().map(Path::new)
                && let Some(output) = entry["output"].as_str().map(Path::new)
                // Named environments are nested inside the local build directory.
                && let Ok(output) = output.strip_prefix(&base)
                && !output.starts_with("environment")
                && preserve(file, output)
                && root.join(file).is_file()
            {
                preserved.push(file.to_path_buf());
                entries.push(entry);
            }
        }
    }
    let mut content = serde_json::to_string_pretty(&entries)
        .map_err(|e| format!("cannot serialize {COMPILE_DB}: {e}"))?;
    content.push('\n');

    let changed = previous.as_deref() != Some(content.as_str());
    if changed {
        generated::publish(path, &content, true)
            .map_err(|e| format!("cannot write {COMPILE_DB}: {e}"))?;
    }
    Ok((changed.then_some(entries.len()), preserved))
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
) -> Result<usize, String> {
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
    let steps = project_steps
        .iter()
        .chain(plans.iter().flat_map(|component| &component.plan.steps));
    let mut executed = project.generated.jobs_run;
    for stage in Stage::ALL {
        let jobs = steps
            .clone()
            .filter(|step| step.stage == stage)
            .filter_map(|step| generation_job(opts, step))
            .collect();
        executed += run_jobs(jobs, opts, None)?;
    }
    Ok(executed)
}

fn generation_job(opts: &Options, s: &CodegenStep) -> Option<Job> {
    if let Some(cutoff) = super::check_freshness(
        opts,
        &s.output,
        &s.additional_outputs,
        &s.cmd,
        &s.inputs,
        None,
    ) {
        if s.depfile
            .as_ref()
            .is_some_and(|path| depfile_stale(path, cutoff, s.tool))
            || (s.track_auxiliary
                && auxiliary_outputs(&s.output)
                    .is_none_or(|paths| paths.iter().any(|path| !path.is_file())))
        {
            opts.explain_rebuild(
                &s.output,
                "stale generator dependencies or missing auxiliary files",
            );
        } else {
            return None;
        }
    }
    Some(Job {
        verb: "Generating",
        label: format!("{} {}", s.tool, s.input.display()),
        output: s.output.clone(),
        additional_outputs: s.additional_outputs.clone(),
        cmd: s.cmd.iter().map(Into::into).collect(),
        stdout: s.stdout,
        track_auxiliary: s.track_auxiliary,
    })
}

fn depfile_stale(path: &Path, cutoff: SystemTime, tool: &str) -> bool {
    let Ok(contents) = generated::read_text(path) else {
        return true;
    };
    let stale = |input: &Path| mtime(input).is_none_or(|modified| modified > cutoff);
    match tool {
        "protoc" => protobuf::depfile_paths(&contents).is_none_or(|mut inputs| inputs.any(stale)),
        "qsb" => qt::shaders::depfile_paths(&contents).is_none_or(|mut inputs| inputs.any(stale)),
        _ => easypp_core::depfile::paths(&contents)
            .iter()
            .any(|input| stale(input)),
    }
}
