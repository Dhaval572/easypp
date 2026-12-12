//! Compile project-owned PO catalogs into the standard locale directory.

use crate::codegen::Step;
use easypp_core::{layout, process};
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

    pub fn step(&self, share: &Path) -> Step {
        let output = share.join(&self.destination);
        Step {
            tool: "msgfmt",
            input: self.source.clone(),
            inputs: vec![self.source.clone()],
            cmd: vec![
                "msgfmt".into(),
                "-o".into(),
                output.to_string_lossy().into_owned(),
                "--".into(),
                self.source.to_string_lossy().into_owned(),
            ],
            stdout: false,
            track_auxiliary: false,
            output,
            additional_outputs: vec![],
        }
    }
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
    if !catalogs.is_empty() && !process::in_path("msgfmt") {
        return Err("gettext catalogs need msgfmt from the gettext tools".into());
    }
    Ok(catalogs)
}
