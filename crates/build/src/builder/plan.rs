//! Build inputs, code generation, and the editor compilation database.

use super::compile::{
    base_includes, compile_command, compile_header_units, compile_units, source_flags,
};
use super::jobs::{Job, auxiliary_outputs, run_jobs};
use super::{object_path, path_str, up_to_date};
use crate::project::{Kind, Project, Target};
use easypp_core::{
    generated,
    layout::{BIN_DIR, BUILD_DIR, ExecutableSelection, TESTS_DIR},
    options::Options,
};
use easypp_deps::{
    codegen::Step as CodegenStep,
    glib, grammar,
    qt::{self, QtFiles},
};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

/// Written at the project root, where every LSP looks for it.
pub const COMPILE_DB: &str = "compile_commands.json";

/// A library or program with everything needed to build it, including the
/// files Qt's code generators produce for it.
pub(super) struct Component {
    /// Own sources plus generated moc_*.cpp.
    pub(super) sources: Vec<PathBuf>,
    /// Generated qrc_*.cpp: linked straight into programs, never archived.
    pub(super) resources: Vec<PathBuf>,
    /// Compiler flags for the component, including generated include paths.
    pub(super) cflags: Vec<String>,
    pub(super) plan: qt::Plan,
    pub(super) glib: Vec<CodegenStep>,
    pub(super) grammar: Vec<CodegenStep>,
}

impl Component {
    pub(super) fn produces_library(&self, opts: &Options) -> bool {
        !self.sources.is_empty() || (opts.shared && !self.resources.is_empty())
    }
}

fn gen_dir(opts: &Options, key: &str) -> PathBuf {
    opts.dir().join("gen").join(key)
}

pub(super) fn moc_predefines_path(opts: &Options) -> PathBuf {
    gen_dir(opts, "easypp").join("moc_predefs.h")
}

fn lib_key(name: &str) -> String {
    format!("libs/{name}")
}

pub(super) fn target_key(target: &Target) -> String {
    let sub = match target.kind {
        Kind::Bin => "bin",
        Kind::Test => "tests",
    };
    format!("{sub}/{}", target.name)
}

pub fn qml_typeinfo_path(opts: &Options, target: &Target) -> PathBuf {
    gen_dir(opts, &target_key(target)).join(qt::QML_TYPEINFO)
}

struct ComponentInputs<'a> {
    sources: &'a [PathBuf],
    cflags: &'a [String],
    qt: &'a QtFiles,
    gresource: &'a [PathBuf],
    grammar: &'a [grammar::Input],
    libraries: &'a [String],
}

fn component(
    project: &Project,
    opts: &Options,
    key: &str,
    inputs: ComponentInputs<'_>,
) -> Component {
    let ComponentInputs {
        sources,
        cflags: system_cflags,
        qt: qt_files,
        gresource,
        grammar: grammars,
        libraries: closure,
    } = inputs;
    let mut cflags = system_cflags.to_vec();
    let grammar_dir = gen_dir(opts, key).join("grammar");
    cflags.extend(
        grammar::include_dirs(grammars, &grammar_dir)
            .iter()
            .map(|directory| format!("-I{}", directory.display())),
    );
    if !qt_files.is_empty() || !gresource.is_empty() {
        cflags.push(format!("-I{}", gen_dir(opts, key).display()));
    }
    if qt_files.needs_dbus() {
        // qdbusxml2cpp names its generated header relative to the project root.
        cflags.extend(["-iquote".into(), ".".into()]);
    }
    if qt_files
        .qml
        .as_ref()
        .is_some_and(|qml| qml.module.is_some())
    {
        cflags.extend(
            qt_files
                .qml_header_dirs()
                .iter()
                .map(|dir| format!("-I{}", dir.display())),
        );
    }
    // Headers of used libraries may include their ui_*.h.
    for lib in closure {
        cflags.extend(
            grammar::include_dirs(
                &project.libs[lib].grammar,
                &gen_dir(opts, &lib_key(lib)).join("grammar"),
            )
            .iter()
            .map(|directory| format!("-I{}", directory.display())),
        );
        if !project.libs[lib].qt.is_empty() || !project.libs[lib].gresource.is_empty() {
            cflags.push(format!("-I{}", gen_dir(opts, &lib_key(lib)).display()));
        }
    }
    let plan = match &project.qt_tools {
        Some(tools) if qt_files.needs_qt() => {
            let mut flags = base_includes();
            flags.extend(cflags.iter().cloned());
            qt::plan(
                tools,
                qt_files,
                &gen_dir(opts, key),
                &qt::moc_flags(&flags),
                &moc_predefines_path(opts),
            )
        }
        _ => qt::Plan::default(),
    };
    let glib = glib::plan(gresource, &gen_dir(opts, key));
    let mut resources = plan.resources.clone();
    resources.extend(glib.iter().map(|step| step.output.clone()));
    let mut all_sources = sources.to_vec();
    all_sources.extend(plan.sources.iter().cloned());
    let grammar = grammar::plan(grammars, &grammar_dir);
    all_sources.extend(grammar.iter().map(|step| step.output.clone()));
    Component {
        sources: all_sources,
        resources,
        cflags,
        plan,
        glib,
        grammar,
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
                        &lib_key(name),
                        ComponentInputs {
                            sources: &lib.sources,
                            cflags: &lib.cflags,
                            qt: &lib.qt,
                            gresource: &lib.gresource,
                            grammar: &lib.grammar,
                            libraries: &lib.closure,
                        },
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
                        &target_key(target),
                        ComponentInputs {
                            sources: &target.sources,
                            cflags: &target.cflags,
                            qt: &target.qt,
                            gresource: &target.gresource,
                            grammar: &target.grammar,
                            libraries: &target.libs,
                        },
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

    /// Rewrites the editor's compilation database when its contents change.
    /// Returns the number of entries when the file was written.
    pub fn write_compile_commands(&self) -> Result<Option<usize>, String> {
        let (project, opts) = (self.project, self.opts);
        let directory = path_str(&project.root);
        let path = Path::new(COMPILE_DB);
        let previous = fs::read_to_string(path).ok();
        let mut entries: Vec<_> = self
            .components()
            .flat_map(|component| {
                component
                    .sources
                    .iter()
                    .filter(|src| src.starts_with("src"))
                    .map(|src| {
                        let obj = object_path(opts, src);
                        serde_json::json!({
                            "directory": directory,
                            "file": path_str(src),
                            "output": path_str(&obj),
                            "arguments": compile_command(project, opts, src, &obj, &component.cflags),
                        })
                    })
            })
            .collect();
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
                (unselected || other_name) && project.root.join(file).is_file()
            }));
        }
        let mut content = serde_json::to_string_pretty(&entries)
            .map_err(|e| format!("cannot serialize {COMPILE_DB}: {e}"))?;
        content.push('\n');

        // Older versions wrote it under build/, where a stale copy can confuse editors.
        let _ = generated::remove_file(&Path::new(BUILD_DIR).join(COMPILE_DB));
        if previous.as_deref() == Some(content.as_str()) {
            return Ok(None);
        }
        generated::publish(path, &content, true)
            .map_err(|e| format!("cannot write {COMPILE_DB}: {e}"))?;
        Ok(Some(entries.len()))
    }
}

pub(super) fn run_codegen(
    project: &Project,
    plans: &[&Component],
    opts: &Options,
) -> Result<(), String> {
    if plans.iter().any(|component| component.plan.needs_moc()) {
        let output = moc_predefines_path(opts);
        let mut cmd = source_flags(opts, Path::new("predefines.cpp"), &[], &["-fPIC".into()]);
        // The build runner supplies an empty stdin. Ask the same compiler as
        // the library so moc sees its platform and C++ feature macros.
        cmd.extend([
            "-dM".into(),
            "-E".into(),
            "-x".into(),
            "c++".into(),
            "-".into(),
            "-o".into(),
            path_str(&output),
        ]);
        let predefines = CodegenStep {
            tool: "moc predefines",
            stdout: false,
            track_auxiliary: false,
            input: PathBuf::from(&cmd[0]),
            inputs: vec![],
            output,
            additional_outputs: vec![],
            cmd,
        };
        run_generated(project, opts, std::iter::once(&predefines))?;
    }
    for (path, contents) in plans.iter().flat_map(|plan| &plan.plan.generated_files) {
        generated::write_if_changed(path, contents)
            .map_err(|e| format!("cannot write Qt generated input {}: {e}", path.display()))?;
    }
    let share = super::generated_share(opts);
    let catalogs: Vec<_> = project
        .gettext
        .iter()
        .map(|catalog| catalog.step(&share))
        .collect();
    run_generated(project, opts, catalogs.iter())?;
    run_generated(
        project,
        opts,
        plans.iter().flat_map(|component| &component.grammar),
    )?;
    for phase in qt::Plan::PHASES {
        run_generated(
            project,
            opts,
            plans.iter().flat_map(|component| phase(&component.plan)),
        )?;
    }
    run_generated(
        project,
        opts,
        plans.iter().flat_map(|component| &component.glib),
    )
}

fn run_generated<'a>(
    project: &Project,
    opts: &Options,
    steps: impl Iterator<Item = &'a CodegenStep>,
) -> Result<(), String> {
    let jobs = steps
        .filter(|s| {
            !up_to_date(&s.output, &s.cmd, &s.inputs)
                || s.additional_outputs.iter().any(|p| !p.is_file())
                || (s.track_auxiliary
                    && auxiliary_outputs(&s.output)
                        .is_none_or(|paths| paths.iter().any(|path| !path.is_file())))
        })
        .map(|s| Job {
            verb: "Generating",
            label: format!("{} {}", s.tool, s.input.display()),
            output: s.output.clone(),
            additional_outputs: s.additional_outputs.clone(),
            cmd: s.cmd.clone(),
            compiler: false,
            stdout: s.stdout,
            track_auxiliary: s.track_auxiliary,
        })
        .collect();
    run_jobs(jobs, opts, project)
}
