//! The shared shape of every code generator: commands to run, the order to run
//! them in, and what each generated file is for.
//!
//! A generator only decides which inputs it owns and which commands turn them
//! into files. The build engine runs, tracks and prunes every step the same
//! way, using the [`Stage`] and [`Role`] recorded here.

mod inputs;
mod tools;

pub use inputs::{Context, Inputs};
pub use tools::{Need, Tool, Tools};

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// When a step runs. Every step of a stage may run in parallel, after all
/// steps of the stages before it.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Stage {
    /// Intermediate inputs for source generators.
    Input,
    /// Headers and translation units that later generators read or include,
    /// and generators nothing else depends on.
    Prepare,
    /// moc, rcc and catalogs, which can need the headers of [`Stage::Prepare`].
    Generate,
    /// Collect moc metadata that other components' generators consume.
    Collect,
    /// QML type registration, which reads moc's metatype JSON.
    Register,
    /// Resource bundles that embed the outputs of earlier stages.
    Bundle,
}

impl Stage {
    pub const ALL: [Self; 6] = [
        Self::Input,
        Self::Prepare,
        Self::Generate,
        Self::Collect,
        Self::Register,
        Self::Bundle,
    ];
}

/// What the primary output of a step is used for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Role {
    /// Compiled into the component itself.
    Source,
    /// Compiled and linked straight into every program that uses the
    /// component. Self-registering objects would be dropped from an archive.
    Resource,
    /// Included, embedded, installed or read by another generator.
    Other,
}

/// One code-generation command.
#[derive(Clone, Debug)]
pub struct Step {
    /// Label shown while generating, such as `moc` or `rcc (QML)`.
    pub tool: &'static str,
    pub stage: Stage,
    pub role: Role,
    /// The input named in progress output.
    pub input: PathBuf,
    pub output: PathBuf,
    pub cmd: Vec<String>,
    /// Publish standard output instead of having the command write the file.
    pub stdout: bool,
    /// Track extra files emitted beside the primary output in a private directory.
    pub track_auxiliary: bool,
    /// Files whose change makes the output stale.
    pub inputs: Vec<PathBuf>,
    pub additional_outputs: Vec<PathBuf>,
    /// Additional outputs compiled into the component.
    pub additional_sources: Vec<PathBuf>,
    /// Make-style list of inputs discovered by the generator itself.
    pub depfile: Option<PathBuf>,
}

/// Command-line text for a path or argument.
pub fn arg(value: impl AsRef<OsStr>) -> String {
    value.as_ref().to_string_lossy().into_owned()
}

impl Step {
    /// Run `program` on `input` to write `output`. The input is also the first
    /// dependency; the step defaults to [`Stage::Prepare`] and [`Role::Other`].
    pub fn new(
        tool: &'static str,
        program: impl AsRef<OsStr>,
        input: impl Into<PathBuf>,
        output: impl Into<PathBuf>,
    ) -> Self {
        let input = input.into();
        Self {
            tool,
            stage: Stage::Prepare,
            role: Role::Other,
            inputs: vec![input.clone()],
            input,
            output: output.into(),
            cmd: vec![arg(program)],
            stdout: false,
            track_auxiliary: false,
            additional_outputs: Vec::new(),
            additional_sources: Vec::new(),
            depfile: None,
        }
    }

    pub fn outputs(&self) -> impl Iterator<Item = &PathBuf> {
        std::iter::once(&self.output).chain(&self.additional_outputs)
    }

    pub fn stage(mut self, stage: Stage) -> Self {
        self.stage = stage;
        self
    }

    pub fn role(mut self, role: Role) -> Self {
        self.role = role;
        self
    }

    pub fn arg(mut self, value: impl AsRef<OsStr>) -> Self {
        self.cmd.push(arg(value));
        self
    }

    pub fn args<I>(mut self, values: I) -> Self
    where
        I: IntoIterator,
        I::Item: AsRef<OsStr>,
    {
        self.cmd.extend(values.into_iter().map(arg));
        self
    }

    /// Also regenerate when `path` changes.
    pub fn depends_on(mut self, path: impl Into<PathBuf>) -> Self {
        self.inputs.push(path.into());
        self
    }

    /// Replace the dependencies, for steps whose labelled input is not what
    /// they read.
    pub fn dependencies(mut self, paths: impl IntoIterator<Item = PathBuf>) -> Self {
        self.inputs = paths.into_iter().collect();
        self
    }

    /// Another file the command writes beside its primary output.
    pub fn also_writes(mut self, path: impl Into<PathBuf>) -> Self {
        self.additional_outputs.push(path.into());
        self
    }

    pub fn also_compiles(mut self, path: PathBuf) -> Self {
        self.additional_outputs.push(path.clone());
        self.additional_sources.push(path);
        self
    }

    pub fn writes_depfile(mut self, path: PathBuf) -> Self {
        self.additional_outputs.push(path.clone());
        self.depfile = Some(path);
        self
    }

    pub fn capture_stdout(mut self) -> Self {
        self.stdout = true;
        self
    }

    pub fn track_auxiliary(mut self, track: bool) -> Self {
        self.track_auxiliary = track;
        self
    }
}

/// A file easypp writes itself, such as a resource manifest.
#[derive(Clone, Debug)]
pub struct GeneratedFile {
    pub path: PathBuf,
    pub contents: String,
    pub role: Role,
}

/// Everything generated for one component.
#[derive(Default, Debug)]
pub struct Plan {
    pub steps: Vec<Step>,
    pub files: Vec<GeneratedFile>,
}

impl Plan {
    pub fn push(&mut self, step: Step) -> &Step {
        self.steps.push(step);
        self.steps.last().unwrap()
    }

    pub fn write(&mut self, path: PathBuf, contents: String, role: Role) {
        self.files.push(GeneratedFile {
            path,
            contents,
            role,
        });
    }

    pub fn uses(&self, tool: &str) -> bool {
        self.steps.iter().any(|step| step.tool == tool)
    }

    pub fn stage(&self, stage: Stage) -> impl Iterator<Item = &Step> {
        self.steps.iter().filter(move |step| step.stage == stage)
    }

    fn outputs(&self, role: Role) -> impl Iterator<Item = &Path> + Clone {
        self.steps
            .iter()
            .filter(move |step| step.role == role)
            .map(|step| step.output.as_path())
            .chain(
                self.files
                    .iter()
                    .filter(move |file| file.role == role)
                    .map(|file| file.path.as_path()),
            )
    }

    /// Generated sources compiled into the component itself.
    pub fn sources(&self) -> impl Iterator<Item = &Path> + Clone {
        self.outputs(Role::Source).chain(
            self.steps
                .iter()
                .flat_map(|step| step.additional_sources.iter().map(PathBuf::as_path)),
        )
    }

    /// Generated resource and registration sources, linked directly into programs.
    pub fn resources(&self) -> impl Iterator<Item = &Path> + Clone {
        self.outputs(Role::Resource)
    }

    /// Every file a step writes, including those it only records in an
    /// auxiliary manifest, which the caller lists separately.
    pub fn written_files(&self) -> impl Iterator<Item = &Path> {
        self.steps
            .iter()
            .flat_map(Step::outputs)
            .chain(self.files.iter().map(|file| &file.path))
            .map(PathBuf::as_path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_commands_and_classifies_outputs() {
        let mut plan = Plan::default();
        plan.push(
            Step::new("uic", "/qt/uic", "a/form.ui", "gen/ui_form.h")
                .arg("a/form.ui")
                .args(["-o", "gen/ui_form.h"]),
        );
        plan.push(
            Step::new("moc", "/qt/moc", Path::new("a/w.hpp"), "gen/moc_w.cpp")
                .stage(Stage::Generate)
                .role(Role::Source)
                .depends_on("gen/predefs.h"),
        );
        plan.write("gen/loader.cpp".into(), String::new(), Role::Resource);
        assert_eq!(
            plan.steps[0].cmd,
            ["/qt/uic", "a/form.ui", "-o", "gen/ui_form.h"]
        );
        assert_eq!(
            plan.steps[1].inputs,
            [Path::new("a/w.hpp"), Path::new("gen/predefs.h")]
        );
        assert_eq!(
            plan.sources().collect::<Vec<_>>(),
            [Path::new("gen/moc_w.cpp")]
        );
        assert_eq!(
            plan.resources().collect::<Vec<_>>(),
            [Path::new("gen/loader.cpp")]
        );
        assert_eq!(plan.stage(Stage::Generate).count(), 1);
        assert!(plan.uses("moc") && !plan.uses("rcc"));
    }
}
