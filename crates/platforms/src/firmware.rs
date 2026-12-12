//! Board-specific builds for bare-metal firmware.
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
use std::process::ExitCode;

pub const BOARD: &str = "mps2-an385";
pub const SOURCE_DIR: &str = "src/firmware";
const CPU: [&str; 2] = ["-mcpu=cortex-m3", "-mthumb"];

pub fn build(opts: &Options) -> Result<(), String> {
    for board in boards(opts)? {
        build_board(&board, opts)?;
    }
    Ok(())
}

pub fn run(opts: &mut Options) -> Result<ExitCode, String> {
    let boards = boards(opts)?;
    let [board] = boards.as_slice() else {
        return Err("select a firmware image with easypp run --board BOARD".into());
    };
    let image = build_board(board, opts)?;
    opts.release_project();
    ui::status("Running", &image.display().to_string());
    let status = cross::system_command("qemu-system-arm")
        .args([
            "-machine",
            board,
            "-display",
            "none",
            "-serial",
            "stdio",
            "-monitor",
            "none",
            "-no-reboot",
            "-kernel",
        ])
        .arg(image)
        .status()
        .map_err(|e| format!("cannot run qemu-system-arm: {e}"))?;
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
            "add a board directory such as {SOURCE_DIR}/{BOARD}"
        ));
    }
    Ok(boards)
}

fn build_board(board: &str, opts: &Options) -> Result<PathBuf, String> {
    if board != BOARD {
        return Err(format!(
            "unknown firmware board '{board}'; supported board: {BOARD}"
        ));
    }
    let source = Path::new(SOURCE_DIR).join(board);
    let output = Path::new(BUILD_DIR)
        .join("firmware")
        .join(board)
        .join(opts.profile());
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
        let default = output.join("startup.c");
        write_if_changed(&default, include_str!("firmware/mps2-an385-startup.c"))?;
        sources.push(default);
    }
    let linker = startup.join("link.ld");
    let linker = if linker.is_file() {
        linker
    } else {
        let generated = output.join("link.ld");
        write_if_changed(&generated, include_str!("firmware/mps2-an385.ld"))?;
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
        let dependencies = compile(src, &object, &source, opts)?;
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

    let image = output.join("firmware.elf");
    let mut cmd: Vec<String> = ["arm-none-eabi-gcc", "-nostdlib", "-Wl,--gc-sections"]
        .into_iter()
        .chain(CPU)
        .map(str::to_owned)
        .collect();
    cmd.extend(["-T".into(), path_string(&linker)]);
    cmd.extend(objects.iter().map(|path| path_string(path)));
    cmd.extend(["-lgcc".into(), "-o".into(), path_string(&image)]);
    objects.push(linker);
    if !builder::up_to_date(&image, &cmd, &objects) {
        ui::status("Linking", &image.display().to_string());
        builder::run_step(&image, &[], &cmd, opts, builder::Step::Link(None))?;
    }
    ui::status("Built", &image.display().to_string());
    Ok(image)
}

fn compile(
    source: &Path,
    object: &Path,
    board_source: &Path,
    opts: &Options,
) -> Result<Vec<PathBuf>, String> {
    let depfile = object.with_extension("d");
    let cpp = Lang::of(source) == Some(Lang::Cpp);
    let mut cmd = vec![
        if cpp {
            "arm-none-eabi-g++"
        } else {
            "arm-none-eabi-gcc"
        }
        .to_owned(),
    ];
    cmd.extend(CPU.map(str::to_owned));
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
