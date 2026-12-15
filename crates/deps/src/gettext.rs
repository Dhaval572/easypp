//! Compile project-owned PO catalogs into the standard locale directory.

use crate::codegen::{Need, Step, Tool, Tools};
use easypp_core::layout;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub struct Catalog {
    source: PathBuf,
    destination: PathBuf,
}

impl Catalog {
    pub fn source(&self) -> &Path {
        &self.source
    }

    pub fn destination(&self) -> &Path {
        &self.destination
    }

    pub fn step(&self, share: &Path, tools: &Tools) -> Step {
        command(
            tools.path(Tool::Msgfmt),
            &self.source,
            &share.join(&self.destination),
        )
    }
}

pub fn command(program: &Path, input: &Path, output: &Path) -> Step {
    Step::new(Tool::Msgfmt.name(), program, input, output)
        .arg("-o")
        .arg(output)
        .arg("--")
        .arg(input)
}

pub fn discover() -> Result<Vec<Catalog>, String> {
    let po = Path::new("po");
    let mut catalogs = Vec::new();
    for source in layout::walk(po) {
        if source.extension().is_none_or(|ext| ext != "po") {
            continue;
        }
        let relative = source.strip_prefix(po).unwrap();
        let mut parts = relative.components();
        let Some(locale) = parts.next() else {
            continue;
        };
        if relative.components().count() != 2 {
            return Err(format!(
                "{} should be in po/<locale>/<domain>.po",
                source.display()
            ));
        }
        let destination = Path::new("locale")
            .join(locale)
            .join("LC_MESSAGES")
            .join(relative.file_name().unwrap())
            .with_extension("mo");
        catalogs.push(Catalog {
            source,
            destination,
        });
    }
    Ok(catalogs)
}

pub fn needs(catalogs: &[Catalog]) -> Option<Need> {
    (!catalogs.is_empty()).then(|| Need::new(Tool::Msgfmt, "gettext catalogs"))
}
