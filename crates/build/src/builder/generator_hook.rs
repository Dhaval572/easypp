//! Optional project-owned generators run before ordinary source discovery.

use super::{
    jobs::{Job, run_jobs},
    path_str, prune_outputs, up_to_date,
};
use easypp_core::{
    generated,
    layout::{BIN_DIR, ExecutableSelection, LIBS_DIR, TESTS_DIR, sorted_entries},
    options::Options,
    process,
    source::{Lang, executable_name},
    ui,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

pub const SCRIPT: &str = "easypp/generate.py";

pub fn exists(root: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(root.join(SCRIPT)) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("cannot read {SCRIPT}: {error}")),
    }
}

#[derive(Debug, Default)]
pub(crate) struct Generated {
    components: BTreeMap<PathBuf, ComponentFiles>,
    metadata: Vec<PathBuf>,
    inputs: BTreeSet<PathBuf>,
}

#[derive(Debug)]
struct ComponentFiles {
    directory: PathBuf,
    files: Vec<PathBuf>,
}

impl Generated {
    fn from_plans<'a>(plans: impl Iterator<Item = &'a TaskPlan>) -> Self {
        let mut generated = Self::default();
        generated.inputs.insert(PathBuf::from(SCRIPT));
        for plan in plans {
            generated
                .components
                .entry(plan.task.component.clone())
                .or_insert_with(|| ComponentFiles {
                    directory: plan.directory.clone(),
                    files: Vec::new(),
                })
                .files
                .extend(plan.outputs());
            generated.metadata.push(plan.state.clone());
            generated.inputs.extend(plan.task.inputs.iter().cloned());
        }
        generated
    }

    pub(crate) fn files(&self, component: &Path) -> &[PathBuf] {
        self.components
            .get(component)
            .map_or(&[], |part| &part.files)
    }

    pub(crate) fn include_dir(&self, component: &Path) -> Option<&Path> {
        Some(&self.components.get(component)?.directory)
    }

    pub(crate) fn include_flag(&self, component: &Path) -> Option<String> {
        self.include_dir(component)
            .map(|path| format!("-I{}", path.display()))
    }

    pub(crate) fn library_root(&self) -> Option<&Path> {
        self.components
            .iter()
            .find(|(component, _)| component.starts_with(LIBS_DIR))
            .and_then(|(_, files)| files.directory.parent())
    }

    pub(crate) fn include_flags(&self, component: &Path) -> impl Iterator<Item = String> {
        self.include_flag(component).into_iter().chain(
            self.library_root()
                .map(|path| format!("-I{}", path.display())),
        )
    }

    pub(crate) fn owner(&self, file: &Path) -> Option<&Path> {
        self.components
            .iter()
            .find(|(_, part)| file.starts_with(&part.directory))
            .map(|(component, _)| component.as_path())
    }

    pub(crate) fn program_sources(&self) -> impl Iterator<Item = &PathBuf> {
        self.components
            .iter()
            .filter(|(component, _)| !component.starts_with(LIBS_DIR))
            .flat_map(|(_, part)| &part.files)
            .filter(|file| Lang::of(file).is_some())
    }

    pub(crate) fn written_files(&self) -> impl Iterator<Item = &PathBuf> {
        self.components
            .values()
            .flat_map(|part| &part.files)
            .chain(&self.metadata)
    }

    pub(crate) fn inputs(&self) -> impl Iterator<Item = &PathBuf> {
        self.inputs.iter()
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Task {
    name: String,
    component: PathBuf,
    #[serde(default)]
    inputs: Vec<PathBuf>,
    #[serde(default)]
    generated_inputs: Vec<PathBuf>,
    outputs: Vec<PathBuf>,
}

struct TaskPlan {
    task: Task,
    directory: PathBuf,
    state: PathBuf,
    dependencies: BTreeSet<String>,
}

impl TaskPlan {
    fn outputs(&self) -> impl Iterator<Item = PathBuf> {
        self.task
            .outputs
            .iter()
            .map(|file| self.directory.join(file))
    }
}

struct HookPlan {
    python: PathBuf,
    tasks: BTreeMap<String, TaskPlan>,
}

fn read_plan(root: &Path, opts: &Options) -> Result<Option<HookPlan>, String> {
    if !exists(root)? {
        return Ok(None);
    }
    let script = root.join(SCRIPT);
    generated::open_regular(&script).map_err(|error| format!("cannot read {SCRIPT}: {error}"))?;
    let python = process::find_in_path("python3")
        .or_else(|| {
            if cfg!(windows) {
                process::find_in_path("python")
            } else {
                None
            }
        })
        .ok_or_else(|| format!("{SCRIPT} needs Python 3 on PATH"))?;
    let mut command = opts.build_command(&python);
    command.current_dir(root).args(["-B", SCRIPT, "plan"]);
    let output = process::output_with_progress(&mut command, |elapsed| {
        ui::status(
            "Waiting",
            &format!(
                "{SCRIPT} is still planning ({} s elapsed)",
                elapsed.as_secs()
            ),
        );
    })
    .map_err(|error| format!("cannot run {SCRIPT} plan: {error}"))?;
    if !output.stderr.is_empty() {
        eprint!("{}", String::from_utf8_lossy(&output.stderr));
    }
    if !output.status.success() {
        return Err(format!("{SCRIPT} plan failed ({})", output.status));
    }
    let tasks: Vec<Task> = serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("{SCRIPT} plan must print a JSON array of jobs: {error}"))?;

    let tasks = plan_tasks(root, opts, tasks)?;
    Ok(Some(HookPlan { python, tasks }))
}

/// Read declared files without running generation jobs.
pub(crate) fn declared_files(root: &Path, opts: &Options) -> Result<Generated, String> {
    Ok(
        read_plan(root, opts)?.map_or_else(Generated::default, |plan| {
            Generated::from_plans(plan.tasks.values())
        }),
    )
}

pub(crate) fn generate(
    root: &Path,
    opts: &Options,
    selection: &ExecutableSelection,
    observe: impl FnOnce(&Generated),
) -> Result<Generated, String> {
    let Some(HookPlan {
        python,
        tasks: mut plans,
    }) = read_plan(root, opts)?
    else {
        let generated = Generated::default();
        observe(&generated);
        return Ok(generated);
    };
    plans.retain(|_, plan| {
        let component = &plan.task.component;
        component.starts_with(LIBS_DIR)
            || (selection
                .directories()
                .any(|dir| component.starts_with(dir))
                && selection.name.as_ref().is_none_or(|selected| {
                    executable_name(&root.join(component)).as_ref() == Some(selected)
                }))
    });

    let generated = Generated::from_plans(plans.values());
    observe(&generated);
    let batches = schedule(plans)?;
    // Remove obsolete paths before a new output needs to use the same path
    // as a directory or vice versa.
    prune_generated(opts, selection, &generated);
    let easypp = std::env::current_exe()
        .map_err(|error| format!("cannot locate easypp for {SCRIPT}: {error}"))?;
    for batch in batches {
        let mut jobs = Vec::new();
        for plan in batch {
            let name = &plan.task.name;
            if let Some(path) = plan.task.inputs.iter().find(|path| !path.is_file()) {
                return Err(format!(
                    "{SCRIPT} job '{name}' is missing input {}",
                    path.display()
                ));
            }
            let files: Vec<_> = plan.outputs().collect();
            let state = serde_json::to_string(&plan.task).map_err(|error| error.to_string())?;
            generated::write_if_changed(&plan.state, &state)
                .map_err(|error| format!("cannot record job '{name}': {error}"))?;
            let inputs: Vec<_> = [PathBuf::from(SCRIPT), plan.state.clone()]
                .into_iter()
                .chain(plan.task.inputs.iter().cloned())
                .chain(
                    plan.task
                        .generated_inputs
                        .iter()
                        .map(|file| plan.directory.join(file)),
                )
                .collect();
            let cmd = vec![
                path_str(&python),
                "-B".into(),
                SCRIPT.into(),
                "generate".into(),
                name.clone(),
                path_str(&root.join(&plan.directory)),
                path_str(&easypp),
            ];
            if !up_to_date(&files[0], &cmd, &inputs)
                || files
                    .iter()
                    .any(|file| !fs::symlink_metadata(file).is_ok_and(|info| info.is_file()))
            {
                jobs.push(Job {
                    verb: "Generating",
                    label: format!("{SCRIPT} ({name})"),
                    output: files[0].clone(),
                    additional_outputs: files[1..].to_vec(),
                    cmd,
                    stdout: false,
                    track_auxiliary: false,
                    compiler: false,
                });
            }
        }
        run_jobs(jobs, opts, None)?;
    }
    Ok(generated)
}

fn schedule(mut pending: BTreeMap<String, TaskPlan>) -> Result<Vec<Vec<TaskPlan>>, String> {
    let mut batches = Vec::new();
    while !pending.is_empty() {
        let ready: Vec<_> = pending
            .iter()
            .filter(|(_, plan)| {
                plan.dependencies
                    .iter()
                    .all(|dep| !pending.contains_key(dep))
            })
            .map(|(name, _)| name.clone())
            .collect();
        if ready.is_empty() {
            return Err(format!(
                "{SCRIPT} has a cycle among jobs: {}",
                pending.keys().cloned().collect::<Vec<_>>().join(", ")
            ));
        }
        batches.push(
            ready
                .into_iter()
                .map(|name| pending.remove(&name).unwrap())
                .collect(),
        );
    }
    Ok(batches)
}

fn prune_generated(opts: &Options, selection: &ExecutableSelection, generated: &Generated) {
    let root = opts.dir().join("gen/project");
    let expected = generated.written_files().cloned().collect();
    prune_outputs(&root.join(LIBS_DIR), &expected);
    for dir in selection.directories() {
        let folder = root.join(dir);
        if let Some(name) = &selection.name {
            for entry in sorted_entries(Path::new(dir)) {
                if executable_name(&entry).as_ref() == Some(name) {
                    prune_outputs(&folder.join(entry.file_name().unwrap()), &expected);
                }
            }
        } else {
            prune_outputs(&folder, &expected);
        }
    }
}

fn plan_tasks(
    root: &Path,
    opts: &Options,
    tasks: Vec<Task>,
) -> Result<BTreeMap<String, TaskPlan>, String> {
    let mut plans = BTreeMap::new();
    let mut owners = BTreeMap::new();
    for mut task in tasks {
        let name = task.name.clone();
        let bad = |message: &str| format!("{SCRIPT} job '{name}': {message}");
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return Err(bad(
                "use a job name containing letters, digits, underscores or hyphens",
            ));
        }
        task.component = relative(&task.component)?;
        let parent = task.component.parent();
        let is_library = parent == Some(Path::new(LIBS_DIR)) && root.join(&task.component).is_dir();
        let is_program = [BIN_DIR, TESTS_DIR]
            .iter()
            .any(|dir| parent == Some(Path::new(dir)))
            && executable_name(&root.join(&task.component)).is_some()
            && root.join(&task.component).exists();
        if !is_library && !is_program {
            return Err(bad(&format!(
                "component {} is not an existing library, program or test",
                task.component.display()
            )));
        }
        if task.outputs.is_empty() {
            return Err(bad("declare at least one output"));
        }
        let directory = opts.dir().join("gen/project").join(&task.component);
        for file in &mut task.outputs {
            *file = relative(file)?;
            if file.components().any(|part| {
                matches!(
                    part.as_os_str()
                        .to_string_lossy()
                        .to_ascii_lowercase()
                        .as_str(),
                    ".easypp-jobs" | ".easypp-stamps"
                )
            }) {
                return Err(bad(&format!(
                    "output {} uses a reserved directory",
                    file.display()
                )));
            }
            let output = directory.join(file);
            if let Some(other) = owners.insert(output.clone(), name.clone()) {
                return Err(bad(&format!(
                    "{} is also produced by job '{other}'",
                    output.display()
                )));
            }
        }
        for file in task.inputs.iter_mut().chain(&mut task.generated_inputs) {
            *file = relative(file)?;
        }
        let state = directory.join(".easypp-jobs").join(format!("{name}.json"));
        let plan = TaskPlan {
            task,
            directory,
            state,
            dependencies: BTreeSet::new(),
        };
        if plans.insert(name.clone(), plan).is_some() {
            return Err(bad("job names must be unique"));
        }
    }

    for path in owners.keys() {
        if path
            .ancestors()
            .skip(1)
            .any(|parent| owners.contains_key(parent))
        {
            return Err(format!(
                "{SCRIPT}: an output directory of {} is also declared as a file",
                path.display()
            ));
        }
    }
    for (name, plan) in &mut plans {
        for file in &plan.task.generated_inputs {
            let Some(owner) = owners.get(&plan.directory.join(file)) else {
                return Err(format!(
                    "{SCRIPT} job '{name}': no job in this component generates {}",
                    file.display()
                ));
            };
            plan.dependencies.insert(owner.clone());
        }
    }
    Ok(plans)
}

fn relative(path: &Path) -> Result<PathBuf, String> {
    if path.as_os_str().is_empty()
        || !path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err(format!(
            "{SCRIPT}: expected a relative project path, got {}",
            path.display()
        ));
    }
    Ok(path.components().collect())
}
