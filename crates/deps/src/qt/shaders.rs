//! Bake the shader sources owned by a component and embed their Qt shader packs.

use super::{QmlModule, rcc_step};
use crate::codegen::{Context, Plan, Role, Stage, Step, Tool};
use easypp_core::process;
use easypp_core::source::{include_target, include_tokens};
use quick_xml::escape::escape;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub(crate) struct Input {
    source: PathBuf,
    relative: PathBuf,
}

pub(crate) fn discover(base: &Path, files: &[PathBuf]) -> Vec<Input> {
    let shaders = base.join("shaders");
    files
        .iter()
        .filter(|file| {
            matches!(
                file.extension().and_then(|ext| ext.to_str()),
                Some("vert" | "frag" | "comp")
            )
        })
        .filter_map(|file| {
            let relative = file.strip_prefix(&shaders).ok()?;
            Some(Input {
                source: file.clone(),
                relative: relative.with_added_extension("qsb"),
            })
        })
        .collect()
}

pub(crate) fn plan(plan: &mut Plan, inputs: &[Input], module: Option<&QmlModule>, ctx: &Context) {
    if inputs.is_empty() {
        return;
    }
    let prefix = module.map_or_else(
        || "/shaders".to_owned(),
        |module| format!("/qt/qml/{}/shaders", module.uri.replace('.', "/")),
    );
    let mut contents = format!("<RCC><qresource prefix=\"{}\">\n", escape(&prefix));
    let mut packs = Vec::new();
    let optimize = ctx.release && process::in_path("spirv-opt");
    let output_root = ctx.gen_dir.join("shaders");
    for input in inputs {
        let output = output_root.join(&input.relative);
        let depfile = output.with_added_extension("d");
        let extension = input.source.extension().and_then(|ext| ext.to_str());
        let glsl = if extension == Some("comp") {
            "310es,430"
        } else {
            "100es,120,150"
        };
        let mut step = Step::new("qsb", ctx.tools.path(Tool::Qsb), &input.source, &output)
            .dependencies(shader_dependencies(&input.source))
            .args(["--glsl", glsl, "--hlsl", "50", "--msl", "12"]);
        if extension == Some("vert") {
            step = step.arg("-b");
        }
        if optimize {
            step = step.arg("-O");
        } else if !ctx.release {
            step = step.arg("-g");
        }
        plan.push(
            step.arg("--depfile")
                .arg(&depfile)
                .arg("-o")
                .arg(&output)
                .arg(&input.source)
                .writes_depfile(depfile),
        );
        let relative = input.relative.to_string_lossy();
        let _ = writeln!(
            contents,
            "  <file alias=\"{}\">shaders/{}</file>",
            escape(relative.as_ref()),
            escape(relative.as_ref()),
        );
        packs.push(output);
    }
    contents.push_str("</qresource></RCC>\n");
    let manifest = ctx.gen_dir.join("easypp_shaders.qrc");
    plan.write(manifest.clone(), contents, Role::Other);
    let id = super::component_identifier(ctx.gen_dir);
    plan.push(
        rcc_step(
            ctx,
            "rcc (shaders)",
            format!("easypp_shaders_{id}"),
            &manifest,
            &ctx.gen_dir.join("qrc_easypp_shaders.cpp"),
            packs,
        )
        .stage(Stage::Bundle),
    );
}

fn shader_dependencies(source: &Path) -> Vec<PathBuf> {
    // qsb's depfile can omit files included from inside another shader include.
    let mut pending = vec![source.to_owned()];
    let mut visited = BTreeSet::new();
    while let Some(path) = pending.pop() {
        let Ok(path) = path.canonicalize() else {
            continue;
        };
        if !visited.insert(path.clone()) {
            continue;
        }
        if let (Some(dir), Ok(text)) = (path.parent(), fs::read_to_string(&path)) {
            pending.extend(
                include_tokens(&text)
                    .iter()
                    .map(|token| dir.join(include_target(token).0)),
            );
        }
    }
    visited.into_iter().collect()
}
