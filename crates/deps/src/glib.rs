//! GLib resource discovery and generation.

use crate::codegen::Step;
use crate::system::{SysDep, System};
use easypp_core::{depfile, process};
use std::fs;
use std::path::{Path, PathBuf};

pub const TOOL: &str = "glib-compile-resources";

pub fn symbol(component: &str, index: usize) -> String {
    let component = component.replace(|c: char| !c.is_ascii_alphanumeric(), "_");
    format!("easypp_{component}_gresource_{index}")
}

pub fn arguments<'a>(
    symbol: &'a str,
    directory: &'a str,
    output: &'a str,
    depfile: &'a str,
    input: &'a str,
) -> [&'a str; 10] {
    [
        "--generate-source",
        "--c-name",
        symbol,
        "--sourcedir",
        directory,
        "--target",
        output,
        "--dependency-file",
        depfile,
        input,
    ]
}

pub fn manifests(files: &[PathBuf]) -> Vec<PathBuf> {
    files
        .iter()
        .filter(|path| path.to_string_lossy().ends_with(".gresource.xml"))
        .cloned()
        .collect()
}

pub fn dependency(manifests: &[PathBuf], system: &System) -> Result<Option<SysDep>, String> {
    if manifests.is_empty() {
        return Ok(None);
    }
    if !process::in_path(TOOL) {
        return Err(
            "GResource manifests need glib-compile-resources (install GLib development tools)"
                .into(),
        );
    }
    system
        .package("gio-2.0")
        .map(Some)
        .ok_or_else(|| "GResource manifests need GIO development headers".into())
}

/// GLib resources, like Qt resources, register themselves at program startup.
pub fn plan(manifests: &[PathBuf], dir: &Path) -> Vec<Step> {
    let mut steps = Vec::new();
    for (i, manifest) in manifests.iter().enumerate() {
        let output = dir.join(format!("gresource_{i}.c"));
        let depfile = output.with_extension("d");
        let mut inputs = vec![manifest.clone()];
        if let Ok(text) = fs::read_to_string(&depfile) {
            inputs.extend(depfile::paths(&text));
        }
        let mut cmd = vec![TOOL.to_owned()];
        cmd.extend(
            arguments(
                &symbol(&dir.to_string_lossy(), i),
                &manifest.parent().unwrap().to_string_lossy(),
                &output.to_string_lossy(),
                &depfile.to_string_lossy(),
                &manifest.to_string_lossy(),
            )
            .into_iter()
            .map(str::to_owned),
        );
        steps.push(Step {
            tool: TOOL,
            stdout: false,
            track_auxiliary: false,
            input: manifest.clone(),
            output,
            cmd,
            inputs,
            additional_outputs: vec![depfile],
        });
    }
    steps
}
