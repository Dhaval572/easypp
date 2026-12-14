//! A record of a successful user-space build for comparing build environments.

use easypp_build::{
    cuda,
    project::{Kind, Project, Target},
};
use easypp_core::{
    cross, generated, layout, options::Options, process, source::Lang, toolchain, ui,
};
use easypp_deps::{
    dependency, kde,
    system::{self, SysDep},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

const SCHEMA_VERSION: u64 = 1;

#[derive(Clone, Copy)]
pub enum TargetKind<'a> {
    Programs,
    TestBuild { binaries: bool },
    Tests { args: &'a [String], timeout: u64 },
}

impl TargetKind<'_> {
    fn filename(self) -> &'static str {
        match self {
            Self::Programs | Self::TestBuild { .. } => "build-report.json",
            Self::Tests { .. } => "test-build-report.json",
        }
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
) -> Result<(), String> {
    if let Some(cuda) = &project.cuda
        && cuda.architecture().is_none()
        && cuda::contains_sources(
            project
                .libs
                .values()
                .flat_map(|lib| &lib.sources)
                .chain(targets.iter().flat_map(|target| &target.sources)),
        )
    {
        return Err("frozen build: select the recorded CUDA architecture with `easypp cuda-arch` before building".into());
    }
    if matches!(kind, TargetKind::TestBuild { .. })
        && let Some(fields) = expected.as_object_mut()
    {
        fields.remove("test_invocation");
    }
    let root = project.root.to_string_lossy();
    let expected = comparable(expected, &root);
    let actual = comparable(snapshot(project, opts, targets, kind)?, &root);
    if let Some(detail) = difference(&expected, &actual, "") {
        return Err(format!("frozen build: {detail}"));
    }
    Ok(())
}

fn comparable(mut report: Value, fallback_root: &str) -> Value {
    let root = report
        .as_object_mut()
        .and_then(|fields| fields.remove("project_root"));
    let root = root
        .as_ref()
        .and_then(Value::as_str)
        .unwrap_or(fallback_root);
    if Path::new(root).is_absolute() && root != "/" {
        normalize_checkout(&mut report, root, &format!("{root}/"));
    }
    report
}

fn normalize_checkout(value: &mut Value, root: &str, prefix: &str) {
    match value {
        Value::Array(values) => {
            for value in values {
                normalize_checkout(value, root, prefix);
            }
        }
        Value::Object(fields) => {
            for value in fields.values_mut() {
                normalize_checkout(value, root, prefix);
            }
        }
        Value::String(value) => {
            *value = if value == root {
                "<checkout>".to_owned()
            } else {
                value.replace(prefix, "<checkout>/")
            };
        }
        _ => {}
    }
}

fn difference(expected: &Value, actual: &Value, field: &str) -> Option<String> {
    match (expected, actual) {
        (Value::Object(expected), Value::Object(actual)) => {
            for name in actual.keys() {
                let path = if field.is_empty() {
                    name.clone()
                } else {
                    format!("{field}.{name}")
                };
                let Some(value) = expected.get(name) else {
                    return Some(format!("report is missing {path}"));
                };
                if let Some(detail) = difference(value, &actual[name], &path) {
                    return Some(detail);
                }
            }
            expected
                .keys()
                .find(|name| !actual.contains_key(*name))
                .map(|name| format!("unexpected report field {name}"))
        }
        (Value::Array(expected), Value::Array(actual)) => {
            if expected.len() != actual.len() {
                return Some(format!(
                    "{field} has {} entries, expected {}",
                    actual.len(),
                    expected.len()
                ));
            }
            expected
                .iter()
                .zip(actual)
                .enumerate()
                .find_map(|(i, (expected, actual))| {
                    difference(expected, actual, &format!("{field}[{i}]"))
                })
        }
        _ if expected != actual => Some(format!(
            "{field} differs (expected {expected}, found {actual})"
        )),
        _ => None,
    }
}

pub fn write(
    project: &Project,
    opts: &Options,
    targets: &[&Target],
    kind: TargetKind<'_>,
) -> Result<(), String> {
    let report = snapshot(project, opts, targets, kind)?;
    let path = opts.dir().join(kind.filename());
    let error = |error| format!("cannot write {}: {error}", path.display());
    let mut content = serde_json::to_string_pretty(&report).map_err(|error| error.to_string())?;
    content.push('\n');
    fs::create_dir_all(opts.dir()).map_err(error)?;
    generated::publish(&path, &content, true).map_err(error)?;
    ui::status("Wrote", &path.display().to_string());
    Ok(())
}

fn snapshot(
    project: &Project,
    opts: &Options,
    targets: &[&Target],
    kind: TargetKind<'_>,
) -> Result<Value, String> {
    let labels =
        |dependencies: &[SysDep]| dependencies.iter().map(SysDep::label).collect::<Vec<_>>();
    let add_source_options = |mut entry: Value, sources: &[PathBuf]| {
        let flags: BTreeMap<_, _> = sources
            .iter()
            .filter_map(|path| {
                let options: Vec<_> = project.compile_options(path).collect();
                (!options.is_empty()).then(|| (path.to_string_lossy(), options))
            })
            .collect();
        if !flags.is_empty() {
            entry["source_compile_flags"] = json!(flags);
        }
        entry
    };
    let libraries: Vec<_> = project
        .libs
        .values()
        .map(|library| {
            add_source_options(
                json!({
                    "name": library.name,
                    "project_libraries": library.closure,
                    "dependencies": library.system.iter().map(SysDep::label).collect::<Vec<_>>(),
                    "compile_flags": library.cflags,
                    "link_flags": library.link_flags,
                }),
                &library.sources,
            )
        })
        .collect();
    let executables = |target_kind| {
        targets
            .iter()
            .filter(|target| target.kind == target_kind)
            .map(|target| {
                add_source_options(
                    json!({
                        "name": target.name,
                        "project_libraries": target.libs,
                        "dependencies": labels(&target.system),
                        "compile_flags": target.cflags,
                        "link_flags": target.link_flags,
                    }),
                    &target.sources,
                )
            })
            .collect::<Vec<_>>()
    };
    let dependencies: BTreeSet<_> = project
        .libs
        .values()
        .flat_map(|library| &library.system)
        .chain(targets.iter().flat_map(|target| &target.system))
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
        "target": opts.cross.as_ref().map_or_else(|| format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS), |_| cross::TRIPLE.to_owned()),
        "sysroot": opts.cross.as_ref().map(|target| target.sysroot.to_string_lossy()),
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
        "dependencies": dependencies.into_iter().map(|dep| dependency(dep, opts)).collect::<Vec<_>>(),
        "libraries": libraries,
    });
    if !project.gettext.is_empty() {
        report["gettext"] = json!({
            "msgfmt": process::program_identity("msgfmt"),
            "catalogs": project.gettext.iter().map(|catalog| catalog.source()).collect::<Vec<_>>(),
        });
    }
    if matches!(
        kind,
        TargetKind::Programs | TargetKind::TestBuild { binaries: true }
    ) {
        report["programs"] = json!(executables(Kind::Bin));
    }
    if !matches!(kind, TargetKind::Programs) {
        report["tests"] = json!(executables(Kind::Test));
        report["test_files"] = json!(test_files(&project.root)?);
    }
    if let TargetKind::Tests { args, timeout } = kind {
        report["test_invocation"] = json!({
            "arguments": args,
            "timeout_seconds": timeout,
        });
    }
    Ok(report)
}

fn test_files(root: &Path) -> Result<BTreeMap<String, String>, String> {
    let mut files = BTreeMap::new();
    for path in layout::walk(&root.join(layout::TESTS_DIR)) {
        let relative = path.strip_prefix(root).map_err(|error| error.to_string())?;
        let name = relative
            .to_str()
            .ok_or_else(|| format!("test file {} has a non-UTF-8 path", relative.display()))?;
        let digest = hash_test_file(&path)
            .map_err(|error| format!("cannot hash test file {}: {error}", relative.display()))?;
        files.insert(name.to_owned(), digest);
    }
    Ok(files)
}

fn hash_test_file(path: &Path) -> io::Result<String> {
    let mut file = generated::open_regular(path)?;
    let mut hasher = Sha256::new();
    io::copy(&mut file, &mut hasher)?;
    Ok(format!("{:x}", hasher.finalize()))
}

fn compiler(mut command: Command) -> Value {
    let program = Path::new(command.get_program());
    let path = if program.components().count() > 1 {
        fs::canonicalize(program).ok()
    } else {
        program.to_str().and_then(process::find_in_path)
    };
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
            json!({
                "name": name,
                "label": label,
                "provider": dependency::provider(name).unwrap_or("pkg-config").to_ascii_lowercase(),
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
