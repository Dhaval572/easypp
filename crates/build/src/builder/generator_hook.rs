//! Optional project-owned generators run before ordinary source discovery.

use super::{
    jobs::{Job, JobRunner, outputs_up_to_date},
    prune_outputs,
};
use easypp_core::{
    generated,
    layout::{BIN_DIR, ExecutableSelection, LIBS_DIR, TESTS_DIR, sorted_entries},
    options::Options,
    parallel::TaskGraph,
    process,
    source::executable_name,
    ui,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::BufReader;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

pub const SCRIPT: &str = "easypp/generate.py";

pub fn exists(root: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(root.join(SCRIPT)) {
        Ok(_) => Ok(true),
        Err(error) => match error.kind() {
            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => Ok(false),
            _ => Err(format!("cannot read {SCRIPT}: {error}")),
        },
    }
}

#[derive(Debug, Default)]
pub(crate) struct Generated {
    components: BTreeMap<PathBuf, ComponentFiles>,
    metadata: Vec<PathBuf>,
    inputs: BTreeSet<PathBuf>,
    pub(crate) export: Option<GeneratorExport>,
}

#[derive(Debug)]
pub struct GeneratorExport {
    pub root: PathBuf,
    pub jobs: Vec<GeneratorJob>,
    pub plan_inputs: Vec<PathBuf>,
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

#[derive(Clone, Debug, Deserialize, Hash, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GeneratorJob {
    pub name: String,
    pub component: PathBuf,
    #[serde(default)]
    pub inputs: Vec<PathBuf>,
    #[serde(default)]
    pub generated_inputs: Vec<PathBuf>,
    pub outputs: Vec<PathBuf>,
}

struct TaskPlan {
    task: GeneratorJob,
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
    inputs: Vec<PathBuf>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Declaration {
    Jobs(Vec<GeneratorJob>),
    Tracked(TrackedPlan),
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct TrackedPlan {
    plan_inputs: Vec<PathBuf>,
    jobs: Vec<GeneratorJob>,
}

#[derive(Deserialize, Serialize)]
struct CachedPlan<P> {
    fingerprint: u64,
    plan: P,
}

fn plan_fingerprint(
    root: &Path,
    python: &Path,
    inputs: &[PathBuf],
    started: Option<SystemTime>,
) -> Option<u64> {
    let mut key = DefaultHasher::new();
    process::program_identity(python).hash(&mut key);
    let mut environment: Vec<_> = std::env::vars_os().collect();
    environment.sort_unstable();
    environment.hash(&mut key);
    for path in std::iter::once(Path::new(SCRIPT)).chain(inputs.iter().map(PathBuf::as_path)) {
        path.hash(&mut key);
        match root.join(path).metadata() {
            Ok(metadata) => {
                let modified = metadata.modified().ok()?;
                if started.is_some_and(|start| modified > start) {
                    return None;
                }
                (modified, metadata.len(), metadata.is_dir()).hash(&mut key);
            }
            Err(_) => return None,
        }
    }
    Some(key.finish())
}

fn read_plan(root: &Path, opts: &Options, save_cache: bool) -> Result<Option<HookPlan>, String> {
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
    let cache = root.join(opts.dir()).join("generator-plan-v1.json");
    if opts.cache
        && let Ok(file) = generated::open_regular(&cache)
        && let Ok(cached) =
            serde_json::from_reader::<_, CachedPlan<TrackedPlan>>(BufReader::new(file))
        && cached
            .plan
            .plan_inputs
            .iter()
            .all(|path| relative(path).is_ok())
        && plan_fingerprint(root, &python, &cached.plan.plan_inputs, None)
            == Some(cached.fingerprint)
        && let Ok(tasks) = plan_tasks(root, opts, cached.plan.jobs)
    {
        return Ok(Some(HookPlan {
            python,
            tasks,
            inputs: cached.plan.plan_inputs,
        }));
    }

    let started = SystemTime::now();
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
    let declaration = serde_json::from_slice(&output.stdout).map_err(|error| {
        format!("{SCRIPT} plan must print a JSON job array or a tracked plan: {error}")
    })?;
    let (jobs, inputs, stored) = match declaration {
        Declaration::Jobs(jobs) => (jobs, Vec::new(), None),
        Declaration::Tracked(mut plan) => {
            plan.plan_inputs = plan
                .plan_inputs
                .iter()
                .map(|path| relative(path))
                .collect::<Result<_, _>>()?;
            let stored = (opts.cache && save_cache)
                .then(|| plan_fingerprint(root, &python, &plan.plan_inputs, Some(started)))
                .flatten()
                .and_then(|fingerprint| {
                    serde_json::to_string(&CachedPlan {
                        fingerprint,
                        plan: &plan,
                    })
                    .ok()
                });
            (plan.jobs, plan.plan_inputs, stored)
        }
    };
    let tasks = plan_tasks(root, opts, jobs)?;
    if let Some(stored) = stored {
        let _ = generated::write_if_changed(&cache, &stored);
    }
    Ok(Some(HookPlan {
        python,
        tasks,
        inputs,
    }))
}

/// Read declared files without running generation jobs.
pub(crate) fn declared_files(root: &Path, opts: &Options) -> Result<Generated, String> {
    Ok(
        read_plan(root, opts, false)?.map_or_else(Generated::default, |plan| {
            let mut generated = Generated::from_plans(plan.tasks.values());
            generated.inputs.extend(plan.inputs);
            generated
        }),
    )
}

pub(crate) fn generate(
    root: &Path,
    opts: &Options,
    selection: &ExecutableSelection,
    observe: impl FnOnce(&Generated),
) -> Result<Generated, String> {
    generate_selected(root, opts, selection, observe, false)
}

pub(crate) fn generate_for_export(
    root: &Path,
    opts: &Options,
    selection: &ExecutableSelection,
) -> Result<Generated, String> {
    generate_selected(root, opts, selection, |_| {}, true)
}

fn generate_selected(
    root: &Path,
    opts: &Options,
    selection: &ExecutableSelection,
    observe: impl FnOnce(&Generated),
    export: bool,
) -> Result<Generated, String> {
    let Some(HookPlan {
        python,
        tasks: mut plans,
        inputs,
    }) = read_plan(root, opts, true)?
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

    let mut generated = Generated::from_plans(plans.values());
    if export {
        generated.export = Some(GeneratorExport {
            root: opts.dir().join("gen/project"),
            jobs: plans.values().map(|plan| plan.task.clone()).collect(),
            plan_inputs: inputs.clone(),
        });
    }
    generated.inputs.extend(inputs);
    observe(&generated);
    let names: BTreeMap<_, _> = plans
        .keys()
        .enumerate()
        .map(|(index, name)| (name, index))
        .collect();
    let prerequisites: Vec<_> = plans
        .values()
        .map(|task| task.dependencies.iter().map(|name| names[name]).collect())
        .collect();
    let graph = TaskGraph::new(plans.into_values().zip(prerequisites).collect());
    let blocked = graph.blocked();
    if !blocked.is_empty() {
        let names = blocked
            .iter()
            .map(|&index| graph.tasks()[index].task.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!("{SCRIPT} has a cycle among jobs: {names}"));
    }

    // Remove obsolete paths before a new output needs to use the same path
    // as a directory or vice versa.
    prune_generated(opts, selection, &generated);
    let easypp = std::env::current_exe()
        .map_err(|error| format!("cannot locate easypp for {SCRIPT}: {error}"))?;
    let runner = JobRunner::new(opts);
    let completed = graph.run(opts.jobs, |plan| {
        match generation_job(plan, root, &python, &easypp) {
            Ok(Some(job)) => runner.run(job),
            Ok(None) => true,
            Err(error) => runner.fail(error),
        }
    });
    runner.finish(None, false)?;
    if !completed {
        return Err(format!("{SCRIPT} could not schedule all jobs"));
    }
    Ok(generated)
}

fn generation_job(
    plan: TaskPlan,
    root: &Path,
    python: &Path,
    easypp: &Path,
) -> Result<Option<Job>, String> {
    let name = &plan.task.name;
    if let Some(path) = plan.task.inputs.iter().find(|path| !path.is_file()) {
        return Err(format!(
            "{SCRIPT} job '{name}' is missing input {}",
            path.display()
        ));
    }
    let mut files = plan.outputs();
    let output = files.next().expect("validated generator output");
    let additional_outputs: Vec<_> = files.collect();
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
        python.as_os_str().to_owned(),
        "-B".into(),
        SCRIPT.into(),
        "generate".into(),
        name.into(),
        root.join(&plan.directory).into_os_string(),
        easypp.as_os_str().to_owned(),
    ];
    Ok(
        (!outputs_up_to_date(&output, &additional_outputs, &cmd, &inputs)).then(|| Job {
            verb: "Generating",
            label: format!("{SCRIPT} ({name})"),
            output,
            additional_outputs,
            cmd,
            stdout: false,
            track_auxiliary: false,
            compiler: false,
        }),
    )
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
    tasks: Vec<GeneratorJob>,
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
