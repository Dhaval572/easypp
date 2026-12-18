mod cli;
mod doctor;
mod invocation_env;
mod project_templates;
mod runtime;
mod template_catalog;
mod testrun;
mod tools;
mod watch;

use clap::{CommandFactory, Parser};
use cli::{Actions, BuildArgs, Cli, DependencyAction, ProgramArgs, TestArgs};
use easypp_build::report::{self, TargetKind};
use easypp_build::{
    builder,
    project::{self, Generation, Project, Target},
};
use easypp_core::{
    cross,
    layout::{self, BIN_DIR, ExecutableSelection, LIBS_DIR, TESTS_DIR},
    options::Options,
    process, project_config, source, toolchain, ui,
};
use easypp_deps::{
    dependency::{self, sources},
    qt,
    system::SysDep,
};
#[cfg(target_os = "linux")]
use easypp_experiments as experiment;
#[cfg(target_os = "linux")]
use easypp_hpc::{self as hpc, slurm};
#[cfg(target_os = "linux")]
use easypp_packaging::install;
use easypp_platforms::{firmware, kernel};
use std::path::Path;
use std::process::{Command, ExitCode};
use std::time::Duration;

fn interrupt_handler(operation: &str) -> Result<impl Fn() -> bool, String> {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let interrupted = Arc::new(AtomicBool::new(false));
    let signal = Arc::clone(&interrupted);
    ctrlc::set_handler(move || signal.store(true, Ordering::Relaxed))
        .map_err(|e| format!("cannot handle {operation} interruption: {e}"))?;
    Ok(move || interrupted.load(Ordering::Relaxed))
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(e) => {
            ui::error(&e);
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<ExitCode, String> {
    if ["SUDO_UID", "SUDO_USER", "SUDO_COMMAND"]
        .into_iter()
        .any(|name| std::env::var_os(name).is_some())
    {
        return Err("easypp does not run through sudo. Run it directly as your normal user or inside your build sandbox.".into());
    }
    let mut args = std::env::args_os();
    let executable = args.next().expect("the program has an argv[0]");
    let mut args = args.peekable();
    #[cfg(target_os = "linux")]
    if args.next_if_eq(experiment::WORKER).is_some() {
        return experiment::worker(args.collect()).map_err(|e| e.to_string());
    }
    let reapplied = args.next_if_eq(invocation_env::REEXEC_ARGUMENT).is_some();
    let Cli {
        command,
        search,
        new_template,
        build,
        env,
        watch,
    } = Cli::parse_from(std::iter::once(executable).chain(args));
    if search || new_template.is_some() {
        if command.is_some() || watch {
            return Err("--search and --new are standalone commands".into());
        }
        if let Some(template) = new_template {
            let name = template_catalog::create(&template)?;
            ui::status("Created", &format!("project '{name}'"));
            eprintln!("\n    cd {name} && easypp run\n");
        } else {
            for name in template_catalog::search()? {
                println!("{name}");
            }
        }
        return Ok(ExitCode::SUCCESS);
    }
    if watch && command.is_some() {
        return Err(
            "--watch is an alias for the watch command and cannot be combined with another command"
                .into(),
        );
    }
    let action = match command {
        Some(command) => command,
        None if watch => Actions::Watch,
        None => {
            Cli::command().print_help().map_err(|e| e.to_string())?;
            return Ok(ExitCode::SUCCESS);
        }
    };
    #[cfg(target_os = "linux")]
    match action {
        Actions::Clean {
            unused: true,
            dry_run,
        } => return experiment::clean(dry_run),
        Actions::Submit {
            backend,
            array,
            program,
        } => {
            let id = experiment::submit(build.submission(backend, array, program, env)?)?;
            println!("{id}");
            return Ok(ExitCode::SUCCESS);
        }
        Actions::Archive {
            job,
            submission,
            output,
            remove,
        } => {
            let path = experiment::archive(&job, submission.as_deref(), output, remove)
                .map_err(|e| format!("cannot archive experiment: {e}"))?;
            println!("{}", path.display());
            return Ok(ExitCode::SUCCESS);
        }
        Actions::Restore { archive } => {
            let path = experiment::restore(&archive)
                .map_err(|e| format!("cannot restore experiment: {e}"))?;
            println!("{}", path.display());
            return Ok(ExitCode::SUCCESS);
        }
        Actions::Status {
            storage: true,
            json,
            ..
        } => return experiment::usage(json),
        Actions::Status {
            job, json, builds, ..
        } => return experiment::status(job.as_deref(), json, builds),
        Actions::Logs { job, submission } => {
            return experiment::logs(job.as_deref(), submission.as_deref());
        }
        Actions::Cancel { job } => return experiment::cancel(&job),
        _ => {}
    }
    if !reapplied {
        invocation_env::apply(env.as_deref())?;
    }
    let mut results = match &action {
        Actions::Test(args) => args
            .results
            .as_deref()
            .map(testrun::ResultFile::new)
            .transpose()?,
        _ => None,
    };
    let outcome = run_action(action, build, &mut results);
    if let Err(error) = &outcome
        && let Some(file) = results
        && let Err(write_error) = file.write_error(error)
    {
        return Err(format!("{error}\n{write_error}"));
    }
    outcome
}

fn run_action(
    action: Actions,
    build: BuildArgs,
    results: &mut Option<testrun::ResultFile>,
) -> Result<ExitCode, String> {
    #[cfg(not(target_os = "linux"))]
    if matches!(action, Actions::Uninstall { .. }) {
        return Err("this command currently requires Linux".into());
    }
    #[cfg(target_os = "linux")]
    if let Actions::Uninstall { prefix } = &action {
        if build.target.is_some() {
            return Err("use your packaging tool to remove staged cross-target files".into());
        }
        let destination = install::Destination::resolve(prefix.as_deref())?;
        let current = std::env::current_dir().map_err(|e| e.to_string())?;
        let root = layout::find_root(&current).unwrap_or(current);
        let lock = layout::lock(&root)?;
        install::uninstall(
            &root,
            &destination,
            &lock,
            interrupt_handler("installation")?,
        )?;
        return Ok(ExitCode::SUCCESS);
    }
    if let Actions::Test(args) = &action
        && args.list
    {
        let current = std::env::current_dir().map_err(|error| error.to_string())?;
        let root = layout::find_root(&current)?;
        let mut names = project::test_names(&root, &Options::try_from(build)?)?;
        names.retain(|name| args.matches(name));
        if names.is_empty() {
            eprintln!("{}", args.no_matches());
        }
        for name in names {
            println!("{name}");
        }
        return Ok(ExitCode::SUCCESS);
    }
    let mut opts = Options::try_from(build)?;
    opts.explain = matches!(action, Actions::Build { explain: true, .. });
    toolchain::validate_flags(&opts)?;
    #[cfg(not(target_os = "linux"))]
    if opts.cross.is_some()
        || opts.board.is_some()
        || matches!(
            action,
            Actions::HpcProbe { .. }
                | Actions::KernelTest { .. }
                | Actions::Install { .. }
                | Actions::CudaArch { .. }
        )
    {
        return Err("this command or target currently requires Linux".into());
    }
    #[cfg(not(target_os = "linux"))]
    if opts.shared {
        return Err("--linkage shared currently requires Linux".into());
    }
    #[cfg(target_os = "linux")]
    if let Actions::HpcProbe {
        link,
        headers,
        diagnose,
    } = &action
    {
        let available = hpc::probe_headers(headers, *link, diagnose.as_deref(), opts.cache)?;
        println!(
            "{}",
            serde_json::to_string(&available).map_err(|error| error.to_string())?
        );
        return Ok(ExitCode::SUCCESS);
    }
    if opts.board.is_some()
        && !matches!(
            action,
            Actions::Build { .. } | Actions::Run { .. } | Actions::Doctor { .. }
        )
    {
        return Err("--board selects firmware for easypp build, run, or doctor".into());
    }
    #[cfg(target_os = "linux")]
    let destination = if let Actions::Install { prefix, .. } = &action {
        let destination = install::Destination::resolve(prefix.as_deref())?;
        if opts.cross.is_some() && !matches!(destination, install::Destination::Staged { .. }) {
            return Err("set DESTDIR to an absolute staging directory to install cross-target programs and libraries".into());
        }
        Some(destination)
    } else {
        None
    };
    match &action {
        Actions::New { name } => {
            project_templates::new_project(Path::new(name))?;
            ui::status("Created", &format!("project '{name}'"));
            eprintln!("\n    cd {name} && easypp run\n");
            return Ok(ExitCode::SUCCESS);
        }
        Actions::Init => {
            let _lock = layout::lock(Path::new("."))?;
            project_templates::init(Path::new("."))?;
            ui::status("Created", "project layout in the current folder");
            return Ok(ExitCode::SUCCESS);
        }
        _ => {}
    }

    // Everything below works from the project root, with paths relative to it.
    let invoked_from = std::env::current_dir().map_err(|e| e.to_string())?;
    easypp_deps::system::validate_header_providers()?;
    if let Actions::Doctor { explain } = action {
        let ok = match &opts.board {
            Some(board) => doctor::board(&invoked_from, board)?,
            None => doctor::run(&invoked_from, &opts, explain)?,
        };
        return Ok(command_status(ok));
    }
    let root = layout::find_root(&invoked_from)?;
    let selected_build = matches!(
        action,
        Actions::Build { libs, binaries, test, .. } if libs || binaries || test
    );
    let full_build = matches!(action, Actions::Build { .. }) && !selected_build;
    if selected_build && opts.board.is_some() {
        return Err("--board cannot be combined with --libs, --binaries, or --test".into());
    }
    let debug = matches!(action, Actions::Debug(_));
    let executables = match action {
        Actions::Build { binaries, test, .. } if selected_build => ExecutableSelection {
            binaries,
            tests: test,
            name: None,
        },
        Actions::Test(_) => ExecutableSelection {
            binaries: false,
            tests: true,
            name: None,
        },
        Actions::Run {
            program: ref args, ..
        }
        | Actions::Debug(ref args) => {
            let test = if debug && let Some(name) = &args.name {
                let config = project_config::read(&root)?;
                !source::target_files(&root.join(BIN_DIR), Some(name))
                    .iter()
                    .any(|entry| {
                        let relative = entry.strip_prefix(&root).unwrap_or(entry);
                        !project_config::excluded(&config.exclude, relative)
                            && (source::Lang::of(entry).is_some()
                                || easypp_deps::grammar::Generator::from_path(entry).is_some())
                    })
            } else {
                false
            };
            ExecutableSelection {
                binaries: !test,
                tests: test,
                name: args.name.clone(),
            }
        }
        _ => ExecutableSelection::ALL,
    };
    let environment = match &action {
        Actions::Build { environment, .. } => Some(environment),
        Actions::Test(args) => Some(&args.environment),
        _ => None,
    };
    let write_report = environment.is_some_and(|args| args.report);
    if matches!(action, Actions::Build { .. })
        && write_report
        && (opts.board.is_some() || !has_userspace(&root))
    {
        return Err(
            "--report requires a user-space project with src/bin, src/libs, or src/tests".into(),
        );
    }
    let expected = if let Some(path) = environment.and_then(|args| args.frozen.as_deref()) {
        let report = report::read(path)?;
        if full_build
            && (opts.board.is_some()
                || root.join(firmware::SOURCE_DIR).is_dir()
                || root.join(kernel::SOURCE_DIR).is_dir())
        {
            return Err("--frozen currently supports user-space projects only".into());
        }
        if project::has_generator(&root)? {
            return Err(format!(
                "--frozen cannot verify projects that use {}",
                project::GENERATOR_SCRIPT
            ));
        }
        Some(report)
    } else {
        None
    };
    #[cfg(target_os = "linux")]
    if opts.cross.is_none()
        && opts.board.is_none()
        && root.join(BIN_DIR).is_dir()
        && let Actions::Run {
            program: args,
            backend,
        } = &action
    {
        if let Some(plan) = slurm::prepared(&root)? {
            return launch_program(&root, &plan.executable, plan.qml, None, args, &invoked_from);
        }
        if *backend != Some(cli::Backend::Local)
            && let Some(status) = slurm::run(&root, backend.is_some())?
        {
            return Ok(process::exit_code(status));
        }
    }
    let firmware = cfg!(target_os = "linux")
        && opts.cross.is_none()
        && (opts.board.is_some() || root.join(firmware::SOURCE_DIR).is_dir())
        && (full_build
            || (matches!(action, Actions::Run { .. })
                && (opts.board.is_some() || !root.join(BIN_DIR).is_dir())));
    if firmware
        && let Actions::Run { program: args, .. } = &action
        && (args.name.is_some() || !args.args.is_empty())
    {
        return Err("firmware has no command-line arguments; select it with --board".into());
    }
    let kernel = matches!(action, Actions::KernelTest { .. })
        || (full_build && opts.board.is_none() && root.join(kernel::SOURCE_DIR).is_dir());
    let userspace = match &action {
        Actions::KernelTest { program, .. } => program.as_ref().map(|name| ExecutableSelection {
            binaries: true,
            tests: false,
            name: Some(name.clone()),
        }),
        _ if firmware && (opts.board.is_some() || !full_build) => None,
        // A firmware-only project can share src/libs without a host toolchain.
        _ if firmware
            && !write_report
            && !kernel
            && !root.join(BIN_DIR).is_dir()
            && !root.join(TESTS_DIR).is_dir() =>
        {
            None
        }
        _ if kernel && !has_userspace(&root) => None,
        _ => Some(executables),
    };
    let selection = project::BuildSelection {
        userspace,
        firmware,
        kernel,
    };

    let builds_project = matches!(
        action,
        Actions::Build { .. }
            | Actions::Run { .. }
            | Actions::Test(_)
            | Actions::Debug(_)
            | Actions::Install { .. }
    );
    let prepare_host = builds_project && expected.is_none() && opts.cross.is_none();
    // Reports and frozen builds need fresh detection, including HPC probes.
    if write_report || expected.is_some() {
        opts.cache = false;
    }
    // Lmod discovery must see vendored headers before looking for providers.
    if (builds_project
        || matches!(
            action,
            Actions::Info | Actions::ExportCmake { .. } | Actions::Lint
        ))
        && selection.userspace.is_some()
    {
        let sources = project_config::Sources::new(&root)?;
        if !sources.is_empty() {
            opts.lock_project(&root)?;
            let mode =
                sources::Mode::for_build(builds_project && opts.provision && expected.is_none());
            #[cfg(target_os = "linux")]
            let mode = if slurm::experiment_bundle(&root).is_some() {
                sources::Mode::Snapshot
            } else {
                mode
            };
            sources::prepare(&root, sources, mode)?;
        }
    }
    #[cfg(target_os = "linux")]
    if prepare_host
        && !matches!(action, Actions::Install { .. })
        && let Some(executables) = &selection.userspace
    {
        hpc::resolve(&root, executables, &opts)?;
    }
    std::env::set_current_dir(&root).map_err(|e| e.to_string())?;

    if opts.cross.is_some() {
        match action {
            Actions::Debug(_) => return Err("Cross-target debugging needs QEMU's remote debugger. Use easypp run or test with this target.".into()),
            Actions::ExportCmake { .. } => return Err("CMake export for cross targets requires a target toolchain file. Build this target with easypp.".into()),
            Actions::CudaArch { .. } | Actions::Deps { .. } => return Err("This command is unavailable for cross targets.".into()),
            _ => {}
        }
    }

    // A previous writer may publish the first Conan manifest or replace
    // profile metadata while we wait. Select the manager under the lock.
    if opts.project_lock().is_none() {
        opts.lock_project(&root)?;
    }
    let add_package = matches!(
        action,
        Actions::Deps {
            action: DependencyAction::Add { .. }
        }
    );
    dependency::configure(&root, &opts, add_package)?;
    if matches!(action, Actions::Watch) {
        opts.release_project();
        watch::run(&root, &mut opts);
    }
    // A concurrent local task may have published the launch plan while
    // we waited. Recheck before installing dependencies or running hooks.
    #[cfg(target_os = "linux")]
    if let Actions::Run { program: args, .. } = &action
        && slurm::experiment_bundle(&root).is_some()
        && let Some(plan) = slurm::prepared(&root)?
    {
        opts.release_project();
        return launch_program(&root, &plan.executable, plan.qml, None, args, &invoked_from);
    }
    match action {
        Actions::Deps { action } => {
            let (references, args) = match action {
                DependencyAction::Add {
                    references,
                    install,
                } => (references, install.into_flags()),
                DependencyAction::Install(install) => (Vec::new(), install.into_flags()),
            };
            dependency::install(&root, &opts, &references, &args)?;
            return Ok(ExitCode::SUCCESS);
        }
        Actions::Clean { .. } => {
            builder::clean(&opts)?;
            return Ok(ExitCode::SUCCESS);
        }
        Actions::Fmt { check } => {
            return Ok(command_status(tools::format(&root, &opts, check)?));
        }
        _ => {}
    }

    #[cfg(not(target_os = "linux"))]
    if full_build
        && [firmware::SOURCE_DIR, kernel::SOURCE_DIR]
            .iter()
            .any(|dir| Path::new(dir).is_dir())
    {
        return Err("kernel modules and firmware currently require Linux".into());
    }
    #[cfg(target_os = "linux")]
    if let Some(destination) = &destination {
        destination.recover_pending(opts.project_lock())?;
    }
    if prepare_host && selection.userspace.is_some() {
        dependency::ensure_installed(&root, &opts)?;
    }
    let generation = match action {
        _ if builds_project || matches!(action, Actions::Lint | Actions::KernelTest { .. }) => {
            Generation::Build
        }
        Actions::ExportCmake { .. } => Generation::Export,
        _ => Generation::Skip,
    };
    let project =
        project::load_selected(&root, &opts, &selection, generation).map_err(|error| {
            if expected.is_some() {
                format!("frozen build: {error}")
            } else {
                error
            }
        })?;
    match action {
        Actions::Build {
            libs,
            binaries,
            test,
            ..
        } => {
            #[cfg(target_os = "linux")]
            if selection.firmware {
                firmware::build(&project, &opts)?;
            }
            #[cfg(target_os = "linux")]
            if selection.kernel {
                kernel::build(&project, &opts)?;
            }
            if selection.userspace.is_none() {
                return Ok(ExitCode::SUCCESS);
            }
            if libs && project.libs.is_empty() {
                return Err("no project libraries found".into());
            }
            if binaries && project.bins.is_empty() {
                return Err("no program executables found".into());
            }
            if test && project.tests.is_empty() {
                return Err("no tests found".into());
            }
            // A full project also discovers tests, but only --test builds them.
            let targets: Vec<_> = project
                .targets()
                .filter(|target| test || target.kind == project::Kind::Bin)
                .collect();
            let kind = if test {
                TargetKind::TestBuild { binaries }
            } else {
                TargetKind::Programs
            };
            build_with_report(&project, &opts, &targets, kind, write_report, expected)?;
            Ok(ExitCode::SUCCESS)
        }
        #[cfg(target_os = "linux")]
        Actions::KernelTest { timeout, program } => {
            kernel::test(
                &project,
                &opts,
                Duration::from_secs(timeout),
                program.as_deref(),
            )?;
            Ok(ExitCode::SUCCESS)
        }
        #[cfg(target_os = "linux")]
        Actions::Run { .. } if selection.firmware => firmware::run(&project, &mut opts),
        Actions::Run { program: args, .. } | Actions::Debug(args) => {
            run_bin(&project, &mut opts, &args, &invoked_from, debug)
        }
        #[cfg(target_os = "linux")]
        Actions::Install { overwrite, .. } => {
            let programs: Vec<_> = project.bins.iter().collect();
            let built = build_project(&project, &opts, &programs, builder::Libraries::All)?;
            install::run(
                &built,
                destination.as_ref().unwrap(),
                overwrite,
                interrupt_handler("installation")?,
            )?;
            Ok(ExitCode::SUCCESS)
        }
        Actions::ExportCmake { force } => {
            let count = easypp_packaging::export_cmake(&project, force, opts.shared)?;
            ui::status(
                "Wrote",
                &format!(
                    "{count} CMake build {}",
                    if count == 1 { "file" } else { "files" }
                ),
            );
            eprintln!(
                "\n    cmake -S . -B build-cmake -G Ninja && cmake --build build-cmake && ctest --test-dir build-cmake\n"
            );
            Ok(ExitCode::SUCCESS)
        }
        Actions::Lint => Ok(command_status(tools::lint(&project, &opts)?)),
        Actions::Test(args) => run_tests(&project, &mut opts, &args, expected, results),
        Actions::CudaArch { architecture } => {
            let cuda = project
                .cuda
                .as_ref()
                .filter(|_| project.has_cuda_sources())
                .ok_or("this project has no .cu sources to configure")?;
            cuda.reconfigure(architecture.as_deref())?;
            Ok(ExitCode::SUCCESS)
        }
        Actions::Info => {
            print_info(&project, &opts);
            Ok(ExitCode::SUCCESS)
        }
        _ => unreachable!(),
    }
}

fn has_userspace(root: &Path) -> bool {
    [BIN_DIR, LIBS_DIR, TESTS_DIR]
        .iter()
        .any(|dir| root.join(dir).is_dir())
}

fn build_project<'a>(
    project: &'a Project,
    opts: &'a Options,
    targets: &[&Target],
    libraries: builder::Libraries,
) -> Result<builder::BuildResult<'a>, String> {
    let result = builder::build(project, opts, targets, libraries)?;
    #[cfg(target_os = "linux")]
    hpc::record(&project.root)?;
    Ok(result)
}

fn build_with_report(
    project: &Project,
    opts: &Options,
    targets: &[&Target],
    kind: TargetKind<'_>,
    write_report: bool,
    expected: Option<serde_json::Value>,
) -> Result<(), String> {
    let libraries = if matches!(kind, TargetKind::Tests { .. }) {
        builder::Libraries::Required
    } else {
        builder::Libraries::All
    };
    if let Some(expected) = expected {
        report::check(expected, project, opts, targets, kind)?;
        return builder::build(project, opts, targets, libraries).map(drop);
    }
    build_project(project, opts, targets, libraries)?;
    if write_report {
        report::write(project, opts, targets, kind)?;
    }
    Ok(())
}

/// The program named on the command line (`debug` also accepts tests), or
/// the only program when there is just one.
fn pick_target<'a>(
    project: &'a Project,
    name: Option<&str>,
    with_tests: bool,
) -> Result<&'a Target, String> {
    // Discovery already restricted the project to the requested executables.
    match name {
        Some(name) => project
            .targets()
            .find(|target| target.name == name)
            .ok_or_else(|| {
                let dirs = [Some(BIN_DIR), with_tests.then_some(TESTS_DIR)];
                let available = dirs
                    .into_iter()
                    .flatten()
                    .flat_map(|dir| layout::sorted_entries(&project.root.join(dir)))
                    .filter_map(|entry| source::executable_name(&entry))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("no program named '{name}'. Available: {available}")
            }),
        None => match project.bins.as_slice() {
            [only] => Ok(only),
            [] => Err("there is nothing to run: src/bin has no .c/.cpp files".into()),
            _ => Err(format!(
                "several programs exist; pick one: easypp {} <{}>",
                if with_tests { "debug" } else { "run" },
                project
                    .bins
                    .iter()
                    .map(|bin| bin.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        },
    }
}

/// Prefer lldb to match the clang toolchain, with gdb as a fallback.
fn debug_bin(
    root: &Path,
    exe: &Path,
    args: &ProgramArgs,
    invoked_from: &Path,
) -> Result<ExitCode, String> {
    let mut command;
    if process::in_path("lldb") {
        command = Command::new("lldb");
        command.arg("--");
    } else if process::in_path("gdb") {
        command = Command::new("gdb");
        command.args(["-q", "--args"]);
    } else {
        return Err("no debugger found: install lldb (it comes with LLVM)".into());
    };
    ui::status("Debugging", &exe.display().to_string());
    let exe = root.join(exe);
    runtime_data(&mut command, root, &exe);
    let status = command
        .arg(exe)
        .args(&args.args)
        .current_dir(invoked_from)
        // LeakSanitizer cannot run under a debugger (ptrace); abort on errors
        // so the debugger stops at them.
        .env("ASAN_OPTIONS", "abort_on_error=1:detect_leaks=0")
        .env("UBSAN_OPTIONS", "abort_on_error=1:print_stacktrace=1")
        .status()
        .map_err(|e| format!("cannot start the debugger: {e}"))?;
    Ok(process::exit_code(status))
}

/// Make generated shared data and the project's data/ available at runtime.
fn runtime_data(command: &mut Command, root: &Path, exe: &Path) {
    let generated = exe
        .parent()
        .and_then(Path::parent)
        .map(|build| build.join("gen/share"));
    let mut paths: Vec<_> = generated
        .into_iter()
        .chain(std::iter::once(root.join("data")))
        .filter(|path| path.is_dir())
        .collect();
    if !paths.is_empty() {
        paths.extend(std::env::split_paths(
            &std::env::var_os("XDG_DATA_DIRS")
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| "/usr/local/share:/usr/share".into()),
        ));
        if let Ok(value) = std::env::join_paths(paths) {
            command.env("XDG_DATA_DIRS", value);
        }
    }
}

fn run_bin(
    project: &Project,
    opts: &mut Options,
    args: &ProgramArgs,
    invoked_from: &Path,
    debug: bool,
) -> Result<ExitCode, String> {
    let target = pick_target(project, args.name.as_deref(), debug)?;
    let stage = runtime::Stage::new(project, opts)?;
    let _built = build_project(project, opts, &[target], builder::Libraries::Required)?;
    let qml = target.build.system.iter().any(|dep| {
        matches!(dep, SysDep::Pkg(name)
            if name.starts_with("Qt6Qml") || name.starts_with("Qt6Quick"))
    });
    #[cfg(target_os = "linux")]
    if !debug
        && opts.cross.is_none()
        && slurm::save(
            &project.root,
            &builder::exe_path(opts, target),
            _built
                .plan
                .linked_libraries(&target.build)
                .filter(|_| opts.shared),
            target.build.system.iter().any(SysDep::is_mpi),
            qml,
            |bundle, hash| {
                experiment::record_build(bundle, project, opts, target, hash, &_built.work)
            },
        )?
    {
        if let Some(plan) = slurm::prepared(&project.root)? {
            opts.release_project();
            return launch_program(
                &project.root,
                &plan.executable,
                plan.qml,
                None,
                args,
                invoked_from,
            );
        }
        return Ok(ExitCode::SUCCESS);
    }
    stage.populate(project, opts)?;
    let exe = stage.executable(opts, target)?;
    opts.release_project();
    if debug {
        return debug_bin(&project.root, &exe, args, invoked_from);
    }
    launch_program(
        &project.root,
        &exe,
        qml,
        opts.cross.as_ref(),
        args,
        invoked_from,
    )
}

fn launch_program(
    root: &Path,
    exe: &Path,
    qml: bool,
    target: Option<&cross::Target>,
    args: &ProgramArgs,
    invoked_from: &Path,
) -> Result<ExitCode, String> {
    #[cfg(target_os = "linux")]
    if slurm::build_only(root) {
        return Err("Slurm build step did not prepare a launch plan".into());
    }
    ui::status("Running", &exe.display().to_string());
    let exe = root.join(exe);
    let mut command = cross::command(target, &exe)?;
    #[cfg(target_os = "linux")]
    slurm::prepare_command(root, &mut command)?;
    runtime_data(&mut command, root, &exe);
    command.args(&args.args).current_dir(invoked_from);
    #[cfg(target_os = "linux")]
    if let Some(work) = slurm::experiment_work(root) {
        command
            .current_dir(work.join(invoked_from.strip_prefix(root).map_err(|e| e.to_string())?))
            .env_remove("EASYPP_EXPERIMENT_ROOT");
    }
    let status = if qml {
        qt::run_qml(&mut command)
    } else {
        command.status()
    }
    .map_err(|e| format!("cannot run {}: {e}", exe.display()))?;
    Ok(process::exit_code(status))
}

fn run_tests(
    project: &Project,
    opts: &mut Options,
    args: &TestArgs,
    expected: Option<serde_json::Value>,
    results: &mut Option<testrun::ResultFile>,
) -> Result<ExitCode, String> {
    let tests: Vec<&Target> = project
        .tests
        .iter()
        .filter(|test| args.matches(&test.name))
        .collect();
    if tests.is_empty() {
        let message = args.no_matches();
        if args.filter.is_some()
            || expected.is_some()
            || args.environment.report
            || results.is_some()
        {
            return Err(message);
        }
        eprintln!("{message}");
        return Ok(ExitCode::SUCCESS);
    }

    if let Some(file) = results {
        file.phase = testrun::Phase::Build;
    }
    let stage = runtime::Stage::new(project, opts)?;
    build_with_report(
        project,
        opts,
        &tests,
        TargetKind::Tests {
            args: &args.args,
            timeout: args.timeout,
        },
        args.environment.report,
        expected,
    )?;
    stage.populate(project, opts)?;
    let tests = testrun::snapshot(&stage, opts, &tests)?;
    opts.release_project();
    if let Some(file) = results {
        file.phase = testrun::Phase::Run;
    }
    let suite = testrun::run(
        tests,
        &args.args,
        &project.root,
        opts.jobs,
        Duration::from_secs(args.timeout),
        opts.cross.as_ref(),
    )?;
    if let Some(file) = results.take() {
        file.write_suite(&suite)?;
    }
    Ok(command_status(suite.passed()))
}

fn command_status(success: bool) -> ExitCode {
    if success {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn print_info(project: &Project, opts: &Options) {
    let list = |v: &[String]| {
        if v.is_empty() {
            "-".to_string()
        } else {
            v.join(", ")
        }
    };
    println!("project: {}\n", project.root.display());
    if let Some(target) = &opts.cross {
        println!("target: {}\n", target.description());
    }
    if let Some(cuda) = &project.cuda {
        println!(
            "CUDA architecture: {}\n",
            cuda.architecture().unwrap_or("choose on first CUDA build")
        );
    }

    let details = |build: &project::BuildInputs, width: usize| {
        if !build.system.is_empty() {
            let sys: Vec<_> = build.system.iter().map(SysDep::label).collect();
            println!("  {:width$} system: {}", "", sys.join(", "));
        }
        for line in build.codegen.summary() {
            println!("  {:width$} {line}", "");
        }
    };
    println!("libraries (build order):");
    if project.lib_order.is_empty() {
        println!("  (none)");
    }
    for name in &project.lib_order {
        let lib = &project.libs[name];
        let kind = match (lib.has_objects(), lib.third_party) {
            (true, false) => format!("{} source file(s)", lib.build.sources.len()),
            (true, true) => format!("third-party, {} source(s)", lib.build.sources.len()),
            (false, false) => "header-only".into(),
            (false, true) => "third-party, headers".into(),
        };
        let deps: Vec<String> = lib.deps.iter().cloned().collect();
        println!("  {name:<20} {kind:<20} uses: {}", list(&deps));
        details(&lib.build, 41);
    }

    for (title, targets) in [("executables", &project.bins), ("tests", &project.tests)] {
        println!("\n{title}:");
        if targets.is_empty() {
            println!("  (none)");
        }
        for t in targets {
            println!("  {:<20} links: {}", t.name, list(&t.build.libs));
            details(&t.build, 20);
        }
    }

    if !project.system_includes.is_empty() {
        let dirs: Vec<String> = project
            .system_includes
            .iter()
            .map(|p| p.display().to_string())
            .collect();
        println!("\nthird-party include paths:\n  {}", dirs.join("\n  "));
    }
    if project.tools.iter().next().is_some() {
        println!("\ncode generators:");
        for (_, path) in project.tools.iter() {
            println!("  {}", path.display());
        }
    }
}
