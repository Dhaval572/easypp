mod cli;
mod doctor;
mod invocation_env;
mod project_templates;
mod template_catalog;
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
use easypp_runner::{self as runner, testrun};
use std::path::Path;
use std::process::ExitCode;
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
    if let Err(error) = build.validate_targets(command.as_ref()) {
        error.exit();
    }
    if search || new_template.is_some() {
        if command.is_some() || watch {
            return Err("--search and --new are standalone commands".into());
        }
        if let Some(template) = new_template {
            let name = template_catalog::create(&template)?;
            ui::status("Created", &format!("project '{name}'"));
            if template.starts_with("packages/") && Path::new(&name).join("README.md").is_file() {
                eprintln!("\n    See {name}/README.md for provider setup and build commands.\n");
            } else {
                eprintln!("\n    cd {name} && easypp run\n");
            }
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
        } => {
            if build.target.is_some() || build.environment.is_some() {
                return Err(
                    "clean --unused applies to the whole project. Omit --target and --environment."
                        .into(),
                );
            }
            return experiment::clean(dry_run);
        }
        Actions::Submit {
            backend,
            array,
            program,
        } => {
            let mut request = build.submission(backend, array, program, env)?;
            if request.environment.is_none() {
                let current = std::env::current_dir().map_err(|e| e.to_string())?;
                request.environment = invocation_env::assignments(
                    layout::find_root(&current).ok().as_deref(),
                    request.env_file.as_deref(),
                )?
                .remove(project_config::ENVIRONMENT);
            }
            let id = experiment::submit(request)?;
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
    // A probe inherits the candidate module stack, including any changes to .env settings.
    if !reapplied && !matches!(action, Actions::HpcProbe { .. }) {
        if matches!(action, Actions::Watch) {
            return watch::supervise(env.as_deref());
        }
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
    if let Actions::Completions { shell } = &action {
        let mut command = Cli::command();
        clap_complete::generate(*shell, &mut command, "easypp", &mut std::io::stdout());
        return Ok(ExitCode::SUCCESS);
    }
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
        let environment =
            project_config::select_environment(&root, build.environment.as_deref(), false)?;
        let mut opts = Options::try_from(build)?;
        opts.environment = environment;
        let mut names = project::test_names(&root, &opts)?;
        names.retain(|name| args.matches(name));
        if let Some(checks) = args.reframe(&root, &opts)? {
            names.extend(
                checks
                    .iter()
                    .map(|file| file.strip_prefix(&root).unwrap().display().to_string()),
            );
        }
        if names.is_empty() {
            eprintln!("{}", args.no_matches());
        }
        for name in names {
            println!("{name}");
        }
        return Ok(ExitCode::SUCCESS);
    }
    let requested = build.environment.clone();
    let mut opts = Options::try_from(build)?;
    opts.explain = matches!(action, Actions::Build { explain: true, .. });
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
    // Neither operation needs a working compiler or resolved dependencies.
    // Keep the project lock so they cannot race a build.
    let invoked_from = std::env::current_dir().map_err(|e| e.to_string())?;
    if matches!(action, Actions::Clean { .. } | Actions::Fmt { .. }) {
        let root = layout::find_root(&invoked_from)?;
        opts.lock_project(&root)?;
        if let Actions::Fmt { check } = action {
            return Ok(command_status(tools::format(&root, &opts, check)?));
        }
        std::env::set_current_dir(&root).map_err(|e| e.to_string())?;
        // An unqualified clean still clears every environment and works with a broken manifest.
        if requested.is_some() {
            opts.environment =
                project_config::select_environment(&root, requested.as_deref(), false)?;
        }
        builder::clean(&opts)?;
        return Ok(ExitCode::SUCCESS);
    }
    toolchain::validate_flags(&opts)?;
    #[cfg(target_os = "linux")]
    if let Actions::HpcProbe {
        managed,
        link,
        headers,
        diagnose,
    } = &action
    {
        if *managed {
            let root = std::env::current_dir().map_err(|e| e.to_string())?;
            opts.environment =
                project_config::select_environment(&root, requested.as_deref(), false)?;
            dependency::configure(&root, &opts, false)?;
        }
        let available = hpc::probe_headers(headers, *link, diagnose.as_deref(), opts.cache)?;
        println!(
            "{}",
            serde_json::to_string(&available).map_err(|error| error.to_string())?
        );
        return Ok(ExitCode::SUCCESS);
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
    easypp_deps::system::validate_header_providers()?;
    let select_environment = |opts: &mut Options, root: &Path, slurm| -> Result<(), String> {
        opts.environment = project_config::select_environment(root, requested.as_deref(), slurm)?;
        if opts.verbose
            && let Some(name) = &opts.environment
        {
            ui::status("Environment", name);
        }
        Ok(())
    };
    if let Actions::Doctor { explain } = action {
        if let Ok(root) = layout::find_root(&invoked_from) {
            select_environment(&mut opts, &root, false)?;
        }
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
    // Ranks with a prepared executable can launch without waiting for a writer.
    #[cfg(target_os = "linux")]
    if let Actions::Run { program: args, .. } = &action
        && opts.cross.is_none()
        && opts.board.is_none()
        && root.join(BIN_DIR).is_dir()
        && let Some(plan) = slurm::prepared(&root)?
    {
        return launch_program(&root, &plan.executable, plan.qml, None, args, &invoked_from);
    }

    // Select the environment and backend from the same project state as the build.
    opts.lock_project(&root)?;
    #[cfg(target_os = "linux")]
    let force_slurm = matches!(
        action,
        Actions::Run {
            backend: Some(cli::Backend::Slurm),
            ..
        }
    );
    #[cfg(not(target_os = "linux"))]
    let force_slurm = false;
    if !matches!(action, Actions::Watch) {
        select_environment(&mut opts, &root, force_slurm)?;
    }
    #[cfg(target_os = "linux")]
    if let Actions::Run {
        program: args,
        backend,
    } = &action
    {
        if opts.cross.is_some() || opts.board.is_some() || !root.join(BIN_DIR).is_dir() {
            if force_slurm {
                return Err(
                    "--backend slurm requires a native user-space program in src/bin".into(),
                );
            }
        } else if slurm::experiment_bundle(&root).is_some()
            && let Some(plan) = slurm::prepared(&root)?
        {
            // A concurrent local task may have published the plan while we waited.
            opts.release_project();
            return launch_program(&root, &plan.executable, plan.qml, None, args, &invoked_from);
        } else if *backend != Some(cli::Backend::Local)
            && let Some(status) = slurm::run(&root, force_slurm, &mut opts)?
        {
            return Ok(process::exit_code(status));
        }
    }

    let reframe = match &action {
        Actions::Test(args) => args.reframe(&root, &opts)?,
        _ => None,
    };
    let debug = matches!(action, Actions::Debug(_));
    let executables = match action {
        Actions::Build { binaries, test, .. } if selected_build => ExecutableSelection {
            binaries,
            tests: test,
            name: None,
        },
        Actions::Test(_) => ExecutableSelection {
            binaries: reframe.as_ref().is_some_and(|files| !files.is_empty()),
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
    let hpc_build = selection.userspace.as_ref().filter(|_| {
        prepare_host
            && (!matches!(action, Actions::Install { .. }) || opts.named_environment().is_some())
            && opts.environment.as_deref() != Some("local")
    });
    #[cfg(target_os = "linux")]
    let requirements = if hpc_build.is_some()
        || (opts.named_environment().is_some()
            && opts.cross.is_none()
            && matches!(action, Actions::Deps { .. }))
    {
        hpc::replay(&root, &opts, hpc_build)?
    } else {
        Vec::new()
    };
    std::env::set_current_dir(&root).map_err(|e| e.to_string())?;

    if let Some(target) = &opts.cross {
        if target.mxe.is_some() && opts.shared {
            return Err("MXE does not support --linkage shared for project libraries. Use the .shared target for MXE dependencies.".into());
        }
        match action {
            Actions::Debug(_) => return Err("Cross-target debugging needs QEMU's remote debugger. Use easypp run or test with this target.".into()),
            Actions::ExportCmake { .. } => return Err("CMake export for cross targets requires a target toolchain file. Build this target with easypp.".into()),
            Actions::Deps { .. } if target.mxe.is_some() => {},
            Actions::CudaArch { .. } | Actions::Deps { .. } => return Err("This command is unavailable for cross targets.".into()),
            _ => {}
        }
    }

    if matches!(action, Actions::Watch) {
        opts.release_project();
        watch::run(&root, &mut opts, requested.as_deref());
        return Ok(ExitCode::SUCCESS);
    }
    if let Actions::Deps { action } = action {
        let (provider, references, args) = match action {
            DependencyAction::Add {
                provider,
                references,
                install,
            } => (provider.selected(), references, install.into_flags()),
            DependencyAction::Install(install) => (None, Vec::new(), install.into_flags()),
        };
        dependency::install(&root, &opts, provider, &references, &args)?;
        return Ok(ExitCode::SUCCESS);
    }
    if reframe.is_some() && process::executable_in_path("reframe").is_none() {
        return Err("ReFrame was requested but reframe is missing from PATH. Load the ReFrame module, install reframe-hpc, or select --backend native.".into());
    }
    dependency::configure(&root, &opts, false)?;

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
    let prepare_mxe = builds_project
        && expected.is_none()
        && opts
            .cross
            .as_ref()
            .is_some_and(|target| target.mxe.is_some());
    if (prepare_host || prepare_mxe) && selection.userspace.is_some() {
        dependency::ensure_installed(&root, &opts)?;
    }
    #[cfg(target_os = "linux")]
    if !requirements.is_empty() {
        hpc::discover(&root, &invoked_from, &requirements, &opts)?;
    }
    let generation = match action {
        _ if expected.is_some() => Generation::Skip,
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
        Actions::Test(args) => run_tests(
            &project,
            &mut opts,
            &args,
            reframe.as_deref(),
            expected,
            results,
        ),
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
    if opts.environment.as_deref() != Some("local")
        && slurm::experiment_bundle(&project.root).is_none()
    {
        hpc::record(&project.root, opts.environment.as_deref())?;
    }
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
        let inputs = report::check(expected, project, opts, targets, kind)?;
        builder::build(project, opts, targets, libraries)?;
        return inputs.recheck(kind, &project.root);
    }
    let before = write_report
        .then(|| kind.test_inputs(&project.root))
        .transpose()?;
    build_project(project, opts, targets, libraries)?;
    if let Some(inputs) = before {
        report::write(project, opts, targets, kind, inputs)?;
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

fn run_bin(
    project: &Project,
    opts: &mut Options,
    args: &ProgramArgs,
    invoked_from: &Path,
    debug: bool,
) -> Result<ExitCode, String> {
    let target = pick_target(project, args.name.as_deref(), debug)?;
    runner::Stage::prepare(project)?;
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
    let stage = runner::Stage::new(project, opts)?;
    let exe = stage.executable(opts, target)?;
    opts.release_project();
    if debug {
        return runner::debug(&project.root, &exe, &args.args, invoked_from);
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
    let mut command = runner::command(root, &exe, target)?;
    #[cfg(target_os = "linux")]
    slurm::prepare_command(root, &mut command)?;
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
    reframe: Option<&[std::path::PathBuf]>,
    expected: Option<serde_json::Value>,
    results: &mut Option<testrun::ResultFile>,
) -> Result<ExitCode, String> {
    let mut targets: Vec<_> = project
        .tests
        .iter()
        .filter(|test| args.matches(&test.name))
        .collect();
    let project_checks = reframe.is_some_and(|files| !files.is_empty());
    if targets.is_empty() && !project_checks {
        if reframe.is_some() {
            return Err(format!(
                "{}. Add a test under src/tests or a ReFrame check under easypp/reframe.",
                args.no_matches()
            ));
        }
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
    runner::Stage::prepare(project)?;
    let test_count = targets.len();
    if project_checks {
        targets.extend(&project.bins);
    }
    build_with_report(
        project,
        opts,
        &targets,
        TargetKind::Tests {
            args: &args.args,
            timeout: args.timeout,
            reframe,
        },
        args.environment.report,
        expected,
    )?;
    let stage = runner::Stage::new(project, opts)?;
    let tests = testrun::snapshot(stage, opts, &targets[..test_count])?;
    opts.release_project();
    if let Some(file) = results {
        file.phase = testrun::Phase::Run;
    }
    let timeout = Duration::from_secs(args.timeout);
    let interrupted = interrupt_handler("test")?;
    let suite = if let Some(files) = reframe {
        tests.reframe(&args.args, &project.root, timeout, files, interrupted)?
    } else {
        tests.run(&args.args, &project.root, opts, timeout, interrupted)
    };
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
