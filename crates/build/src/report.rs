//! A record of a successful user-space build for comparing build environments.

use crate::{
    cuda,
    project::{BuildInputs, Kind, Project, Target},
};
use easypp_core::{generated, layout, options::Options, process, source::Lang, toolchain, ui};
use easypp_deps::{
    dependency, kde,
    system::{self, SysDep},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const SCHEMA_VERSION: u64 = 1;

#[derive(Clone, Copy)]
pub enum TargetKind<'a> {
    Programs,
    TestBuild {
        binaries: bool,
    },
    Tests {
        args: &'a [String],
        timeout: u64,
        reframe: Option<&'a [PathBuf]>,
    },
}

impl<'a> TargetKind<'a> {
    fn checks(self) -> &'a [PathBuf] {
        match self {
            Self::Tests {
                reframe: Some(files),
                ..
            } => files,
            _ => &[],
        }
    }

    fn filename(self) -> &'static str {
        match self {
            Self::Programs | Self::TestBuild { .. } => "build-report.json",
            Self::Tests { .. } => "test-build-report.json",
        }
    }

    pub fn test_inputs(self, root: &Path) -> Result<TestInputs, String> {
        let files = match self {
            Self::Programs => Value::Null,
            _ => json!(test_files(root, self.checks())?),
        };
        let mut invocation = Value::Null;
        if let Self::Tests {
            args,
            timeout,
            reframe,
        } = self
        {
            invocation = json!({"arguments": args, "timeout_seconds": timeout});
            if reframe.is_some() {
                invocation["backend"] = json!("reframe");
                invocation["reframe"] = reframe_inputs()?;
            }
        }
        Ok(TestInputs { files, invocation })
    }
}

/// Compare both sides of compilation without repeating toolchain discovery.
pub struct TestInputs {
    files: Value,
    invocation: Value,
}

impl TestInputs {
    fn verify(&self, files: &Value, invocation: &Value) -> Result<(), String> {
        compare(&self.files, files, "test_files")
            .and_then(|()| compare(&self.invocation, invocation, "test_invocation"))
            .map_err(|detail| format!("test inputs changed during compilation: {detail}"))
    }

    pub fn recheck(self, kind: TargetKind<'_>, root: &Path) -> Result<(), String> {
        let after = kind.test_inputs(root)?;
        self.verify(&after.files, &after.invocation)
    }
}

pub fn read(path: &Path) -> Result<Value, String> {
    let error = |message| {
        format!(
            "cannot read frozen build report {}: {message}",
            path.display()
        )
    };
    let content = fs::read(path).map_err(|err| error(err.to_string()))?;
    let report: Value = serde_json::from_slice(&content).map_err(|err| error(err.to_string()))?;
    if report["schema_version"].as_u64() != Some(SCHEMA_VERSION) {
        return Err(error(format!("expected schema version {SCHEMA_VERSION}")));
    }
    Ok(report)
}

pub fn check(
    mut expected: Value,
    project: &Project,
    opts: &Options,
    targets: &[&Target],
    kind: TargetKind<'_>,
) -> Result<TestInputs, String> {
    if let Some(cuda) = &project.cuda
        && cuda.architecture().is_none()
        && cuda::contains_sources(
            project
                .libs
                .values()
                .flat_map(|lib| &lib.build.sources)
                .chain(targets.iter().flat_map(|target| &target.build.sources)),
        )
    {
        return Err("frozen build: select the recorded CUDA architecture with `easypp cuda-arch` before building".into());
    }
    if matches!(kind, TargetKind::TestBuild { .. })
        && let Some(fields) = expected.as_object_mut()
    {
        fields.remove("test_invocation");
    }
    // Older reports preserved file-list order and the spelling of hex pins.
    if let Some(records) = expected
        .get_mut("source_dependencies")
        .and_then(Value::as_object_mut)
    {
        for record in records.values_mut() {
            if let Some(source) = record.get_mut("source")
                && let Ok(spec) =
                    easypp_core::project_config::SourceDependency::deserialize(&*source)
            {
                *source = json!(spec);
            }
        }
    }
    let root = project.root.to_string_lossy();
    let expected = comparable(expected, &root);
    let actual = snapshot(project, opts, targets, kind)?;
    // The post-build check compares paths within this checkout.
    let invocation = actual["test_invocation"].clone();
    let mut actual = comparable(actual, &root);
    compare(&expected, &actual, "").map_err(|detail| format!("frozen build: {detail}"))?;
    Ok(TestInputs {
        files: actual["test_files"].take(),
        invocation,
    })
}

fn comparable(mut report: Value, fallback_root: &str) -> Value {
    let root = report
        .as_object_mut()
        .and_then(|fields| fields.remove("project_root"))
        .unwrap_or_default();
    let root = root.as_str().unwrap_or(fallback_root);
    if Path::new(root).is_absolute() && root != "/" {
        normalize_checkout(&mut report, root, &format!("{root}/"));
    }
    report
}

fn normalize_checkout(value: &mut Value, root: &str, prefix: &str) {
    let normalize = |child: &mut Value| normalize_checkout(child, root, prefix);
    match value {
        Value::Array(values) => values.iter_mut().for_each(normalize),
        Value::Object(fields) => fields.values_mut().for_each(normalize),
        Value::String(text) if text == root => *text = "<checkout>".into(),
        Value::String(text) if text.contains(prefix) => *text = text.replace(prefix, "<checkout>/"),
        _ => {}
    }
}

fn compare(expected: &Value, actual: &Value, field: &str) -> Result<(), String> {
    match (expected, actual) {
        (Value::Object(expected), Value::Object(actual)) => {
            for (name, value) in actual {
                let path = if field.is_empty() {
                    name.clone()
                } else {
                    format!("{field}.{name}")
                };
                let recorded = expected
                    .get(name)
                    .ok_or_else(|| format!("report is missing {path}"))?;
                compare(recorded, value, &path)?;
            }
            if let Some(name) = expected.keys().find(|name| !actual.contains_key(*name)) {
                return Err(format!("unexpected report field {name}"));
            }
        }
        (Value::Array(expected), Value::Array(actual)) => {
            if expected.len() != actual.len() {
                return Err(format!(
                    "{field} has {} entries, expected {}",
                    actual.len(),
                    expected.len()
                ));
            }
            for (i, (recorded, value)) in expected.iter().zip(actual).enumerate() {
                compare(recorded, value, &format!("{field}[{i}]"))?;
            }
        }
        _ if expected != actual => {
            return Err(format!(
                "{field} differs (expected {expected}, found {actual})"
            ));
        }
        _ => {}
    }
    Ok(())
}

pub fn write(
    project: &Project,
    opts: &Options,
    targets: &[&Target],
    kind: TargetKind<'_>,
    before: TestInputs,
) -> Result<(), String> {
    let report = snapshot(project, opts, targets, kind)?;
    before.verify(&report["test_files"], &report["test_invocation"])?;
    let path = opts.dir().join(kind.filename());
    let error = |error| format!("cannot write {}: {error}", path.display());
    let content = format!("{report:#}\n");
    fs::create_dir_all(opts.dir()).map_err(error)?;
    generated::publish(&path, &content, true).map_err(error)?;
    ui::status("Wrote", &path.display().to_string());
    Ok(())
}

pub fn snapshot(
    project: &Project,
    opts: &Options,
    targets: &[&Target],
    kind: TargetKind<'_>,
) -> Result<Value, String> {
    let entry = |name: &str, build: &BuildInputs| {
        let mut entry = json!({
            "name": name,
            "project_libraries": build.linked_libs(opts.shared),
            "dependencies": build.system.iter().map(SysDep::label).collect::<Vec<_>>(),
            "compile_flags": build.cflags,
            "link_flags": build.link_flags,
        });
        for source in &build.sources {
            let options: Vec<_> = project.compile_options(source).collect();
            if !options.is_empty() {
                entry["source_compile_flags"][source.to_string_lossy().as_ref()] = json!(options);
            }
        }
        entry
    };
    let executables = |kind| {
        targets
            .iter()
            .filter(|target| target.kind == kind)
            .map(|target| entry(&target.name, &target.build))
            .collect()
    };
    let dependencies: BTreeSet<_> = project
        .libs
        .values()
        .flat_map(|library| &library.build.system)
        .chain(targets.iter().flat_map(|target| &target.build.system))
        .collect();
    let modules = std::env::var("LOADEDMODULES").unwrap_or_default();
    let environment: BTreeMap<_, _> = toolchain::ENVIRONMENT_VARIABLES
        .iter()
        .chain(std::iter::once(&toolchain::ENV_FILE_ID))
        .filter_map(|&name| {
            std::env::var_os(name).map(|value| (name, value.to_string_lossy().into_owned()))
        })
        .collect();
    let mut report = json!({
        "schema_version": SCHEMA_VERSION,
        "project_root": project.root.to_string_lossy(),
        "easypp_version": env!("CARGO_PKG_VERSION"),
        "profile": opts.profile(),
        "linkage": if opts.shared { "shared" } else { "static" },
        "sanitizers": opts.sanitizers(),
        "target": opts.cross.as_ref().map_or_else(|| format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS), |target| target.triple.clone()),
        "sysroot": opts.cross.as_ref().and_then(|target| target.sysroot.as_deref()).map(Path::to_string_lossy),
        "compilers": {
            "c": compiler(toolchain::driver(opts, Lang::C).command()),
            "cpp": compiler(toolchain::driver(opts, Lang::Cpp).command()),
            "cuda": project.cuda.as_ref().map(|cuda| compiler(Command::new(&cuda.nvcc))),
        },
        "cuda_architecture": project.cuda.as_ref().and_then(|cuda| cuda.architecture()),
        "toolchain_flags": opts.cross.is_none().then(|| json!({
            "c": toolchain::compile_flags(Lang::C).collect::<Vec<_>>(),
            "cpp": toolchain::compile_flags(Lang::Cpp).collect::<Vec<_>>(),
            "link": toolchain::link_flags(),
        })),
        "toolchain_environment": environment,
        "loaded_modules": modules.split(':').filter(|module| !module.is_empty()).collect::<Vec<_>>(),
    });
    if let Some(name) = &opts.environment {
        report["environment"] = json!(name);
    }
    let responses = project.response_files(opts, targets.iter().copied());
    if !responses.is_empty() {
        report["response_files"] = json!(responses.into_iter().collect::<Vec<_>>());
    }
    let sources = dependency::sources::records(&project.root)?;
    if !sources.is_empty() {
        report["source_dependencies"] = json!(sources);
    }
    let paths = toolchain::resolved_search_paths();
    if !paths.is_empty() {
        report["toolchain_search_paths"] = serde_json::to_value(paths)
            .map_err(|error| format!("cannot record toolchain search paths: {error}"))?;
    }
    if let Some(cluster) = toolchain::cluster::current() {
        report["hpc"] = json!(cluster);
    }
    report["libraries"] = project
        .libs
        .values()
        .map(|lib| entry(&lib.name, &lib.build))
        .collect();
    report["dependencies"] = dependencies
        .into_iter()
        .map(|dep| dependency(dep, opts))
        .collect();
    if !project.gettext.is_empty() {
        report["gettext"] = json!({
            "msgfmt": process::program_identity("msgfmt"),
            "catalogs": project.gettext.iter().map(|catalog| catalog.source()).collect::<Vec<_>>(),
        });
    }
    if matches!(
        kind,
        TargetKind::Programs | TargetKind::TestBuild { binaries: true }
    ) || !kind.checks().is_empty()
    {
        report["programs"] = executables(Kind::Bin);
    }
    if !matches!(kind, TargetKind::Programs) {
        let inputs = kind.test_inputs(&project.root)?;
        report["tests"] = executables(Kind::Test);
        report["test_files"] = inputs.files;
        if !inputs.invocation.is_null() {
            report["test_invocation"] = inputs.invocation;
        }
    }
    Ok(report)
}

// Do not run a site wrapper or import Python settings to verify a frozen run.
fn reframe_inputs() -> Result<Value, String> {
    let runner = process::find_in_path("reframe").ok_or("reframe is missing from PATH")?;
    let record = |path: &Path| -> Result<Value, String> {
        let hash = generated::digest(path)
            .map_err(|e| format!("cannot hash ReFrame input {}: {e}", path.display()))?;
        let path = path.to_str().ok_or("ReFrame input paths must be UTF-8")?;
        Ok(json!({"path": path, "sha256": hash}))
    };
    let mut environment = BTreeMap::new();
    for key in [
        "RFM_SYSTEM",
        "RFM_CONFIG_PATH",
        "RFM_CONFIG_FILES",
        "RFM_CONFIG_FILE",
        "RFM_USER_MODULES",
        "RFM_UNLOAD_MODULES",
        "RFM_PURGE_ENVIRONMENT",
        "RFM_TRAP_JOB_ERRORS",
        "PYTHONPATH",
        "PYTHONHOME",
        "SLURM_MPI_TYPE",
        "OMP_NUM_THREADS",
        "OMP_PROC_BIND",
        "OMP_PLACES",
    ] {
        if let Some(value) = std::env::var_os(key) {
            environment.insert(
                key,
                value
                    .into_string()
                    .map_err(|_| format!("{key} must be UTF-8"))?,
            );
        }
    }
    // ReFrame looks for settings.py before settings.json in each search
    // directory. An empty entry in the file list resets earlier settings.
    let mut files = Vec::new();
    if let Some(dirs) = environment.get("RFM_CONFIG_PATH") {
        for dir in dirs.split(':').filter(|d| !d.is_empty()) {
            for name in ["settings.py", "settings.json"] {
                let path = Path::new(dir).join(name);
                if path
                    .try_exists()
                    .map_err(|e| format!("cannot check {}: {e}", path.display()))?
                {
                    files.push(path);
                    break;
                }
            }
        }
    }
    if let Some(list) = environment
        .get("RFM_CONFIG_FILES")
        .or_else(|| environment.get("RFM_CONFIG_FILE"))
    {
        for file in list.split(':') {
            match file {
                "" => files.clear(),
                "<builtin>" => (),
                _ => files.push(PathBuf::from(file)),
            }
        }
    }
    let config = files
        .iter()
        .map(|p| record(p))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({"runner": record(&runner)?, "environment": environment, "config": config}))
}

fn test_files(root: &Path, checks: &[PathBuf]) -> Result<BTreeMap<String, String>, String> {
    let mut files = BTreeMap::new();
    let dir = root.join(layout::TESTS_DIR);
    let portable = (checks.is_empty() || dir.exists()).then(|| layout::walk_checked(&dir));
    // Checks can import helpers dynamically. Include Python files outside
    // easypp/reframe without executing the checks to discover their imports.
    let helpers = (!checks.is_empty()).then(|| {
        let selected = root.join("easypp/reframe");
        layout::walk_checked(&root.join("easypp")).filter(move |entry| match entry {
            Ok(path) => {
                !path.starts_with(&selected) && path.extension().is_some_and(|ext| ext == "py")
            }
            Err(_) => true,
        })
    });
    for path in portable
        .into_iter()
        .flatten()
        .chain(checks.iter().cloned().map(Ok))
        .chain(helpers.into_iter().flatten())
    {
        let path = path.map_err(|error| format!("cannot enumerate test files: {error}"))?;
        let relative = path.strip_prefix(root).map_err(|error| error.to_string())?;
        let name = relative
            .to_str()
            .ok_or_else(|| format!("test file {} has a non-UTF-8 path", relative.display()))?;
        let digest = generated::digest(&path)
            .map_err(|error| format!("cannot hash test file {}: {error}", relative.display()))?;
        files.insert(name.to_owned(), digest);
    }
    Ok(files)
}

fn compiler(mut command: Command) -> Value {
    let program = command.get_program();
    let path = process::program_path(program);
    let mut details = json!({
        "driver": program.to_string_lossy(),
        "path": path.as_ref().map(|path| path.to_string_lossy()),
    });
    let args: Vec<_> = command
        .get_args()
        .map(|arg| arg.to_string_lossy())
        .collect();
    if !args.is_empty() {
        details["arguments"] = json!(args);
    }
    details["version"] = json!(output(command.arg("--version")));
    details
}

fn dependency(dependency: &SysDep, opts: &Options) -> Value {
    let label = dependency.label();
    match dependency {
        SysDep::Pkg(name) if !kde::is_native(name) => {
            let (version, metadata) = system::package_metadata(name, opts.cross.as_ref());
            let provider = if opts
                .cross
                .as_ref()
                .is_some_and(|target| target.mxe.is_some())
            {
                "mxe"
            } else {
                dependency::provider(name).unwrap_or("pkg-config")
            };
            json!({
                "name": name,
                "label": label,
                "provider": provider.to_ascii_lowercase(),
                "version": version,
                "metadata": metadata,
            })
        }
        SysDep::Pkg(name) => {
            json!({"name": name, "label": label, "provider": "kde-cmake", "version": null})
        }
        SysDep::Lib { name, dir } => json!({
            "name": name, "label": label, "provider": "linker",
            "search_directory": dir.as_ref().map(|dir| dir.to_string_lossy()), "version": null,
        }),
        SysDep::Boost {
            component,
            library,
            include_dir,
        } => json!({
            "name": format!("boost_{component}"), "label": label,
            "provider": if library.is_some() { "linker" } else { "compiler" },
            "include_directory": include_dir, "header_version": system::boost_header_version(include_dir),
            "version": null, "library": library,
        }),
        SysDep::OpenMp | SysDep::CudaRuntime => json!({
            "name": label, "label": label, "provider": "toolchain", "version": null,
        }),
    }
}

fn output(command: &mut Command) -> Option<String> {
    let output = command.output().ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    (output.status.success() && !text.trim().is_empty()).then(|| text.trim().to_owned())
}
