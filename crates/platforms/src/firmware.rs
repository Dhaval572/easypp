//! Board-specific builds for bare-metal firmware.
mod board;

pub use board::{Board, Origin, Output, Run};
use easypp_build::{builder, project::Project};
use easypp_core::{
    depfile, generated,
    layout::{BUILD_DIR, LIBS_DIR},
    options::Options,
    source::Lang,
    ui,
};
use std::collections::{BTreeSet, VecDeque};
use std::fs;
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
    Path::new(BUILD_DIR)
        .join("firmware")
        .join(&board.name)
        .join(opts.profile())
        .join("firmware.elf")
}

pub fn built_in_boards() -> impl Iterator<Item = &'static str> {
    board::built_in()
}

pub fn build(project: &Project, opts: &Options) -> Result<(), String> {
    for name in boards(opts)? {
        build_board(project, &board(&project.root, &name)?, opts)?;
    }
    Ok(())
}

pub fn run(project: &Project, opts: &mut Options) -> Result<ExitCode, String> {
    let boards = boards(opts)?;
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
    let image = image_path(&board, opts);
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
    let image = build_board(project, &board, opts)?;
    opts.release_project();
    ui::status("Running", &image.display().to_string());
    let status = command
        .status()
        .map_err(|e| format!("cannot run {program}: {e}"))?;
    Ok(if status.success() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn boards(opts: &Options) -> Result<Vec<String>, String> {
    if let Some(board) = &opts.board {
        return Ok(vec![board.clone()]);
    }
    let root = Path::new(SOURCE_DIR);
    let boards: Vec<_> = crate::entries(root)?
        .into_iter()
        .filter(|path| path.is_dir())
        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    if boards.is_empty() {
        return Err(format!(
            "add a board directory such as {SOURCE_DIR}/{}",
            board::built_in().next().unwrap_or("my-board")
        ));
    }
    Ok(boards)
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
    if startup.exists() && !sources.iter().any(|path| path.starts_with(&startup)) {
        return Err(format!(
            "{} needs a C, C++ or assembly startup source",
            startup.display()
        ));
    }
    if sources.iter().all(|path| path.starts_with(&startup)) {
        return Err(format!("no application sources in {}", source.display()));
    }
    generated::ensure_directory(&output)
        .map_err(|e| format!("cannot create {}: {e}", output.display()))?;
    if !startup.exists() {
        let contents = board.startup.ok_or_else(|| {
            format!(
                "board '{}' has no default startup code; add a reset handler and vector table in {}",
                board.name,
                startup.display()
            )
        })?;
        let default = output.join("startup.c");
        write_if_changed(&default, contents)?;
        sources.push(default);
    }
    let linker = startup.join("link.ld");
    let linker = if linker.is_file() {
        linker
    } else {
        let contents = board.linker_script.ok_or_else(|| {
            format!(
                "board '{}' has no default linker script; add {}",
                board.name,
                linker.display()
            )
        })?;
        let generated = output.join("link.ld");
        write_if_changed(&generated, contents)?;
        generated
    };

    let libs = Path::new(LIBS_DIR);
    let mut seen = BTreeSet::new();
    let mut objects = Vec::new();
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
            let relative = src.strip_prefix(&output).unwrap_or(&src);
            let mut name = relative.as_os_str().to_owned();
            name.push(".o");
            let object = output.join("obj").join(name);
            let dependencies = compile(project, board, &src, &object, &flags, opts)?;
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

    let mut cmd = vec![
        board.tool("gcc"),
        "-nostdlib".into(),
        "-Wl,--gc-sections".into(),
    ];
    cmd.extend(board.cflags.iter().cloned());
    cmd.extend(["-T".into(), path_string(&linker)]);
    cmd.extend(objects.iter().map(|path| path_string(path)));
    cmd.extend(board.ldflags.iter().cloned());
    cmd.extend(["-lgcc".into(), "-o".into(), path_string(&image)]);
    objects.push(linker);
    if !builder::up_to_date(&image, &cmd, &objects) {
        ui::status("Linking", &image.display().to_string());
        builder::run_step(&image, &[], &cmd, opts, builder::Step::Link(None))?;
    }
    for format in &board.outputs {
        let converted = image.with_extension(format.extension());
        let cmd = vec![
            board.tool("objcopy"),
            "-O".into(),
            format.objcopy_format().into(),
            path_string(&image),
            path_string(&converted),
        ];
        if !builder::up_to_date(&converted, &cmd, std::slice::from_ref(&image)) {
            ui::status("Converting", &converted.display().to_string());
            builder::run_step(&converted, &[], &cmd, opts, builder::Step::Link(None))?;
        }
    }
    ui::status("Built", &image.display().to_string());
    Ok(image)
}

fn compile(
    project: &Project,
    board: &Board,
    source: &Path,
    object: &Path,
    include_flags: &[String],
    opts: &Options,
) -> Result<Vec<PathBuf>, String> {
    let depfile = object.with_extension("d");
    let cpp = Lang::of(source) == Some(Lang::Cpp);
    let mut cmd = vec![board.tool(if cpp { "g++" } else { "gcc" })];
    cmd.extend(board.cflags.iter().cloned());
    if cpp {
        cmd.extend(["-std=c++23", "-fno-exceptions", "-fno-rtti"].map(str::to_owned));
    }
    cmd.extend(
        [
            "-ffreestanding",
            "-ffunction-sections",
            "-fdata-sections",
            "-fno-unwind-tables",
            "-fno-asynchronous-unwind-tables",
            "-g",
            if opts.release { "-Os" } else { "-Og" },
        ]
        .map(str::to_owned),
    );
    if source.extension().is_some_and(|ext| ext == "s") {
        cmd.extend([
            "-Xassembler".into(),
            "--MD".into(),
            "-Xassembler".into(),
            path_string(&depfile),
        ]);
    } else {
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
    let dependencies = || fs::read_to_string(&depfile).map(|text| depfile::paths(&text));
    if let Ok(inputs) = dependencies()
        && builder::up_to_date(object, &cmd, &inputs)
    {
        return Ok(inputs);
    }
    ui::status("Compiling", &source.display().to_string());
    builder::run_step(
        object,
        std::slice::from_ref(&depfile),
        &cmd,
        opts,
        builder::Step::Compile,
    )?;
    dependencies().map_err(|e| format!("cannot read {}: {e}", depfile.display()))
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
