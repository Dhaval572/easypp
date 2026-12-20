//! Read-only checks for the local toolchain and a project's build dependencies.
use easypp_build::{
    builder::{CPP_STD, native_sanitizer_flags},
    project,
};
use easypp_core::{
    layout,
    options::Options,
    process,
    source::{Lang, OPENMP_PRAGMA},
    toolchain, ui,
};
use easypp_deps::{conan, dependency, system};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub fn run(start: &Path, opts: &Options, explain: bool) -> Result<bool, String> {
    let root = layout::find_root(start).ok();
    match &root {
        Some(root) => ui::status("Checking", &root.display().to_string()),
        None => ui::status("Checking", "local toolchain"),
    }

    let selection = root
        .as_deref()
        .map(|root| crate::default_targets(root, opts, false))
        .unwrap_or(project::BuildSelection::USERSPACE);
    let mut ok = true;
    if opts.kernel_build.is_some() && !selection.kernel {
        return Err(format!(
            "--kernel-build requires kernel modules in {}",
            easypp_platforms::kernel::SOURCE_DIR
        ));
    }
    if let Some(root) = &root {
        if selection.firmware {
            for name in easypp_platforms::firmware::boards(root, opts)? {
                ok &= check_board(root, &name, false)?;
            }
        }
        #[cfg(target_os = "linux")]
        if selection.kernel {
            use easypp_platforms::kernel;
            if !kernel::module_names(root)?.is_empty() || project::has_generator(root)? {
                let tree = kernel::build_tree(opts)?;
                ui::status("Kernel", &tree.display().to_string());
                ok &= tool("make", "Install GNU Make to build kernel modules.");
            } else if opts.kernel_build.is_some() {
                return Err(format!(
                    "no kernel modules found in {} for --kernel-build",
                    kernel::SOURCE_DIR
                ));
            }
        }
    }
    if selection.userspace.is_some() {
        ok &= check_userspace(root, opts, explain)?;
    }
    if ok {
        ui::status("Ready", "No required build tools are missing");
    }
    Ok(ok)
}

fn check_userspace(root: Option<PathBuf>, opts: &Options, explain: bool) -> Result<bool, String> {
    let cc = toolchain::driver(opts, Lang::C);
    let cxx = toolchain::driver(opts, Lang::Cpp);
    let cxx_ready = check_tool(
        cxx.command(),
        &cxx.to_string(),
        "Load a C++ compiler module or set CXX.",
    );
    let mut ok = check_tool(
        cc.command(),
        &cc.to_string(),
        "Load a C compiler module or set CC.",
    ) && cxx_ready;
    if !opts.shared {
        if let Some(ar) = ["llvm-ar", "ar"]
            .into_iter()
            .find(|name| process::in_path(name))
        {
            ok &= tool(ar, "Install llvm-ar or the system binutils package.");
        } else {
            ui::error("Missing an archiver. Install llvm-ar or the system binutils package.");
            ok = false;
        }
    }
    if let Some(target) = &opts.cross {
        ui::status("Target", &target.description());
        if target.mxe.is_none() {
            match target.emulator() {
                Ok(emulator) => {
                    ok &= tool(&emulator.to_string_lossy(), "Install QEMU user-mode tools.");
                }
                Err(e) => {
                    ui::error(&e);
                    ok = false;
                }
            }
        }
    } else if let Some(debugger) = ["lldb", "gdb"]
        .into_iter()
        .find(|name| process::in_path(name))
    {
        ui::status("Found", debugger);
    } else {
        ui::warn("No debugger found. Install LLDB or GDB to use easypp debug.");
    }

    let target_flags: Vec<_> = opts
        .cross
        .iter()
        .flat_map(|target| target.link_flags(Lang::Cpp))
        .collect();
    if cxx_ready {
        let mut flags = vec![CPP_STD.to_owned()];
        flags.extend(target_flags.iter().cloned());
        if opts.cross.is_none() {
            flags.extend(toolchain::compile_flags(Lang::Cpp).cloned());
            flags.extend(toolchain::link_flags().iter().cloned());
        }
        if opts.sanitizers() {
            flags.push(native_sanitizer_flags(false)[0].into());
        }
        ok &= probe(
            cxx.command(),
            "C++23 standard library and linker",
            &flags,
            "#include <iostream>\nint main() { std::cout << 0; }\n",
            if opts.cross.is_some() {
                "Install the target C++ development files and a cross linker, and check the target sysroot."
            } else {
                "Install the C++ development files, linker, and compiler sanitizer runtimes for Debug builds."
            },
        );
    }

    if let Some(root) = root {
        std::env::set_current_dir(&root)
            .map_err(|e| format!("cannot enter {}: {e}", root.display()))?;
        let manager = dependency::configure(&root, opts, false)?;
        let sources = easypp_core::project_config::Sources::new(&root)?;
        dependency::sources::prepare(&root, sources, dependency::sources::Mode::Inspect)?;
        if manager == dependency::Kind::Conan && opts.cross.is_none() {
            ok &= check_conan(&root, opts);
        } else if manager != dependency::Kind::None {
            let name = dependency::name(manager);
            match dependency::require_installed(&root, opts) {
                Ok(()) => ui::status("Found", &format!("{name} dependency metadata")),
                Err(error) if opts.cross.is_some() => {
                    ui::error(&error);
                    ok = false;
                }
                Err(error) => {
                    let executable = name.to_ascii_lowercase();
                    let found = match manager {
                        dependency::Kind::Vcpkg => dependency::vcpkg_program().is_some(),
                        _ => process::in_path(&executable),
                    };
                    if found {
                        ui::warn(&error);
                    } else {
                        ui::error(&format!("{name} is missing. Put {executable} on PATH."));
                        ok = false;
                    }
                }
            }
        }
        if explain
            && let Ok(modules) = std::env::var("LOADEDMODULES")
            && !modules.is_empty()
        {
            ui::status("Loaded HPC modules", &modules.replace(':', ", "));
        }

        let packages = RefCell::new(BTreeSet::new());
        let explanations = RefCell::new(BTreeMap::new());
        let openmp = Cell::new(false);
        let check = |system: &system::System, header: &str, file: &Path| {
            if explain {
                let mut explanations = explanations.borrow_mut();
                let (_, origins) = explanations
                    .entry(header.to_owned())
                    .or_insert_with(|| (system.explain_header(header), BTreeSet::new()));
                origins.insert(file.strip_prefix(&root).unwrap_or(file).to_owned());
            }
            if matches!(header, "omp.h" | OPENMP_PRAGMA) {
                openmp.set(true);
            }
            if let Some(package) = expected_package(header)
                && system.package(&package).is_none()
                && system.resolve(header).is_none()
            {
                packages.borrow_mut().insert(package);
            }
        };
        match project::inspect_headers(&root, opts, check) {
            Ok(project) => {
                ui::status(
                    "Found",
                    &format!(
                        "{} executable(s), {} test(s), {} libraries",
                        project.bins.len(),
                        project.tests.len(),
                        project.libs.len()
                    ),
                );
                if explain {
                    for lib in project.libs.values() {
                        explain_visibility(lib);
                    }
                }
                if project.tools.uses_qt() {
                    ui::status("Found", "Qt 6 code generation tools");
                }
                if let Some(cuda) = &project.cuda {
                    ok &= tool(
                        &cuda.nvcc.to_string_lossy(),
                        "Install a working NVIDIA CUDA Toolkit.",
                    );
                    ui::status("Found", &format!("CUDA Toolkit ({})", cuda.nvcc.display()));
                    if project.has_cuda_sources()
                        && let Err(e) = cuda.device_runtime()
                    {
                        ui::error(&e);
                        ok = false;
                    }
                }
            }
            Err(e) => {
                ui::error(&e);
                ok = false;
            }
        }
        for (header, (resolution, origins)) in explanations.into_inner() {
            explain_header(&header, resolution, origins, opts);
        }
        for package in packages.into_inner() {
            ui::error(&format!(
                "Missing {package}. Install its development package so pkg-config can find it."
            ));
            ok = false;
        }
        if openmp.get() && cxx_ready {
            let mut flags = vec!["-fopenmp".to_owned()];
            flags.extend(target_flags.iter().cloned());
            if opts.cross.is_none() {
                flags.extend(toolchain::compile_flags(Lang::Cpp).cloned());
                flags.extend(toolchain::link_flags().iter().cloned());
            }
            ok &= probe(
                cxx.command(),
                "OpenMP headers and runtime",
                &flags,
                "#include <omp.h>\nint main() { return omp_get_max_threads() < 1; }\n",
                "Load the matching OpenMP runtime for the selected compiler.",
            );
        }
    }

    Ok(ok)
}

fn explain_visibility(lib: &project::Library) {
    let v = &lib.visibility;
    let show = |name: &str, private: bool, origin: Option<&project::Origin>| {
        let scope = if !lib.has_objects() {
            "interface"
        } else if private {
            "private"
        } else {
            "public"
        };
        let source = origin.map_or_else(
            || "generated or inferred".to_owned(),
            |o| o.file.display().to_string(),
        );
        let reason = if v.conservative && lib.has_objects() {
            " (conservative inference)"
        } else {
            ""
        };
        ui::status(
            "Dependency",
            &format!("{}: {scope} {name} via {source}{reason}", lib.name),
        );
    };
    for name in &lib.deps {
        show(name, v.private_lib(name), v.libraries.get(name));
    }
    for dep in &lib.build.system {
        show(&dep.label(), v.private_system(dep), v.system.get(dep));
    }
}

fn explain_header(
    header: &str,
    resolution: system::HeaderResolution,
    origins: BTreeSet<PathBuf>,
    opts: &Options,
) {
    let include = if header == OPENMP_PRAGMA {
        "#pragma omp".to_owned()
    } else {
        format!("#include <{header}>")
    };
    ui::status("Dependency", &include);
    for path in origins {
        eprintln!("  Used by {}", path.display());
    }
    eprintln!("  {}", resolution.rule);
    if let Some(provider) = resolution.provider {
        eprintln!("  Provider {}", provider.label());
        if let system::SysDep::Boost { include_dir, .. } = &provider
            && let Some(version) = system::boost_header_version(include_dir)
        {
            eprintln!("  Boost header version {version}");
        }
        if let system::SysDep::Pkg(name) = provider {
            let (version, path) = system::package_metadata(&name, opts.cross.as_ref());
            if let Some(version) = version {
                eprintln!("  Version {version}");
            }
            if let Some(path) = path {
                eprintln!("  Package file {path}");
            }
        }
    }
    if let Some(path) = resolution.compiler_header {
        eprintln!("  Compiler header {}", path.display());
    }
    if let Some(path) = resolution.provider_header {
        eprintln!("  Provider header {}", path.display());
    }
    if !resolution.other_packages.is_empty() {
        eprintln!("  Other installed packages with this header");
        for candidate in resolution.other_packages {
            let note = if candidate.unsupported {
                " (unsupported Qt version)"
            } else {
                ""
            };
            eprintln!(
                "    {}{note} at {}",
                candidate.name,
                candidate.header.display()
            );
        }
    }
}

fn tool(name: &str, hint: &str) -> bool {
    check_tool(Command::new(name), name, hint)
}

fn check_tool(mut command: Command, name: &str, hint: &str) -> bool {
    match command.arg("--version").output() {
        Ok(out) if out.status.success() => {
            let version = String::from_utf8_lossy(&out.stdout);
            let detail = version.lines().next().unwrap_or("").trim();
            if detail.is_empty() {
                ui::status("Found", name);
            } else {
                ui::status("Found", &format!("{name} ({detail})"));
            }
            true
        }
        Ok(out) => {
            ui::error(&format!("{name} --version failed ({})", out.status));
            ui::help(hint);
            false
        }
        Err(e) => {
            ui::error(&format!("Cannot run {name}: {e}"));
            ui::help(hint);
            false
        }
    }
}

fn probe(mut compiler: Command, label: &str, flags: &[String], source: &str, hint: &str) -> bool {
    let result = (|| -> std::io::Result<_> {
        let dir = tempfile::tempdir()?;
        let mut child = compiler
            .args(flags)
            .args(["-x", "c++", "-", "-o"])
            .arg(
                dir.path()
                    .join(if cfg!(windows) { "check.exe" } else { "check" }),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        let write = child.stdin.take().unwrap().write_all(source.as_bytes());
        let output = child.wait_with_output()?;
        if output.status.success() {
            write?;
        }
        Ok(output)
    })();
    match result {
        Ok(output) if output.status.success() => {
            ui::status("Found", label);
            return true;
        }
        Ok(output) => ui::error(&format!(
            "{label} check failed:\n{}",
            String::from_utf8_lossy(&output.stderr).trim()
        )),
        Err(e) => ui::error(&format!("{label} check failed: {e}")),
    }
    ui::help(hint);
    false
}

fn check_conan(root: &Path, opts: &Options) -> bool {
    let ready = dependency::require_installed(root, opts);
    let mut ok = tool(
        "pkg-config",
        "Install pkg-config or pkgconf for Conan package discovery.",
    );
    if let Some(program) = process::executable_in_path("conan") {
        match conan::check_version(&program) {
            Ok(version) => ui::status("Found", &version),
            Err(e) => {
                ui::error(&e);
                ok = false;
            }
        }
    } else if let Some(installer) = ["pipx", "uv"]
        .into_iter()
        .find(|name| process::in_path(name))
    {
        ui::status(
            "Found",
            &format!("{installer} can set up Conan 2 on the first build"),
        );
    } else if ready.is_err() {
        ui::error("Conan 2 is missing. Install Conan 2, pipx, or uv.");
        ok = false;
    }
    match ready {
        Ok(()) => ui::status("Found", "Conan dependency metadata"),
        Err(error) if ok => ui::warn(&error),
        Err(_) => {}
    }
    ok
}

fn expected_package(header: &str) -> Option<String> {
    let package = match header {
        "gtk/gtk.h" => "gtk4",
        "gio/gio.h" => "gio-2.0",
        "SDL2/SDL.h" => "sdl2",
        "SDL3/SDL.h" => "sdl3",
        "QApplication" | "QWidget" => "Qt6Widgets",
        "QCoreApplication" | "QObject" => "Qt6Core",
        "QQmlApplicationEngine" | "QQmlEngine" => "Qt6Qml",
        _ => {
            let module = header.split('/').next()?;
            return matches!(
                module,
                "QtCore"
                    | "QtGui"
                    | "QtWidgets"
                    | "QtQml"
                    | "QtQuick"
                    | "QtQuickWidgets"
                    | "QtNetwork"
                    | "QtTest"
            )
            .then(|| format!("Qt6{}", &module[2..]));
        }
    };
    Some(package.into())
}

/// Show how a firmware board resolves and check the tools it needs.
pub fn board(start: &Path, name: &str) -> Result<bool, String> {
    let root = layout::find_root(start).unwrap_or_else(|_| start.to_path_buf());
    check_board(&root, name, true)
}

fn check_board(root: &Path, name: &str, check_runner: bool) -> Result<bool, String> {
    use easypp_platforms::firmware::{self, Origin, Run, Startup, Toolchain};
    let board = firmware::board(root, name)?;
    let dir = firmware::board_dir(root, &board);
    ui::status("Board", &board.name);
    if let Some(description) = &board.description {
        println!("  {description}");
    }
    match &board.origin {
        Origin::BuiltIn => println!("  defined by: easypp (built-in)"),
        Origin::Project { file, extends } => {
            println!("  defined by: {}", file.display());
            if let Some(base) = extends {
                println!("  extends:    {base} (keys not set in the file come from it)");
            }
        }
    }
    let list = |values: &[String]| {
        if values.is_empty() {
            "-".to_owned()
        } else {
            values.join(" ")
        }
    };
    println!("  triple:     {}", board.triple);
    println!("  cflags:     {}", list(&board.cflags));
    println!("  ldflags:    {}", list(&board.ldflags));
    let mut ok = true;
    let linker = &board.linker_path;
    let linker = if board.startup == Startup::Driver {
        "compiler driver".into()
    } else if linker.is_file() {
        linker.display().to_string()
    } else if board.linker_script.is_some() {
        "built-in default".into()
    } else {
        ok = false;
        format!("missing; add {}", linker.display())
    };
    println!("  linker:     {linker}");
    let startup = dir.join("startup");
    let startup = match board.startup {
        Startup::Driver => "compiler driver".into(),
        Startup::External => "external runtime".into(),
        Startup::Local(_) if startup.is_dir() => format!("{}/", startup.display()),
        Startup::Local(Some(_)) => "built-in default".into(),
        Startup::Local(None) => {
            ok = false;
            format!(
                "missing; add a reset handler and vector table in {}/",
                startup.display()
            )
        }
    };
    println!("  startup:    {startup}");
    let outputs: Vec<_> = board.outputs.iter().map(|o| o.extension.clone()).collect();
    println!("  outputs:    elf {}", list(&outputs));
    let run = match &board.run {
        Some(Run::Qemu(args)) => format!("QEMU: {}", args.join(" ")),
        Some(Run::Command(args)) => format!("command: {}", args.join(" ")),
        None => "none (build only)".into(),
    };
    println!("  run:        {run}");

    let hint = match board.toolchain {
        Toolchain::Gcc => format!("Install the {} GCC toolchain and binutils.", board.triple),
        Toolchain::Clang => "Install Clang, LLD and LLVM tools on PATH.".into(),
    };
    ok &= tool(&board.compiler(false), &hint);
    let cxx = board.compiler(true);
    let cxx_ready = tool(&cxx, &hint);
    ok &= cxx_ready;
    if cxx_ready && board.toolchain == Toolchain::Clang {
        // A system Clang may have the same driver names as a board SDK.
        // Test the backend without linking or applying project-supplied flags.
        ok &= probe(
            Command::new(cxx),
            &format!("Clang target {}", board.triple),
            &[format!("--target={}", board.triple), "-c".into()],
            "int board_probe() { return 0; }\n",
            &format!("Put a Clang toolchain supporting {} on PATH.", board.triple),
        );
    }
    if board.startup != Startup::Driver && board.toolchain == Toolchain::Clang {
        ok &= tool("ld.lld", &hint);
    }
    if board.outputs.iter().any(|output| output.needs_objcopy()) {
        ok &= tool(&board.objcopy(), &hint);
    }
    for archive in board.archives() {
        let path = root.join(archive);
        if !path.is_file() {
            ui::error(&format!("Missing linker input {}", path.display()));
            ok = false;
        }
    }
    if !check_runner {
        return Ok(ok);
    }
    match &board.run {
        Some(Run::Qemu(args)) => ok &= tool(&args[0], "Install the QEMU system emulators."),
        Some(Run::Command(args)) => {
            if process::in_path(&args[0]) {
                ui::status("Found", &args[0]);
            } else {
                ui::error(&format!(
                    "Missing {} for easypp run --board {}.",
                    args[0], board.name
                ));
                ok = false;
            }
        }
        None => {}
    }
    Ok(ok)
}
