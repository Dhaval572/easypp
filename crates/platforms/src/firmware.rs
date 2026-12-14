//! Board-specific builds for bare-metal firmware.
mod board;

pub use board::{Board, Origin, Output, Run};
use easypp_build::builder;
use easypp_core::{
    cross, depfile, generated,
    layout::{BUILD_DIR, LIBS_DIR},
    options::Options,
    source::Lang,
    ui,
};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

pub const SOURCE_DIR: &str = "src/firmware";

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

pub fn build(opts: &Options) -> Result<(), String> {
    for name in boards(opts)? {
        build_board(&board(Path::new(""), &name)?, opts)?;
    }
    Ok(())
}

pub fn run(opts: &mut Options) -> Result<ExitCode, String> {
    let boards = boards(opts)?;
    let [board] = boards.as_slice() else {
        return Err("select a firmware image with easypp run --board BOARD".into());
    };
    let board = self::board(Path::new(""), board)?;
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
    let mut command = match method {
        Run::Qemu(args) => {
            let mut command = cross::system_command(&args[0]);
            command
                .args(&args[1..])
                .args([
                    "-display",
                    "none",
                    "-serial",
                    "stdio",
                    "-monitor",
                    "none",
                    "-no-reboot",
                    "-kernel",
                ])
                .arg(image_path(&board, opts));
            command
        }
        Run::Command(args) => {
            let mut command = Command::new(&args[0]);
            for arg in &args[1..] {
                command.arg(board.expand(arg, &image_path(&board, opts))?);
            }
            command
        }
    };
    let program = command.get_program().to_string_lossy().into_owned();
    let image = build_board(&board, opts)?;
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
    let boards: Vec<_> = entries(root)?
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

fn build_board(board: &Board, opts: &Options) -> Result<PathBuf, String> {
    let source = Path::new(SOURCE_DIR).join(&board.name);
    let image = image_path(board, opts);
    let output = image.parent().unwrap().to_path_buf();
    let mut sources = Vec::new();
    collect_sources(&source, &mut sources)?;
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
    let root = std::env::current_dir().map_err(|e| e.to_string())?;
    let mut index = 0;
    while index < sources.len() {
        let src = &sources[index];
        let relative = src.strip_prefix(&output).unwrap_or(src);
        let mut name = relative.as_os_str().to_owned();
        name.push(".o");
        let object = output.join("obj").join(name);
        let dependencies = compile(board, src, &object, &source, opts)?;
        objects.push(object);
        for header in dependencies {
            let header = header.strip_prefix(&root).unwrap_or(&header);
            if let Ok(relative) = header.strip_prefix(libs)
                && let Some(name) = relative.iter().next()
                && seen.insert(name.to_owned())
            {
                let dir = libs.join(name);
                if dir.is_dir() {
                    collect_sources(&dir, &mut sources)?;
                }
            }
        }
        index += 1;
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
    board: &Board,
    source: &Path,
    object: &Path,
    board_source: &Path,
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
    cmd.extend([
        "-I".into(),
        LIBS_DIR.into(),
        "-I".into(),
        path_string(board_source),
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

fn entries(path: &Path) -> Result<Vec<PathBuf>, String> {
    let mut files = fs::read_dir(path)
        .and_then(|entries| {
            entries
                .map(|entry| entry.map(|entry| entry.path()))
                .collect::<std::io::Result<Vec<_>>>()
        })
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    files.retain(|file| !file.file_name().unwrap().to_string_lossy().starts_with('.'));
    files.sort();
    Ok(files)
}

fn collect_sources(path: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    for entry in entries(path)? {
        if fs::symlink_metadata(&entry).is_ok_and(|meta| meta.is_dir()) {
            collect_sources(&entry, out)?;
        } else if matches!(Lang::of(&entry), Some(Lang::C | Lang::Cpp))
            || entry
                .extension()
                .is_some_and(|ext| ext == "s" || ext == "S")
        {
            out.push(entry);
        }
    }
    Ok(())
}

fn write_if_changed(path: &Path, contents: &str) -> Result<(), String> {
    generated::write_if_changed(path, contents)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

fn path_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}
