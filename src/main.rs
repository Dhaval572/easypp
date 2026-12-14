mod cli;
mod doctor;
mod export;
#[cfg(target_os = "linux")]
mod install;
mod invocation_env;
mod package;
mod project_templates;
mod report;
mod template_catalog;
mod testrun;
mod tools;
mod watch;

use clap::{CommandFactory, Parser};
use cli::{Actions, BuildArgs, Cli, DependencyAction, ProgramArgs, TestArgs};
use easypp_build::{
    builder,
    project::{self, Project, Target},
};
use easypp_core::{
    cross,
    layout::{self, BIN_DIR, ExecutableSelection, LIBS_DIR, TESTS_DIR},
    options::Options,
    process, source, toolchain, ui,
};
use easypp_deps::{dependency, qt, system::SysDep};
#[cfg(target_os = "linux")]
use easypp_hpc::{self as hpc, slurm};
use easypp_platforms::{firmware, kernel};
use report::TargetKind;
use std::path::Path;
use std::process::{Command, ExitCode};
use std::time::Duration;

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
        let _lock = layout::lock(&root)?;
        install::uninstall(&root, &destination)?;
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
    if opts.cross.is_none() {
        toolchain::validate_flags()?;
    }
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
        let available = hpc::probe_headers(headers, *link, diagnose.as_deref())?;
        println!(
            "{}",
            serde_json::to_string(&available).map_err(|error| error.to_string())?
        );
        return Ok(ExitCode::SUCCESS);
    }
    if opts.board.is_some()
        && !matches!(
            action,
            Actions::Build { .. } | Actions::Run(_) | Actions::Doctor { .. }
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
        return Ok(if ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        });
    }
    let root = layout::find_root(&invoked_from)?;
    let selected_build = matches!(
        action,
        Actions::Build { libs: true, .. }
            | Actions::Build { binaries: true, .. }
            | Actions::Build { test: true, .. }
    );
    if selected_build && opts.board.is_some() {
        return Err("--board cannot be combined with --libs, --binaries, or --test".into());
    }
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
        Actions::Run(ref args) => ExecutableSelection {
            binaries: true,
            tests: false,
            name: args.name.clone(),
        },
        Actions::Debug(ref args) => {
            let configuration = easypp_core::project_config::read(&root)?;
            let test = args.name.as_ref().is_some_and(|name| {
                !source::target_files(&root.join(BIN_DIR), Some(name))
                    .iter()
                    .filter(|entry| {
                        !easypp_core::project_config::excluded(
                            &configuration.exclude,
                            entry.strip_prefix(&root).unwrap_or(entry),
                        )
                    })
                    .any(|entry| {
                        source::Lang::of(entry).is_some()
                            || easypp_deps::grammar::Generator::from_path(entry).is_some()
                    })
            });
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
        && (opts.board.is_some()
            || ![BIN_DIR, LIBS_DIR, TESTS_DIR]
                .iter()
                .any(|dir| root.join(dir).is_dir()))
    {
        return Err(
            "--report requires a user-space project with src/bin, src/libs, or src/tests".into(),
        );
    }
    let expected = if let Some(path) = environment.and_then(|args| args.frozen.as_deref()) {
        let report = report::read(path)?;
        if matches!(action, Actions::Build { .. })
            && !selected_build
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
        && let Actions::Run(args) = &action
    {
        if let Some(plan) = slurm::prepared(&root)? {
            return launch_program(&root, &plan.executable, plan.qml, None, args, &invoked_from);
        }
        if let Some(status) = slurm::run(&root)? {
            return Ok(exit_code(status));
        }
    }
    #[cfg(target_os = "linux")]
    if expected.is_none()
        && opts.cross.is_none()
        && opts.board.is_none()
        && matches!(
            action,
            Actions::Build { .. } | Actions::Run(_) | Actions::Test(_) | Actions::Debug(_)
        )
    {
        hpc::resolve(&root, &executables, opts.verbose, opts.provision)?;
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

    let add_package = matches!(
        action,
        Actions::Deps {
            action: DependencyAction::Add { .. }
        }
    );
    dependency::configure(&root, &opts, add_package)?;
    if matches!(action, Actions::Watch) {
        watch::run(&root, &mut opts);
    }
    opts.lock_project(&root)?;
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
        Actions::Clean => {
            let build = opts.cache_dir();
            if build.exists() {
                std::fs::remove_dir_all(&build)
                    .map_err(|e| format!("cannot remove {}: {e}", build.display()))?;
            }
            ui::status("Removed", &format!("{}/", build.display()));
            return Ok(ExitCode::SUCCESS);
        }
        Actions::Fmt { check } => {
            return Ok(if tools::format(&root, &opts, check)? {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            });
        }
        _ => {}
    }

    #[cfg(not(target_os = "linux"))]
    if matches!(action, Actions::Build { .. })
        && !selected_build
        && [firmware::SOURCE_DIR, kernel::SOURCE_DIR]
            .iter()
            .any(|dir| Path::new(dir).is_dir())
    {
        return Err("kernel modules and firmware currently require Linux".into());
    }
    #[cfg(target_os = "linux")]
    if opts.cross.is_none() && (opts.board.is_some() || Path::new(firmware::SOURCE_DIR).is_dir()) {
        match &action {
            Actions::Build { .. } if !selected_build => {
                firmware::build(&opts)?;
                if opts.board.is_some()
                    || (!write_report
                        && !Path::new(BIN_DIR).is_dir()
                        && !Path::new(TESTS_DIR).is_dir()
                        && !Path::new(kernel::SOURCE_DIR).is_dir())
                {
                    return Ok(ExitCode::SUCCESS);
                }
            }
            Actions::Run(args) if opts.board.is_some() || !Path::new(BIN_DIR).is_dir() => {
                if args.name.is_some() || !args.args.is_empty() {
                    return Err(
                        "firmware has no command-line arguments; select it with --board".into(),
                    );
                }
                return firmware::run(&mut opts);
            }
            _ => {}
        }
    }
    #[cfg(target_os = "linux")]
    if let Actions::KernelTest { timeout, program } = action {
        kernel::test(
            &root,
            &opts,
            Duration::from_secs(timeout),
            program.as_deref(),
        )?;
        return Ok(ExitCode::SUCCESS);
    }
    #[cfg(target_os = "linux")]
    if matches!(action, Actions::Build { .. })
        && !selected_build
        && Path::new(kernel::SOURCE_DIR).is_dir()
    {
        kernel::build(&root, &opts)?;
        if !has_userspace() {
            return Ok(ExitCode::SUCCESS);
        }
    }

    #[cfg(target_os = "linux")]
    if let Some(destination) = &destination {
        destination.recover_pending()?;
    }
    if expected.is_none()
        && opts.cross.is_none()
        && matches!(
            action,
            Actions::Build { .. }
                | Actions::Install { .. }
                | Actions::Run(_)
                | Actions::Debug(_)
                | Actions::Test(_)
        )
    {
        dependency::ensure_installed(&root, &opts)?;
    }
    // A package can change its flags without changing its version or the
    // modification time of the directory containing its metadata.
    if write_report || expected.is_some() {
        opts.cache = false;
    }
    let loader = match action {
        Actions::Build { .. }
        | Actions::Run(_)
        | Actions::Test(_)
        | Actions::Debug(_)
        | Actions::Install { .. }
        | Actions::Lint => project::load_for_build,
        Actions::ExportCmake { .. } => project::load_for_export,
        _ => project::load_selected,
    };
    let project = loader(&root, &opts, executables).map_err(|error| {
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
            if libs && project.libs.is_empty() {
                return Err("no project libraries found".into());
            }
            if binaries && project.bins.is_empty() {
                return Err("no program executables found".into());
            }
            if test && project.tests.is_empty() {
                return Err("no tests found".into());
            }
            let binaries = binaries || !selected_build;
            let mut targets = Vec::new();
            if binaries {
                targets.extend(&project.bins);
            }
            if test {
                targets.extend(&project.tests);
            }
            let kind = if test {
                TargetKind::TestBuild { binaries }
            } else {
                TargetKind::Programs
            };
            build_with_report(&project, &opts, &targets, kind, write_report, expected)?;
            Ok(ExitCode::SUCCESS)
        }
        Actions::Run(args) => run_bin(&project, &mut opts, &args, &invoked_from),
        #[cfg(target_os = "linux")]
        Actions::Install { overwrite, .. } => {
            install::run(
                &project,
                &opts,
                destination.as_ref().unwrap(),
                overwrite,
                project.version.as_deref(),
            )?;
            Ok(ExitCode::SUCCESS)
        }
        Actions::Debug(args) => debug_bin(&project, &mut opts, &args, &invoked_from),
        Actions::ExportCmake { force } => {
            let count = export::write(&project, force, opts.shared, project.version.as_deref())?;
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
        Actions::Lint => Ok(if tools::lint(&project, &opts)? {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        }),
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

#[cfg(target_os = "linux")]
fn has_userspace() -> bool {
    [BIN_DIR, LIBS_DIR, TESTS_DIR]
        .iter()
        .any(|dir| Path::new(dir).is_dir())
}

fn build_project(
    project: &Project,
    opts: &Options,
    targets: &[&Target],
    libraries: builder::Libraries,
) -> Result<(), String> {
    builder::build(project, opts, targets, libraries)?;
    #[cfg(target_os = "linux")]
    hpc::record(&project.root)?;
    Ok(())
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
        return builder::build(project, opts, targets, libraries);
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
    let candidates: Vec<&Target> = if with_tests {
        project.targets().collect()
    } else {
        project.bins.iter().collect()
    };
    let names = || {
        candidates
            .iter()
            .map(|b| b.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    match name {
        Some(name) => candidates
            .iter()
            .find(|b| b.name == name)
            .copied()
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
                names()
            )),
        },
    }
}

/// Builds the program and starts it under lldb, LLVM's debugger, matching the
/// clang toolchain (gdb only when lldb is missing). Sanitizer errors abort, so
/// the debugger stops right where the bug is.
fn debug_bin(
    project: &Project,
    opts: &mut Options,
    args: &ProgramArgs,
    invoked_from: &Path,
) -> Result<ExitCode, String> {
    let target = pick_target(project, args.name.as_deref(), true)?;
    build_project(project, opts, &[target], builder::Libraries::Required)?;
    opts.release_project();
    let exe = project.root.join(builder::exe_path(opts, target));

    let mut command = if process::in_path("lldb") {
        let mut c = Command::new("lldb");
        c.arg("--").arg(&exe);
        c
    } else if process::in_path("gdb") {
        let mut c = Command::new("gdb");
        c.args(["-q", "--args"]).arg(&exe);
        c
    } else {
        return Err("no debugger found: install lldb (it comes with LLVM)".into());
    };
    ui::status(
        "Debugging",
        &builder::exe_path(opts, target).display().to_string(),
    );
    runtime_data(&mut command, &project.root, &exe);
    let status = command
        .args(&args.args)
        .current_dir(invoked_from)
        // LeakSanitizer cannot run under a debugger (ptrace); abort on errors
        // so the debugger stops at them.
        .env("ASAN_OPTIONS", "abort_on_error=1:detect_leaks=0")
        .env("UBSAN_OPTIONS", "abort_on_error=1:print_stacktrace=1")
        .status()
        .map_err(|e| format!("cannot start the debugger: {e}"))?;
    Ok(exit_code(status))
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
) -> Result<ExitCode, String> {
    let target = pick_target(project, args.name.as_deref(), false)?;
    build_project(project, opts, &[target], builder::Libraries::Required)?;
    opts.release_project();
    let exe = builder::exe_path(opts, target);
    let qml = target.system.iter().any(|dep| {
        matches!(dep, SysDep::Pkg(name)
            if name.starts_with("Qt6Qml") || name.starts_with("Qt6Quick"))
    });
    #[cfg(target_os = "linux")]
    if opts.cross.is_none()
        && slurm::save(
            &project.root,
            &exe,
            target.system.iter().any(SysDep::is_mpi),
            qml,
        )?
    {
        return Ok(ExitCode::SUCCESS);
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
    ui::status("Running", &exe.display().to_string());
    let exe = root.join(exe);
    let mut command = cross::command(target, &exe)?;
    #[cfg(target_os = "linux")]
    slurm::clear_launch_environment(&mut command);
    runtime_data(&mut command, root, &exe);
    command.args(&args.args).current_dir(invoked_from);
    let status = if qml {
        qt::run_qml(&mut command)
    } else {
        command.status()
    }
    .map_err(|e| format!("cannot run {}: {e}", exe.display()))?;
    Ok(exit_code(status))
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
    let mut tests: Vec<testrun::Test> = tests
        .iter()
        .map(|t| testrun::Test {
            name: t.name.clone(),
            exe: project.root.join(builder::exe_path(opts, t)),
            qt: t.system.iter().any(easypp_deps::qt::is_qt),
        })
        .collect();
    let libraries = project
        .libs
        .keys()
        .filter(|_| opts.shared)
        .map(|name| project.root.join(builder::library_path(opts, name)));
    let binaries = project.root.join(opts.dir()).join("bin");
    let generated = project.root.join(builder::generated_share(opts));
    let catalogs = project.gettext.iter().map(|catalog| {
        let relative = catalog.destination();
        (
            generated.join(relative),
            Path::new("gen/share").join(relative),
        )
    });
    let _stage = testrun::snapshot(&project.root, &mut tests, libraries, &binaries, catalogs)?;
    opts.release_project();
    if let Some(file) = results {
        file.phase = testrun::Phase::Run;
    }
    let suite = testrun::run(
        &tests,
        &args.args,
        &project.root,
        opts.jobs,
        Duration::from_secs(args.timeout),
        opts.cross.as_ref(),
    )?;
    if let Some(file) = results.take() {
        file.write_suite(&suite)?;
    }
    Ok(if suite.passed() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn exit_code(status: std::process::ExitStatus) -> ExitCode {
    match status.code() {
        Some(code) => ExitCode::from(code.clamp(0, 255) as u8),
        None => ExitCode::FAILURE,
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
        println!(
            "target: {} (sysroot {})\n",
            target.triple,
            target.sysroot.display()
        );
    }
    if let Some(cuda) = &project.cuda {
        println!(
            "CUDA architecture: {}\n",
            cuda.architecture().unwrap_or("choose on first CUDA build")
        );
    }

    println!("libraries (build order):");
    if project.lib_order.is_empty() {
        println!("  (none)");
    }
    for name in &project.lib_order {
        let lib = &project.libs[name];
        let kind = match (lib.has_objects(), lib.third_party) {
            (true, false) => format!("{} source file(s)", lib.sources.len()),
            (true, true) => format!("third-party, {} source(s)", lib.sources.len()),
            (false, false) => "header-only".into(),
            (false, true) => "third-party, headers".into(),
        };
        let deps: Vec<String> = lib.deps.iter().cloned().collect();
        let sys: Vec<String> = lib.system.iter().map(|d| d.label()).collect();
        println!("  {name:<20} {kind:<20} uses: {}", list(&deps));
        if !sys.is_empty() {
            println!("  {:<41} system: {}", "", sys.join(", "));
        }
        for line in lib.codegen.summary() {
            println!("  {:<41} {line}", "");
        }
    }

    for (title, targets) in [("executables", &project.bins), ("tests", &project.tests)] {
        println!("\n{title}:");
        if targets.is_empty() {
            println!("  (none)");
        }
        for t in targets {
            println!("  {:<20} links: {}", t.name, list(&t.libs));
            if !t.system.is_empty() {
                let sys: Vec<String> = t.system.iter().map(|d| d.label()).collect();
                println!("  {:<20} system: {}", "", sys.join(", "));
            }
            for line in t.codegen.summary() {
                println!("  {:<20} {line}", "");
            }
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
