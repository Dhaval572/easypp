//! Board-specific builds for bare-metal firmware.
mod board;

pub use board::{Board, Origin, Output, Run, Startup, Toolchain};
use easypp_build::{builder, project::Project};
use easypp_core::{
    depfile, generated, layout::LIBS_DIR, options::Options, process, project_config, source::Lang,
    ui,
};
use std::collections::{BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

pub use easypp_core::layout::FIRMWARE_DIR as SOURCE_DIR;

/// Resolve a board from `root`/src/firmware/<name>/board.toml or the built-in catalog.
pub fn board(root: &Path, name: &str) -> Result<Board, String> {
    board::resolve(name, &root.join(SOURCE_DIR).join(name))
}

/// The project's board folder, where startup/ and link.ld overrides live.
pub fn board_dir(root: &Path, board: &Board) -> PathBuf {
    root.join(SOURCE_DIR).join(&board.name)
}

fn image_path(board: &Board, opts: &Options) -> PathBuf {
    opts.environment_dir()
        .join("firmware")
        .join(&board.name)
        .join(opts.profile())
        .join("firmware.elf")
}

pub fn built_in_boards() -> impl Iterator<Item = &'static str> {
    board::built_in()
}

pub fn build(project: &Project, opts: &Options) -> Result<(), String> {
    for name in boards(&project.root, opts)? {
        build_board(project, &board(&project.root, &name)?, opts)?;
    }
    Ok(())
}

pub fn run(project: &Project, opts: &mut Options) -> Result<ExitCode, String> {
    let boards = boards(&project.root, opts)?;
    let [board] = boards.as_slice() else {
        return Err("select a firmware image with easypp run --board BOARD".into());
    };
    let board = self::board(&project.root, board)?;
    let Some(method) = &board.run else {
        return Err(format!(
            "board '{}' has no run method; add run = {{ qemu = [...] }} or run = {{ command = [...] }} to {}",
            board.name,
            Path::new(SOURCE_DIR)
                .join(&board.name)
                .join(board::PROJECT_FILE)
                .display()
        ));
    };
    let built = build_board(project, &board, opts)?;
    let stage = generated::runtime_stage(&project.root)?;
    // Board commands run at the project root. Keep checkout names (which
    // may contain spaces or shell syntax) out of placeholder expansions.
    let image = stage
        .path()
        .strip_prefix(&project.root)
        .unwrap_or(stage.path())
        .join("firmware.elf");
    // Flashers may modify their input. Keep the build cache independent.
    for extension in
        std::iter::once("elf").chain(board.outputs.iter().map(|o| o.extension.as_str()))
    {
        let source = built.with_extension(extension);
        std::fs::copy(&source, image.with_extension(extension))
            .map_err(|e| format!("cannot stage {}: {e}", source.display()))?;
    }
    let mut command = match method {
        Run::Qemu(args) => crate::qemu(&args[0], &args[1..], &image),
        Run::Command(args) => {
            let mut command = Command::new(&args[0]);
            for arg in &args[1..] {
                command.arg(board.expand(arg, &image)?);
            }
            command
        }
    };
    let program = command.get_program().to_string_lossy().into_owned();
    opts.release_project();
    ui::status("Running", &image.display().to_string());
    let status = command
        .status()
        .map_err(|e| format!("cannot run {program}: {e}"))?;
    Ok(process::exit_code(status))
}

pub fn boards(root: &Path, opts: &Options) -> Result<Vec<String>, String> {
    let rules = project_config::read_exclusions(root)?;
    let excluded = |path: &Path| project_config::excluded(&rules, path);
    if let Some(board) = &opts.board {
        if excluded(&Path::new(SOURCE_DIR).join(board)) {
            return Err(format!("board '{board}' is excluded by easypp.conf"));
        }
        return Ok(vec![board.clone()]);
    }
    let mut boards: Vec<_> = crate::entries(&root.join(SOURCE_DIR))?
        .into_iter()
        .filter(|path| path.is_dir())
        .collect();
    if boards.is_empty() {
        return Err(format!(
            "add a board directory such as {SOURCE_DIR}/{}",
            board::built_in().next().unwrap_or("my-board")
        ));
    }
    boards.retain(|path| !excluded(path.strip_prefix(root).unwrap()));
    boards
        .into_iter()
        .map(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .map(str::to_owned)
                .ok_or_else(|| format!("invalid board directory {}", path.display()))
        })
        .collect()
}

fn build_board(project: &Project, board: &Board, opts: &Options) -> Result<PathBuf, String> {
    let generated = &project.generated;
    let source = Path::new(SOURCE_DIR).join(&board.name);
    let image = image_path(board, opts);
    let output = image.parent().unwrap().to_path_buf();
    let sources_for = |dir: &Path| {
        project
            .component_files(dir)
            .into_iter()
            .filter(|file| is_source(file))
    };
    let mut sources: Vec<_> = sources_for(&source).collect();
    let startup = source.join("startup");
    let driver = board.startup == Startup::Driver;
    let has_startup = sources.iter().any(|path| path.starts_with(&startup));
    if driver && has_startup {
        return Err(format!(
            "{} contains startup sources but the compiler driver supplies startup",
            startup.display()
        ));
    }
    if sources.iter().all(|path| path.starts_with(&startup)) {
        return Err(format!("no application sources in {}", source.display()));
    }
    generated::ensure_directory(&output)
        .map_err(|e| format!("cannot create {}: {e}", output.display()))?;
    if let Startup::Local(default) = board.startup
        && !has_startup
    {
        if startup.exists() {
            return Err(format!(
                "{} needs a C, C++ or assembly startup source",
                startup.display()
            ));
        }
        let contents = default.ok_or_else(|| {
            format!(
                "board '{}' has no default startup code; add a reset handler and vector table in {}",
                board.name, startup.display()
            )
        })?;
        let default = output.join("startup.c");
        write_if_changed(&default, contents)?;
        sources.push(default);
    }

    let linker = if driver {
        None
    } else if board.linker_path.is_file() {
        Some(board.linker_path.clone())
    } else {
        let contents = board.linker_script.ok_or_else(|| {
            format!(
                "board '{}' needs a linker script at {}",
                board.name,
                board.linker_path.display()
            )
        })?;
        let generated = output.join("link.ld");
        write_if_changed(&generated, contents)?;
        Some(generated)
    };

    let libs = Path::new(LIBS_DIR);
    let mut seen = BTreeSet::new();
    let mut objects = Vec::new();
    let mut has_cpp = false;
    let mut commands = builder::FirmwareCommands::default();
    let mut pending = VecDeque::from([(source.clone(), sources)]);
    while let Some((component, sources)) = pending.pop_front() {
        let mut flags = vec![format!("-I{LIBS_DIR}"), format!("-I{}", source.display())];
        flags.extend(generated.include_flags(&source));
        if component != source {
            flags.push(format!("-I{}", component.display()));
            if let Some(dir) = generated.include_dir(&component) {
                flags.push(format!("-I{}", dir.display()));
            }
        }
        for src in sources {
            has_cpp |= Lang::of(&src) == Some(Lang::Cpp);
            let relative = src.strip_prefix(&output).unwrap_or(&src);
            let mut name = relative.as_os_str().to_owned();
            name.push(".o");
            let object = output.join("obj").join(name);
            let dependencies = compile(project, board, &src, &object, &flags, opts, &mut commands)?;
            objects.push(object);
            for header in dependencies {
                let header = header.strip_prefix(&project.root).unwrap_or(&header);
                if let Some(relative) = header
                    .strip_prefix(libs)
                    .ok()
                    .or_else(|| header.strip_prefix(generated.library_root()?).ok())
                    && let Some(name) = relative.iter().next()
                    && seen.insert(name.to_owned())
                {
                    let dir = libs.join(name);
                    if dir.is_dir() {
                        pending.push_back((dir.clone(), sources_for(&dir).collect()));
                    }
                }
            }
        }
    }

    commands.write(&project.root, opts, &board.name)?;
    let mut cmd = board.driver(driver && has_cpp);
    if let Some(script) = &linker {
        cmd.extend(["-nostdlib".into(), "-Wl,--gc-sections".into()]);
        if board.toolchain == Toolchain::Clang {
            cmd.push("-fuse-ld=lld".into());
        }
        cmd.extend(["-T".into(), path_string(script)]);
    }
    cmd.extend(objects.iter().map(|path| path_string(path)));
    for flag in &board.ldflags {
        if board.toolchain == Toolchain::Clang
            && flag == "-lclang_rt.builtins"
            && let Some(runtime) = compiler_runtime(board)
        {
            cmd.push(path_string(&runtime));
            objects.push(runtime);
        } else {
            cmd.push(flag.clone());
        }
    }
    objects.extend(board.archives().map(Path::to_owned));
    if !driver && board.toolchain == Toolchain::Gcc {
        cmd.push("-lgcc".into());
    }
    cmd.extend(["-o".into(), path_string(&image)]);
    objects.extend(linker);
    if !builder::up_to_date(opts, &image, &[], &cmd, &objects) {
        ui::status("Linking", &image.display().to_string());
        builder::run_step(&image, &[], &cmd, opts, builder::Step::Link(None))?;
    }
    for output in &board.outputs {
        let converted = image.with_extension(&output.extension);
        if !output.needs_objcopy() {
            builder::copy_output(opts, &image, &converted)?;
            continue;
        }
        let cmd = vec![
            board.objcopy(),
            "-O".into(),
            output.format.clone(),
            path_string(&image),
            path_string(&converted),
        ];
        if !builder::up_to_date(opts, &converted, &[], &cmd, std::slice::from_ref(&image)) {
            ui::status("Converting", &converted.display().to_string());
            builder::run_step(&converted, &[], &cmd, opts, builder::Step::Link(None))?;
        }
    }
    ui::status("Built", &image.display().to_string());
    Ok(image)
}

/// Ask the selected Clang for its target-specific archive. If unavailable,
/// leave the original -l flag for any library paths supplied by the board.
fn compiler_runtime(board: &Board) -> Option<PathBuf> {
    let driver = board.driver(false);
    let output = Command::new(&driver[0])
        .args(&driver[1..])
        .args(["--rtlib=compiler-rt", "-print-libgcc-file-name"])
        .output()
        .ok()?;
    let path = PathBuf::from(std::str::from_utf8(&output.stdout).ok()?.trim());
    (output.status.success() && path.is_absolute() && path.is_file()).then_some(path)
}

fn compile_flags(
    cmd: &mut Vec<String>,
    project: &Project,
    board: &Board,
    source: &Path,
    opts: &Options,
) {
    let cpp = Lang::of(source) == Some(Lang::Cpp);
    let flags = || board.cflags.iter().chain(project.compile_options(source));
    if cpp {
        if !flags().any(|flag| flag.starts_with("-std=")) {
            cmd.push("-std=c++23".into());
        }
        cmd.extend(["-fno-exceptions", "-fno-rtti"].map(str::to_owned));
    }
    if board.startup != Startup::Driver && !flags().any(|flag| flag == "-fhosted") {
        cmd.push("-ffreestanding".into());
    }
    cmd.extend(
        [
            "-ffunction-sections",
            "-fdata-sections",
            "-fno-unwind-tables",
            "-fno-asynchronous-unwind-tables",
            "-g",
            if opts.release { "-Os" } else { "-Og" },
        ]
        .map(str::to_owned),
    );
}

/// Clang-tidy needs the board's target even when GCC normally selects it
/// through the driver name. Never pass dependency or object output options.
pub fn lint_flags(project: &Project, opts: &Options, source: &Path) -> Result<Vec<String>, String> {
    let name = source
        .strip_prefix(SOURCE_DIR)
        .ok()
        .and_then(|path| path.iter().next())
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("invalid firmware path {}", source.display()))?;
    let board = board(&project.root, name)?;
    let dir = Path::new(SOURCE_DIR).join(name);
    let mut flags = vec![format!("--target={}", board.triple)];
    flags.extend_from_slice(&board.cflags);
    compile_flags(&mut flags, project, &board, source, opts);
    flags.extend([format!("-I{LIBS_DIR}"), format!("-I{}", dir.display())]);
    flags.extend(project.generated.include_flags(&dir));
    flags.extend(project.compile_options(source).cloned());
    Ok(flags)
}

fn compile(
    project: &Project,
    board: &Board,
    source: &Path,
    object: &Path,
    include_flags: &[String],
    opts: &Options,
    commands: &mut builder::FirmwareCommands,
) -> Result<Vec<PathBuf>, String> {
    let depfile = object.with_extension("d");
    let mut cmd = board.driver(Lang::of(source) == Some(Lang::Cpp));
    compile_flags(&mut cmd, project, board, source, opts);
    let assembly = source.extension().is_some_and(|ext| ext == "s");
    // Clang's integrated assembler has no GNU as --MD. Rebuild raw assembly
    // so edits to .include files cannot leave stale objects.
    let raw_clang = assembly && board.toolchain == Toolchain::Clang;
    if assembly && !raw_clang {
        cmd.extend([
            "-Xassembler".into(),
            "--MD".into(),
            "-Xassembler".into(),
            path_string(&depfile),
        ]);
    } else if !assembly {
        cmd.extend([
            "-MMD".into(),
            "-MP".into(),
            "-MF".into(),
            path_string(&depfile),
        ]);
    }
    cmd.extend_from_slice(include_flags);
    cmd.extend(project.compile_options(source).cloned());
    cmd.extend([
        "-c".into(),
        path_string(source),
        "-o".into(),
        path_string(object),
    ]);
    commands.record(source, object, &cmd);
    if raw_clang {
        opts.explain_rebuild(object, "raw assembly has no dependency file");
        ui::status("Compiling", &source.display().to_string());
        builder::run_step(object, &[], &cmd, opts, builder::Step::Compile)?;
        return Ok(Vec::new());
    }
    let additional = std::slice::from_ref(&depfile);
    match depfile::read(&depfile) {
        Ok(inputs)
            if builder::Freshness::default().compiler_up_to_date(
                opts,
                object,
                additional,
                &cmd,
                &inputs,
                &[],
            ) =>
        {
            return Ok(inputs);
        }
        Err(_) => opts.explain_rebuild(object, "missing or unreadable dependency file"),
        _ => {}
    }
    ui::status("Compiling", &source.display().to_string());
    builder::run_step(object, additional, &cmd, opts, builder::Step::Compile)?;
    depfile::read(&depfile).map_err(|e| format!("cannot read {}: {e}", depfile.display()))
}

fn is_source(path: &Path) -> bool {
    matches!(Lang::of(path), Some(Lang::C | Lang::Cpp))
        || path.extension().is_some_and(|ext| ext == "s" || ext == "S")
}

fn write_if_changed(path: &Path, contents: &str) -> Result<(), String> {
    generated::write_if_changed(path, contents)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

fn path_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}
