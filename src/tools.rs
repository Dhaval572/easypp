//! `easypp fmt` (clang-format) and `easypp lint` (clang-tidy), with defaults
//! chosen for students. A project's own `.clang-format` / `.clang-tidy`
//! always win; `easypp new` writes both files with these defaults, so the
//! editor (clangd) formats and lints exactly like the commands do.

use easypp_build::{builder, project::Project};
use easypp_core::{
    layout::{BIN_DIR, LIBS_DIR, TESTS_DIR, walk_all},
    options::Options,
    parallel, process,
    source::Lang,
    ui,
};
use easypp_deps::qt;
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
const TIDY_HEADERS: &str = "src/(libs|bin|tests)/";

/// The `.clang-tidy` file `easypp new` writes.
pub fn tidy_file() -> String {
    format!("Checks: '{TIDY_CHECKS}'\nHeaderFilterRegex: '{TIDY_HEADERS}'\n")
}

/// Keeps the warnings located in the project's own files (with their notes and
/// code excerpts). The static analyzer can follow a path from the project's
/// code into a system or third-party header and report it there; that is not
/// something the student can fix.
fn own_warnings(output: &str) -> (String, usize) {
    let is_header = |line: &str| line.contains(": warning: ") || line.contains(": error: ");
    let is_own = |line: &str| {
        ["src/libs/", "src/bin/", "src/tests/"]
            .iter()
            .any(|p| line.starts_with(p))
    };
    let mut kept = String::new();
    let mut count = 0;
    let mut keeping = false;
    for line in output.lines() {
        if is_header(line) {
            keeping = is_own(line);
            count += usize::from(keeping);
        }
        if keeping {
            kept.push_str(line);
            kept.push('\n');
        }
    }
    (kept, count)
}

/// The project's own C/C++ files (not third-party, not generated).
fn own_files(root: &Path, sources_only: bool) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for dir in [LIBS_DIR, BIN_DIR, TESTS_DIR] {
        walk_all(&root.join(dir), |path, _| {
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
            let source = Lang::of(&path).is_some();
            let header = matches!(
                ext,
                "h" | "hh" | "hpp" | "hxx" | "inl" | "ipp" | "tpp" | "cuh"
            );
            if source || (!sources_only && header) {
                out.push(path.strip_prefix(root).unwrap_or(&path).to_path_buf());
            }
        });
    }
    out.sort();
    out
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
    let files = own_files(root, false);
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

    let mut files = own_files(&project.root, true);
    files.retain(|file| Lang::of(file) != Some(Lang::Cuda));
    let config = if project.root.join(".clang-tidy").exists() {
        None
    } else {
        Some(format!(
            "{{Checks: '{TIDY_CHECKS}', HeaderFilterRegex: '{TIDY_HEADERS}'}}"
        ))
    };

    let warnings = Mutex::new(0usize);
    let error: Mutex<Option<String>> = Mutex::new(None);
    parallel::for_each(files.iter(), opts.jobs, |file| {
        ui::status("Linting", &file.display().to_string());
        let mut command = opts.build_command("clang-tidy");
        command
            .current_dir(&project.root)
            .args(["-p", ".", "--quiet"]);
        if let Some(config) = &config {
            command.arg(format!("--config={config}"));
        }
        match command.arg(file).output() {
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
                let (text, count) = own_warnings(&String::from_utf8_lossy(&out.stdout));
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
    fn keeps_only_warnings_in_project_files() {
        let output = "src/libs/a/a.cpp:3:5: warning: bad thing [check]\n    int x;\n    ^\n\
                      /usr/include/boost/x.hpp:9:1: warning: analyzer path [clang-analyzer-x]\n    y;\n\
                      src/libs/a/a.cpp:8:1: note: called from here\n\
                      src/thirdparty/z/z.c:1:1: warning: theirs [check]\n";
        let (text, count) = own_warnings(output);
        assert_eq!(count, 1);
        assert!(
            text.contains("bad thing")
                && !text.contains("analyzer path")
                && !text.contains("theirs")
        );
    }
}
