//! Compiler commands and incremental compilation of sources, modules, and header units.

use super::jobs::{Job, JobRunner, run_jobs};
use super::{SANITIZE, bmi_path, depfile_path, object_path, path_str, up_to_date};
use crate::project::Project;
use easypp_core::{
    depfile, generated, layout::LIBS_DIR, options::Options, parallel, source::Lang, toolchain,
};
use easypp_deps::grammar;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

pub const WARNINGS: [&str; 4] = ["-Wall", "-Wextra", "-pedantic", "-Werror"];

const C_STD: &str = "-std=c17";
pub const CPP_STD: &str = "-std=c++23";

pub(super) fn header_unit(
    project: &Project,
    opts: &Options,
    src: &Path,
    flags: &[String],
    header: &crate::modules::HeaderUnit,
) -> (PathBuf, Vec<String>) {
    let mut cmd = compile_flags(project, opts, src, flags);
    let mut search = cmd.clone();
    let language = if header.quoted {
        let parent = src.parent().unwrap();
        if parent.join(&header.name).is_file() {
            search.extend(["-iquote".into(), path_str(parent)]);
        }
        "c++-user-header"
    } else {
        "c++-system-header"
    };
    search.extend(["-x".into(), language.into()]);
    let input = if let Some(path) = project.modules.resolve_header(search.clone(), &header.name) {
        cmd.extend(["-x".into(), "c++-header".into(), "-fmodule-header".into()]);
        path_str(&path)
    } else {
        // Let the precompile command report the compiler's full diagnostic.
        cmd = search;
        header.name.clone()
    };
    cmd.push("--precompile".into());

    // Clang identifies header units by their underlying header. Importers
    // with the same compiler context must refer to the same PCM.
    let mut hash = DefaultHasher::new();
    (&cmd, &input).hash(&mut hash);
    let output = opts
        .dir()
        .join("obj/header-units")
        .join(format!("{:016x}.pcm", hash.finish()));
    let depfile = depfile_path(&output);
    cmd.extend([
        "-MD".into(),
        "-MF".into(),
        path_str(&depfile),
        "-MT".into(),
        path_str(&output),
        "-o".into(),
        path_str(&output),
        "--".into(),
        input,
    ]);
    (output, cmd)
}

/// A compiler replacement can invalidate every PCM, even when its source
/// files and flags did not change or the replacement's timestamp is older.
fn module_compiler_stamp(opts: &Options) -> Result<PathBuf, String> {
    let path = opts.dir().join("module-compiler");
    let identity = toolchain::host(Lang::Cpp).identity();
    generated::write_if_changed(&path, &identity)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(path)
}

fn header_job(
    header: &crate::modules::HeaderUnit,
    src: &Path,
    output: PathBuf,
    cmd: Vec<String>,
    compiler: &Path,
) -> Option<Job> {
    let depfile = depfile_path(&output);
    let fresh = fs::read_to_string(&depfile).ok().is_some_and(|text| {
        let mut inputs = depfile::paths(&text);
        inputs.push(compiler.to_path_buf());
        up_to_date(&output, &cmd, &inputs)
    });
    (!fresh).then(|| Job {
        verb: "Precompiling",
        label: format!("header unit {} for {}", header.name, src.display()),
        output,
        additional_outputs: vec![depfile],
        cmd: cmd.into_iter().map(Into::into).collect(),
        compiler: true,
        stdout: false,
        track_auxiliary: false,
    })
}

pub(super) fn compile_header_units<'a>(
    project: &Project,
    opts: &Options,
    units: impl Iterator<Item = (&'a Path, &'a [String])>,
) -> Result<(), String> {
    let mut seen = HashSet::new();
    let mut jobs = Vec::new();
    let mut compiler = None;
    for (src, flags) in units {
        for header in project.modules.headers(src) {
            if compiler.is_none() {
                compiler = Some(module_compiler_stamp(opts)?);
            }
            let (output, cmd) = header_unit(project, opts, src, flags, header);
            if seen.insert(output.clone())
                && let Some(job) = header_job(header, src, output, cmd, compiler.as_ref().unwrap())
            {
                jobs.push(job);
            }
        }
    }
    run_jobs(jobs, opts, Some(project))
}

fn source_job(
    project: &Project,
    opts: &Options,
    src: &Path,
    cflags: &[String],
    compiler: Option<&Path>,
    freshness: Option<&mut super::Freshness>,
) -> Option<Job> {
    let obj = object_path(opts, src);
    let cmd = compile_command(project, opts, src, &obj, cflags);
    let depfile = depfile_path(&obj);
    let bmi = project.modules.provides(src).then(|| bmi_path(opts, src));
    let fresh = bmi.as_ref().is_none_or(|path| path.is_file())
        && depfile_inputs(&depfile, &project.root).is_some_and(|mut inputs| {
            if let Some(plan) = project.modules.plan(src) {
                inputs.extend(compiler.map(Path::to_path_buf));
                inputs.extend(
                    plan.imports
                        .iter()
                        .map(|name| bmi_path(opts, project.modules.provider(name))),
                );
            }
            inputs.extend(
                project
                    .modules
                    .headers(src)
                    .map(|header| header_unit(project, opts, src, cflags, header).0),
            );
            if let Some(freshness) = freshness {
                freshness.up_to_date(&obj, &cmd, &inputs)
            } else {
                up_to_date(&obj, &cmd, &inputs)
            }
        });
    (!fresh).then(|| Job {
        verb: "Compiling",
        label: src.display().to_string(),
        output: obj,
        additional_outputs: std::iter::once(depfile).chain(bmi).collect(),
        cmd: cmd.into_iter().map(Into::into).collect(),
        compiler: true,
        stdout: false,
        track_auxiliary: false,
    })
}

pub(super) fn compile_units<'a>(
    project: &Project,
    opts: &Options,
    units: impl Iterator<Item = (&'a Path, &'a [String])>,
) -> Result<(), String> {
    if project.modules.is_empty() {
        let mut freshness = super::Freshness::default();
        let jobs = units
            .filter_map(|(src, flags)| {
                source_job(project, opts, src, flags, None, Some(&mut freshness))
            })
            .collect();
        return run_jobs(jobs, opts, Some(project));
    }
    let compiler = module_compiler_stamp(opts)?;
    let units: Vec<_> = units.collect();
    let unit_ids: HashMap<_, _> = units
        .iter()
        .enumerate()
        .map(|(i, &(src, _))| (src, i))
        .collect();

    enum Task<'a> {
        Compile(&'a Path, &'a [String]),
        Precompile(Job),
    }

    let mut tasks: Vec<_> = units
        .iter()
        .map(|&(src, flags)| {
            let prerequisites = project
                .modules
                .plan(src)
                .into_iter()
                .flat_map(|plan| &plan.imports)
                .filter_map(|name| unit_ids.get(project.modules.provider(name)).copied())
                .collect();
            (Task::Compile(src, flags), prerequisites)
        })
        .collect();
    let mut header_ids = HashMap::new();
    for (index, &(src, flags)) in units.iter().enumerate() {
        for header in project.modules.headers(src) {
            let (output, cmd) = header_unit(project, opts, src, flags, header);
            let id = header_ids.entry(output.clone()).or_insert_with(|| {
                header_job(header, src, output, cmd, &compiler).map(|job| {
                    let id = tasks.len();
                    tasks.push((Task::Precompile(job), Vec::new()));
                    id
                })
            });
            if let Some(id) = *id
                && !tasks[index].1.contains(&id)
            {
                tasks[index].1.push(id);
            }
        }
    }

    let runner = JobRunner::new(opts);
    let complete = parallel::for_each_ready(tasks, opts.jobs, |task| {
        // Check timestamps after the producers have finished. Any BMI they
        // rebuilt is now visible to the importer's freshness check.
        let job = match task {
            Task::Compile(src, flags) => {
                source_job(project, opts, src, flags, Some(&compiler), None)
            }
            Task::Precompile(job) => Some(job),
        };
        job.is_none_or(|job| runner.run(job))
    });
    runner.finish(Some(project), true)?;
    if !complete {
        return Err("could not schedule all compilation dependencies".into());
    }
    Ok(())
}

/// The `-I` flag every compilation gets: only `src/libs`, so a library's
/// header is always included as `"mylib/header.hpp"`. (A library's own
/// headers can also be included as `"header.hpp"`: quoted includes are looked
/// up next to the including file first.)
pub(super) fn base_includes() -> Vec<String> {
    vec![format!("-I{}", LIBS_DIR)]
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub(super) struct CompileClass {
    lang: Lang,
    third_party: bool,
    grammar: bool,
    generated_c: bool,
    wayland: bool,
    generated_binding: bool,
}

impl CompileClass {
    pub(super) fn of(src: &Path, generated_dir: &Path) -> Self {
        let lang = Lang::of(src).expect("only sources are compiled");
        let generated = src.starts_with(generated_dir);
        let grammar = generated
            && src.parent().is_some_and(|parent| {
                parent.ends_with("grammar")
                    || (parent.extension().is_some_and(|ext| ext == "bison")
                        && parent
                            .parent()
                            .is_some_and(|path| path.ends_with("grammar")))
            });
        Self {
            lang,
            third_party: src.starts_with("src/thirdparty"),
            grammar,
            generated_c: generated && lang == Lang::C,
            generated_binding: generated
                && [
                    easypp_deps::soap::OUTPUT_DIR,
                    easypp_deps::protobuf::OUTPUT_DIR,
                    easypp_deps::glib::DBUS_OUTPUT_DIR,
                ]
                .iter()
                .any(|dir| src.starts_with(generated_dir.join(dir))),
            wayland: generated
                && src
                    .parent()
                    .is_some_and(|parent| parent.ends_with("wayland-protocols")),
        }
    }
}

pub(super) fn compile_class_flags(
    project: &Project,
    opts: &Options,
    class: CompileClass,
    system_cflags: &[String],
    standard_module: bool,
) -> Vec<String> {
    let mut flags = source_class_flags(opts, class, &project.system_includes, system_cflags);
    if class.lang == Lang::Cuda {
        let cuda = project.cuda.as_ref().expect("discovered CUDA toolkit");
        flags[0] = path_str(&cuda.nvcc);
        flags.extend(cuda.architecture_flag());
    }
    if standard_module {
        flags.push("-w".into());
    }
    if class.generated_c {
        flags.push("-Wno-overlength-strings".into());
        if class.wayland {
            // wayland-scanner emits zero-length arrays for protocols with no argument types.
            flags.push("-Wno-pedantic".into());
        }
    }
    flags
}

fn compile_flags(project: &Project, opts: &Options, src: &Path, cflags: &[String]) -> Vec<String> {
    compile_class_flags(
        project,
        opts,
        CompileClass::of(src, &opts.dir().join("gen")),
        cflags,
        project.modules.is_standard_source(src),
    )
}

pub(crate) fn source_flags(
    opts: &Options,
    src: &Path,
    system_includes: &[PathBuf],
    system_cflags: &[String],
) -> Vec<String> {
    source_class_flags(
        opts,
        CompileClass::of(src, &opts.dir().join("gen")),
        system_includes,
        system_cflags,
    )
}

fn source_class_flags(
    opts: &Options,
    class: CompileClass,
    system_includes: &[PathBuf],
    system_cflags: &[String],
) -> Vec<String> {
    let lang = class.lang;
    // Third-party code is not the student's: the GNU dialect (it often relies on
    // extensions) and no warnings, so it can never break a -Werror build.
    let third_party = class.third_party;
    let std = match (lang, third_party) {
        (Lang::C, false) => C_STD,
        (Lang::Cpp, false) => CPP_STD,
        (Lang::C, true) => "-std=gnu17",
        (Lang::Cpp, true) => "-std=gnu++23",
        (Lang::Cuda, _) => "-std=c++20",
    };
    let mut cmd = toolchain::driver(opts, lang).argv();
    cmd.push(std.into());
    if let Some(target) = &opts.cross {
        cmd.extend(target.flags());
    }
    if opts.shared {
        cmd.push("-fPIC".into());
    }
    if third_party || class.generated_binding {
        cmd.push("-w".into());
    } else if lang == Lang::Cuda {
        // nvcc's generated host source uses GNU line markers.
        cmd.push(crate::cuda::HOST_WARNINGS.into());
    } else {
        cmd.extend(WARNINGS.map(String::from));
    }
    if class.grammar {
        let flags = if lang == Lang::Cpp {
            grammar::CPP_FLAGS
        } else {
            grammar::C_FLAGS
        };
        cmd.extend(flags.iter().map(|flag| (*flag).to_owned()));
    }
    if opts.release {
        cmd.extend(["-O2".into(), "-DNDEBUG".into()]);
    } else {
        cmd.extend(["-O0".into(), "-g".into()]);
    }
    if lang == Lang::Cuda {
        cmd.extend([
            "--forward-unknown-to-host-compiler".into(),
            "--relocatable-device-code=true".into(),
        ]);
    } else if opts.sanitizers() {
        cmd.extend(SANITIZE.map(String::from));
    }
    cmd.extend(base_includes());
    for dir in system_includes {
        cmd.extend(["-isystem".into(), path_str(dir)]);
    }
    cmd.extend(system_cflags.iter().cloned());
    if opts.cross.is_none() && lang != Lang::Cuda {
        cmd.extend(toolchain::compile_flags(lang).cloned());
    }
    cmd
}

pub(super) fn compile_command(
    project: &Project,
    opts: &Options,
    src: &Path,
    obj: &Path,
    cflags: &[String],
) -> Vec<String> {
    let mut cmd = compile_flags(project, opts, src, cflags);
    if project.modules.headers(src).next().is_some() {
        cmd.push("-Wno-experimental-header-units".into());
    }
    for header in project.modules.headers(src) {
        let (path, _) = header_unit(project, opts, src, cflags, header);
        cmd.push(format!("-fmodule-file={}", path.display()));
    }
    if project.modules.provides(src) {
        cmd.extend([
            "-x".into(),
            "c++-module".into(),
            format!("-fmodule-output={}", bmi_path(opts, src).display()),
        ]);
    }
    if let Some(plan) = project.modules.plan(src) {
        for name in &plan.imports {
            cmd.push(format!(
                "-fmodule-file={name}={}",
                bmi_path(opts, project.modules.provider(name)).display()
            ));
        }
    }
    cmd.extend([
        // -MD, not -MMD: -MMD leaves out headers found through -isystem, so
        // editing a src/thirdparty header would not rebuild its users.
        "-MD".into(),
        "-MP".into(),
        "-MF".into(),
        path_str(&depfile_path(obj)),
    ]);
    cmd.extend(["-c".into(), path_str(src), "-o".into(), path_str(obj)]);
    cmd
}

/// Parses a Makefile-style depfile written by `clang -MD -MP`.
fn depfile_inputs(path: &Path, root: &Path) -> Option<Vec<PathBuf>> {
    let text = fs::read_to_string(path).ok()?;
    let mut paths = depfile::paths(&text);
    // Skip the compiler's absolute system header paths on ordinary builds.
    paths.retain(|path| path.is_relative() || path.starts_with(root));
    Some(paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
    fn keeps_relative_and_absolute_project_headers() {
        let dir = tempfile::tempdir().unwrap();
        let dep = dir.path().join("a.d");
        let project_header = dir.path().join("src/settings.hpp");
        fs::write(
            &dep,
            format!(
                "obj/a.o: src/a.cpp {} /usr/include/cstdio\n",
                project_header.display()
            ),
        )
        .unwrap();
        let inputs = depfile_inputs(&dep, dir.path()).unwrap();
        assert_eq!(inputs, [PathBuf::from("src/a.cpp"), project_header]);
    }
}
