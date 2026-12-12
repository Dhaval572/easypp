//! GLib resource discovery and generation.

use crate::codegen::{Context, Plan, Role, Stage, Step, Tool, arg};
use easypp_core::depfile;
use std::fs;
use std::path::PathBuf;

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

/// GLib resources, like Qt resources, register themselves at program startup.
pub fn plan(plan: &mut Plan, manifests: &[PathBuf], ctx: &Context) {
    let dir = ctx.gen_dir;
    for (i, manifest) in manifests.iter().enumerate() {
        let output = dir.join(format!("gresource_{i}.c"));
        let depfile = output.with_extension("d");
        let listed = fs::read_to_string(&depfile)
            .map(|text| depfile::paths(&text))
            .unwrap_or_default();
        let symbol = symbol(&dir.to_string_lossy(), i);
        let [source_dir, target, dependency_file, input] =
            [manifest.parent().unwrap(), &output, &depfile, manifest].map(arg);
        let arguments = arguments(&symbol, &source_dir, &target, &dependency_file, &input);
        let program = ctx.tools.path(Tool::GlibCompileResources);
        plan.push(
            Step::new(TOOL, program, manifest, &output)
                .stage(Stage::Generate)
                .role(Role::Resource)
                .args(arguments)
                .dependencies(std::iter::once(manifest.clone()).chain(listed))
                .also_writes(depfile),
        );
    }
}
