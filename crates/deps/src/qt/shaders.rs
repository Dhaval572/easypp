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
pub struct Input {
    source: PathBuf,
    relative: PathBuf,
}

impl Input {
    pub fn source(&self) -> &Path {
        &self.source
    }

    fn pack_path(&self, gen_dir: &Path) -> PathBuf {
        gen_dir.join("shaders").join(&self.relative)
    }

    pub fn bake(&self, tool: &Path, source: &Path, gen_dir: &Path, flags: &[&str]) -> Step {
        let output = self.pack_path(gen_dir);
        let depfile = output.with_added_extension("d");
        let extension = self.source.extension().and_then(|ext| ext.to_str());
        let glsl = if extension == Some("comp") {
            "310es,430"
        } else {
            "100es,120,150"
        };
        let mut step = Step::new(Tool::Qsb.name(), tool, source, &output)
            .args(["--glsl", glsl, "--hlsl", "50", "--msl", "12"]);
        if extension == Some("vert") {
            step = step.arg("-b");
        }
        step.args(flags)
            .arg("--depfile")
            .arg(&depfile)
            .arg("-o")
            .arg(&output)
            .arg(source)
            .writes_depfile(depfile)
    }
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

/// qsb writes one literal path per continuation line, including spaces in paths.
pub fn depfile_paths(contents: &str) -> Option<impl Iterator<Item = &Path>> {
    let (_, prerequisites) = contents.split_once(": \\\n  ")?;
    Some(prerequisites.split(" \\\n  ").map(Path::new))
}

pub(crate) fn plan(plan: &mut Plan, inputs: &[Input], module: Option<&QmlModule>, ctx: &Context) {
    if inputs.is_empty() {
        return;
    }
    let flags: &[_] = if !ctx.release {
        &["-g"]
    } else if process::in_path("spirv-opt") {
        &["-O"]
    } else {
        &[]
    };
    for input in inputs {
        plan.push(
            input
                .bake(
                    ctx.tools.path(Tool::Qsb),
                    input.source(),
                    ctx.gen_dir,
                    flags,
                )
                .dependencies(shader_dependencies(input.source())),
        );
    }
    let id = super::component_identifier(ctx.gen_dir);
    bundle(
        plan,
        inputs,
        module,
        ctx.tools.path(Tool::Rcc),
        &ctx.gen_dir.join("qrc_easypp_shaders.cpp"),
        format!("easypp_shaders_{id}"),
    );
}

pub fn bundle(
    plan: &mut Plan,
    inputs: &[Input],
    module: Option<&QmlModule>,
    rcc: &Path,
    output: &Path,
    name: String,
) {
    let gen_dir = output.parent().unwrap();
    let prefix = module.map_or_else(
        || "/shaders".to_owned(),
        |module| format!("/qt/qml/{}/shaders", module.uri.replace('.', "/")),
    );
    let mut contents = format!("<RCC><qresource prefix=\"{}\">\n", escape(&prefix));
    for input in inputs {
        let relative = input.relative.to_string_lossy();
        let _ = writeln!(
            contents,
            "  <file alias=\"{}\">shaders/{}</file>",
            escape(relative.as_ref()),
            escape(relative.as_ref()),
        );
    }
    contents.push_str("</qresource></RCC>\n");
    let manifest = gen_dir.join("easypp_shaders.qrc");
    plan.write(manifest.clone(), contents, Role::Other);
    let packs = inputs
        .iter()
        .map(|input| input.pack_path(gen_dir))
        .collect();
    plan.push(rcc_step(rcc, "rcc (shaders)", name, &manifest, output, packs).stage(Stage::Bundle));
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
