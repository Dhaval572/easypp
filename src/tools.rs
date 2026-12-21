//! `easypp fmt` (clang-format) and `easypp lint` (clang-tidy), with defaults
//! chosen for students. A project's own `.clang-format` / `.clang-tidy`
//! always win; `easypp new` writes both files with these defaults, so the
//! editor (clangd) formats and lints exactly like the commands do.

use easypp_build::{builder, project::Project};
use easypp_core::{
    layout::{FIRMWARE_DIR, KERNEL_DIR, PROJECT_DIRS, project_files},
    options::Options,
    parallel, process, project_config,
    source::Lang,
    ui,
};
use easypp_deps::qt;
use easypp_platforms::firmware;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// WebKit-like: four-space indent, function braces on their own line, braces
/// around every body (no dangling-statement bugs), 120 columns.
pub const FORMAT_STYLE: &str = "BasedOnStyle: WebKit
NamespaceIndentation: None
Cpp11BracedListStyle: true
ColumnLimit: 120
AllowShortFunctionsOnASingleLine: Inline
InsertBraces: true
";

/// Checks that find real bugs and wasted work, without style nagging.
pub const TIDY_CHECKS: &str = "-*,\
bugprone-*,-bugprone-easily-swappable-parameters,-bugprone-narrowing-conversions,\
-bugprone-implicit-widening-of-multiplication-result,-bugprone-signed-bitwise,\
clang-analyzer-*,\
performance-*,-performance-enum-size,\
modernize-use-nullptr,modernize-use-override,modernize-loop-convert,\
modernize-make-unique,modernize-make-shared,modernize-use-emplace,\
readability-container-size-empty,readability-redundant-string-cstr,\
readability-misleading-indentation,\
misc-redundant-expression,misc-unused-using-decls,\
cppcoreguidelines-slicing,cppcoreguidelines-pro-type-member-init";

/// Only the project's own headers are checked, not third-party or system ones.
fn tidy_headers() -> String {
    let dirs = PROJECT_DIRS.map(|dir| dir.replace('/', r"[/\\]"));
    format!(r"(^|[/\\])({})[/\\]", dirs.join("|"))
}

/// The `.clang-tidy` file `easypp new` writes.
pub fn tidy_file() -> String {
    format!(
        "Checks: '{TIDY_CHECKS}'\nHeaderFilterRegex: '{}'\n",
        tidy_headers()
    )
}

/// Parse clang's path:line:column prefix before converting diagnostics for
/// display. Unix filenames can contain arbitrary bytes and drive letters
/// on Windows contain a colon.
fn diagnostic_path(line: &[u8]) -> Option<&Path> {
    let end = line.iter().enumerate().position(|(i, &byte)| {
        byte == b':'
            && (line[i..].starts_with(b": warning: ") || line[i..].starts_with(b": error: "))
    })?;
    let mut name = &line[..end];
    for _ in 0..2 {
        let Some(colon) = name.iter().rposition(|&b| b == b':') else {
            break;
        };
        let number = &name[colon + 1..];
        if number.is_empty() || !number.iter().all(u8::is_ascii_digit) {
            break;
        }
        name = &name[..colon];
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Some(Path::new(std::ffi::OsStr::from_bytes(name)))
    }
    #[cfg(not(unix))]
    {
        std::str::from_utf8(name).ok().map(Path::new)
    }
}

/// Keeps the warnings located in the project's own files (with their notes and
/// code excerpts). The static analyzer can follow a path from the project's
/// code into a system or third-party header and report it there; that is not
/// something the student can fix.
fn own_warnings(root: &Path, files: &BTreeSet<PathBuf>, output: &[u8]) -> (String, usize) {
    let is_own = |path: &Path| {
        let path = path.strip_prefix(root).unwrap_or(path);
        let path = path.strip_prefix(".").unwrap_or(path);
        if files.contains(path) {
            return true;
        }
        // Clang preserves ".." in include paths. Resolve it through the
        // filesystem so an SDK symlink cannot masquerade as project code.
        if path.is_relative()
            && path
                .components()
                .any(|c| c == std::path::Component::ParentDir)
            && let Ok(real) = root.join(path).canonicalize()
            && let Ok(base) = root.canonicalize()
            && let Ok(relative) = real.strip_prefix(base)
        {
            return files.contains(relative);
        }
        false
    };
    let mut kept = String::new();
    let mut count = 0;
    let mut keeping = false;
    for line in output.split_inclusive(|&byte| byte == b'\n') {
        if let Some(location) = diagnostic_path(line) {
            keeping = is_own(location);
            count += usize::from(keeping);
        }
        if keeping {
            kept.push_str(&String::from_utf8_lossy(line));
        }
    }
    (kept, count)
}

fn own_files(
    root: &Path,
    exclude: &[project_config::SourcePattern],
) -> Result<BTreeSet<PathBuf>, String> {
    project_files(root, exclude)
        .collect::<Result<_, _>>()
        .map_err(|e| format!("cannot list project files: {e}"))
}

fn tool(name: &str) -> Result<(), String> {
    if process::in_path(name) {
        Ok(())
    } else {
        Err(format!(
            "`{name}` was not found; install clang-tools (it comes with LLVM)"
        ))
    }
}

/// `easypp fmt`: formats the project's files in place, or with `check` only
/// reports which ones are not formatted (for CI). Returns true if all is well.
pub fn format(root: &Path, opts: &Options, check: bool) -> Result<bool, String> {
    tool("clang-format")?;
    let files: Vec<_> = own_files(root, &project_config::read_exclusions(root)?)?
        .into_iter()
        .filter(|path| {
            Lang::of(path).is_some()
                || matches!(
                    path.extension().and_then(|e| e.to_str()),
                    Some("h" | "hh" | "hpp" | "hxx" | "inl" | "ipp" | "tpp" | "cuh")
                )
        })
        .collect();
    if files.is_empty() {
        return Ok(true);
    }
    let style = if root.join(".clang-format").exists() || root.join("_clang-format").exists() {
        "file".to_string()
    } else {
        format!("{{{}}}", FORMAT_STYLE.trim().replace('\n', ", "))
    };

    let mut before = Vec::new();
    let mut command = opts.build_command("clang-format");
    command.current_dir(root).arg(format!("--style={style}"));
    if check {
        command.args(["--dry-run", "--Werror"]);
    } else {
        before.extend(files.iter().map(|f| fs::read_to_string(root.join(f)).ok()));
        command.arg("-i");
    }
    let output = command
        .args(&files)
        .output()
        .map_err(|e| format!("cannot run clang-format: {e}"))?;

    if check {
        if output.status.success() {
            ui::status("Formatted", &format!("all {} files already", files.len()));
            return Ok(true);
        }
        // clang-format prints every offending line; a list of files is enough.
        let stderr = String::from_utf8_lossy(&output.stderr);
        let mut bad: Vec<&str> = stderr
            .lines()
            .filter_map(|l| l.split(':').next())
            .filter(|f| files.iter().any(|g| g.to_str() == Some(*f)))
            .collect();
        bad.dedup();
        for file in &bad {
            eprintln!("  not formatted: {file}");
        }
        if !bad.is_empty() {
            ui::help("run `easypp fmt` to format them");
            return Ok(false);
        }
    }
    if !output.status.success() {
        eprint!("{}", String::from_utf8_lossy(&output.stderr));
        return Err("clang-format failed".into());
    }
    let changed = files
        .iter()
        .zip(&before)
        .filter(|(f, old)| fs::read_to_string(root.join(f)).ok() != **old)
        .count();
    ui::status(
        "Formatted",
        &format!("{changed} of {} files changed", files.len()),
    );
    Ok(true)
}

/// `easypp lint`: runs clang-tidy on every source file in parallel. Returns
/// true when there are no warnings.
pub fn lint(project: &Project, opts: &Options) -> Result<bool, String> {
    tool("clang-tidy")?;
    // clang-tidy reads the compile commands, and Qt sources need their
    // generated headers.
    let plan = builder::BuildPlan::new(project, opts);
    plan.generate()?;
    plan.write_compile_commands()?;

    let owned = own_files(&project.root, project.exclusions())?;
    let files: Vec<_> = owned
        .iter()
        .filter(|file| match Lang::of(file) {
            Some(Lang::C) => true,
            Some(Lang::Cpp) => !file.starts_with(KERNEL_DIR),
            _ => false,
        })
        .collect();
    #[cfg(target_os = "linux")]
    let kernel_headers = files
        .iter()
        .any(|file| file.starts_with(KERNEL_DIR))
        .then(|| easypp_platforms::kernel::lint_headers(opts));
    let config = if project.root.join(".clang-tidy").exists() {
        None
    } else {
        Some(format!(
            "{{Checks: '{TIDY_CHECKS}', HeaderFilterRegex: '{}'}}",
            tidy_headers()
        ))
    };

    let warnings = Mutex::new(0usize);
    let error: Mutex<Option<String>> = Mutex::new(None);
    parallel::for_each(files.iter().copied(), opts.jobs, |file| {
        ui::status("Linting", &file.display().to_string());
        let mut command = opts.build_command("clang-tidy");
        command.current_dir(&project.root).arg("--quiet");
        if let Some(config) = &config {
            command.arg(format!("--config={config}"));
        }
        // Platform sources have no host compile command. Supplying explicit
        // arguments also prevents clang-tidy borrowing a nearby host target.
        if file.starts_with(FIRMWARE_DIR) {
            match firmware::lint_flags(project, opts, file) {
                Ok(flags) => command.arg(file).arg("--").args(flags),
                Err(message) => {
                    *error.lock().unwrap() = Some(message);
                    return;
                }
            };
        } else if let Ok(relative) = file.strip_prefix(KERNEL_DIR) {
            command.arg(file).args([
                "--",
                "-std=gnu11",
                "-fms-extensions",
                "-D__KERNEL__",
                "-DMODULE",
            ]);
            #[cfg(target_os = "linux")]
            command.args(kernel_headers.iter().flatten());
            let Some(entry) = relative.iter().next().and_then(|part| part.to_str()) else {
                *error.lock().unwrap() = Some(format!("invalid module path {}", file.display()));
                return;
            };
            let component = Path::new(KERNEL_DIR).join(entry);
            let name = if component == *file {
                entry.strip_suffix(".c").unwrap_or(entry)
            } else {
                entry
            }
            .replace('-', "_");
            command.arg(format!(r#"-DKBUILD_MODNAME="{name}""#));
            command.arg(format!("-D__KBUILD_MODNAME=kmod_{name}"));
            command.args(project.generated.include_flags(&component));
        } else {
            command.args(["-p", "."]).arg(file);
        }
        match command.output() {
            Ok(out) if !out.status.success() => {
                eprint!(
                    "{}{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                );
                *error.lock().unwrap() = Some(format!(
                    "clang-tidy failed for {} ({})",
                    file.display(),
                    out.status
                ));
            }
            Ok(out) => {
                let (text, count) = own_warnings(&project.root, &owned, &out.stdout);
                if count > 0 {
                    eprint!("{text}");
                    *warnings.lock().unwrap() += count;
                }
            }
            Err(e) => *error.lock().unwrap() = Some(format!("cannot run clang-tidy: {e}")),
        }
    });
    if let Some(e) = error.into_inner().unwrap() {
        return Err(e);
    }
    let warnings = warnings.into_inner().unwrap();
    if warnings == 0 {
        ui::status("Linted", &format!("{} files, no warnings", files.len()));
    } else {
        ui::warn(&format!(
            "{warnings} lint warning(s) in {} files",
            files.len()
        ));
    }
    let qml_ok = lint_qml_modules(project, opts)?;
    Ok(warnings == 0 && qml_ok)
}

fn lint_qml_modules(project: &Project, opts: &Options) -> Result<bool, String> {
    let mut ok = true;
    for target in project.targets() {
        let Some(resources) = &target.build.codegen.qt.qml else {
            continue;
        };
        let Some(module) = &resources.module else {
            continue;
        };
        if !resources
            .files
            .iter()
            .any(|path| path.extension().is_some_and(|ext| ext == "qml"))
        {
            continue;
        }
        let lint = project
            .tools
            .find(easypp_deps::codegen::Tool::QmlLint)
            .ok_or("QML lint needs qmllint from Qt 6 declarative development tools")?;
        let typeinfo = builder::qml_typeinfo_path(opts, target);
        let staging = typeinfo.with_extension(format!("lint-{}", std::process::id()));
        fs::create_dir(&staging)
            .map_err(|e| format!("cannot create {}: {e}", staging.display()))?;
        let module_dir = staging.join(module.uri.replace('.', "/"));
        let result = (|| -> std::io::Result<_> {
            fs::create_dir_all(&module_dir)?;
            let mut qmldir = fs::read_to_string(&module.qmldir)?;
            let typeinfo_name = qt::QML_TYPEINFO;
            if !qmldir.lines().any(|line| {
                line.split_whitespace()
                    .take(2)
                    .eq(["typeinfo", typeinfo_name])
            }) {
                qmldir.push_str(&format!("\ntypeinfo {typeinfo_name}\n"));
            }
            fs::write(module_dir.join("qmldir"), qmldir)?;
            fs::copy(&typeinfo, module_dir.join(typeinfo_name))?;
            let mut files = Vec::new();
            for file in resources
                .files
                .iter()
                .filter(|file| **file != module.qmldir)
            {
                let copy = module_dir.join(file.strip_prefix(&resources.base).unwrap());
                fs::create_dir_all(copy.parent().unwrap())?;
                fs::copy(file, &copy)?;
                if file.extension().is_some_and(|ext| ext == "qml") {
                    files.push(copy);
                }
            }
            ui::status("Linting", &format!("QML in {}", target.name));
            opts.build_command(lint)
                .current_dir(&project.root)
                .args(["-E", "-W", "0", "-I"])
                .arg(&staging)
                .args(files)
                .output()
        })();
        let _ = fs::remove_dir_all(staging);
        let output = result.map_err(|e| format!("cannot lint QML in {}: {e}", target.name))?;
        for bytes in [&output.stdout, &output.stderr] {
            let messages = String::from_utf8_lossy(bytes);
            let absolute_module = project.root.join(&module_dir);
            let messages = messages.replace(
                &*absolute_module.to_string_lossy(),
                &resources.base.to_string_lossy(),
            );
            eprint!(
                "{}",
                messages.replace(
                    &*module_dir.to_string_lossy(),
                    &resources.base.to_string_lossy()
                )
            );
        }
        if !output.status.success() {
            ui::warn(&format!(
                "QML lint failed for {} ({})",
                target.name, output.status
            ));
            ok = false;
        }
    }
    Ok(ok)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_locations_keep_drive_letters_and_spaces() {
        let path = Path::new(r"C:\my project\src\libs\a\a.cpp");
        assert_eq!(
            diagnostic_path(br"C:\my project\src\libs\a\a.cpp:12:34: warning: issue [check]"),
            Some(path)
        );
        assert_eq!(
            diagnostic_path(br"C:\my project\src\libs\a\a.cpp:12: error: issue"),
            Some(path)
        );
    }

    #[test]
    fn keeps_platform_diagnostics_only_within_the_project() {
        let output = "/project/src/firmware/demo/reset.c:2:1: warning: board [check]\n\
                      /project/src/firmware/demo/board.h:1:1: note: defined here\n\
                      /other/src/firmware/demo/reset.c:2:1: warning: unrelated [check]\n\
                      ./src/kernel-module/demo.c:1:3: warning: module [check]\n\
                      src/kernel-module-extra/demo.c:1:3: warning: unrelated [check]\n";
        let files = BTreeSet::from([
            "src/firmware/demo/reset.c".into(),
            "src/kernel-module/demo.c".into(),
        ]);
        let (text, count) = own_warnings(Path::new("/project"), &files, output.as_bytes());
        assert_eq!(count, 2);
        assert!(text.contains("board [check]") && text.contains("defined here"));
        assert!(text.contains("module [check]") && !text.contains("unrelated"));
    }

    #[test]
    fn keeps_only_warnings_in_project_files() {
        let output = "src/libs/a/a.cpp:3:5: warning: bad thing [check]\n    int x;\n    ^\n\
                      /usr/include/boost/x.hpp:9:1: warning: analyzer path [clang-analyzer-x]\n    y;\n\
                      src/libs/a/a.cpp:8:1: note: called from here\n\
                      src/thirdparty/z/z.c:1:1: warning: theirs [check]\n";
        let files = BTreeSet::from(["src/libs/a/a.cpp".into()]);
        let (text, count) = own_warnings(Path::new("/project"), &files, output.as_bytes());
        assert_eq!(count, 1);
        assert!(
            text.contains("bad thing")
                && !text.contains("analyzer path")
                && !text.contains("theirs")
        );
    }
}
