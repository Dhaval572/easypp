//! `easypp new`: writes the standard layout with a tiny example.

use easypp_core::{generated, layout, project_config};
use include_dir::{Dir, include_dir};
use std::io::ErrorKind;
use std::path::Path;
use tera::{Context, Tera};

static DEFAULT: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/project-templates/default");

/// Examples may need a board, SDK or guest before their programs can run.
pub fn next_step(dir: &Path) -> String {
    let readme = dir.join("README.md");
    let setup = !dir.join(layout::BIN_DIR).is_dir()
        || dir.join(layout::KERNEL_DIR).is_dir()
        || dir.join(layout::FIRMWARE_DIR).is_dir()
        || dir.join(project_config::FILE).is_file();
    if setup && readme.is_file() {
        format!("See {} for setup and build instructions.", readme.display())
    } else if setup {
        format!(
            "Inspect the targets in {} with `easypp info`.",
            dir.display()
        )
    } else {
        format!("cd {} && easypp run", dir.display())
    }
}

/// Creates `dir` with the standard layout. Fails if `dir` already exists.
pub fn new_project(dir: &Path) -> Result<(), String> {
    match generated::create_directory(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            return Err(format!("'{}' already exists", dir.display()));
        }
        Err(error) => return Err(format!("cannot create {}: {error}", dir.display())),
    }
    write_layout(dir)
}

/// Adds the standard layout to an existing folder that has no `src/` yet.
pub fn init(dir: &Path) -> Result<(), String> {
    match generated::create_directory(&dir.join("src")) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            return Err(
                "src/ already exists here. Run easypp build to use the existing project".into(),
            );
        }
        Err(error) => return Err(format!("cannot create src/: {error}")),
    }
    write_layout(dir)
}

fn write_layout(dir: &Path) -> Result<(), String> {
    let mut files = Vec::new();
    collect_templates(&DEFAULT, &mut files)?;
    files.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
    let mut templates = Tera::default();
    templates
        .add_raw_templates(files.iter().map(|(name, source)| (name, *source)))
        .map_err(|error| format!("cannot load project templates: {error:#}"))?;

    let context = context(
        dir.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("hello"),
    );
    for (name, _) in files {
        let content = templates
            .render(&name, &context)
            .map_err(|error| format!("cannot render {name}: {error:#}"))?;
        let path = dir.join(name);
        let parent = path.parent().unwrap_or(dir);
        generated::ensure_directory(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        match generated::publish(&path, &content, false) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(format!("cannot write {}: {error}", path.display())),
        }
    }
    Ok(())
}

pub(crate) fn context(project_name: &str) -> Context {
    let mut context = Context::new();
    context.insert("project_name", project_name);
    context.insert("clang_format", crate::tools::FORMAT_STYLE);
    context.insert("clang_tidy", &crate::tools::tidy_file());
    context
}

fn collect_templates<'a>(
    dir: &'a Dir<'_>,
    files: &mut Vec<(String, &'a str)>,
) -> Result<(), String> {
    for file in dir.files() {
        let path = file.path();
        let name = path
            .to_str()
            .ok_or_else(|| format!("invalid project template path {}", path.display()))?
            .replace('\\', "/");
        let source = file
            .contents_utf8()
            .ok_or_else(|| format!("project template {name} must be UTF-8"))?;
        files.push((name, source));
    }
    for child in dir.dirs() {
        collect_templates(child, files)?;
    }
    Ok(())
}
