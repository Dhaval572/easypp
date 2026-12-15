//! Bake the shader sources owned by a component and embed their Qt shader packs.

use super::Manifest;
use crate::codegen::{Context, Inputs, Plan, Step, Tool};
use easypp_core::process;
use easypp_core::source::{include_target, include_tokens};
use std::collections::BTreeSet;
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

pub(crate) fn plan(plan: &mut Plan, inputs: &Inputs, ctx: &Context) {
    let flags: &[_] = if !ctx.release {
        &["-g"]
    } else if process::in_path("spirv-opt") {
        &["-O"]
    } else {
        &[]
    };
    bundle(
        plan,
        inputs,
        ctx.gen_dir,
        &super::component_identifier(ctx.gen_dir),
        ctx.tools.path(Tool::Rcc),
        |input| {
            input
                .bake(
                    ctx.tools.path(Tool::Qsb),
                    input.source(),
                    ctx.gen_dir,
                    flags,
                )
                .dependencies(shader_dependencies(input.source()))
        },
    );
}

/// Plan the shader packs and the resource that embeds them as a single unit.
pub fn bundle(
    plan: &mut Plan,
    component: &Inputs,
    gen_dir: &Path,
    id: &str,
    rcc: &Path,
    bake: impl Fn(&Input) -> Step,
) {
    let output = gen_dir.join("qrc_easypp_shaders.cpp");
    let name = format!("easypp_shaders_{id}");
    let module = component.qt.qml_module();
    let prefix = module.map_or_else(
        || "/shaders".to_owned(),
        |module| format!("/qt/qml/{}/shaders", module.uri.replace('.', "/")),
    );
    let mut manifest = Manifest::new(gen_dir.join("easypp_shaders.qrc"), &prefix);
    for input in &component.shaders {
        let pack = &plan.push(bake(input)).output;
        let relative = input.relative.to_string_lossy();
        manifest.add(&relative, &format!("shaders/{relative}"), pack.clone());
    }
    manifest.compile(plan, rcc, "rcc (shaders)", name, &output);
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
