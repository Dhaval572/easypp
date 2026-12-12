//! Flex and Bison sources discovered inside a library or executable folder.

use crate::codegen::Step;
use easypp_core::{process, source::Lang};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub const C_FLAGS: &[&str] = &[
    "-std=gnu17",
    "-Wno-unused-function",
    "-Wno-unused-but-set-variable",
    "-Wno-error",
];
pub const CPP_FLAGS: &[&str] = &["-Wno-error"];

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Generator {
    Flex,
    Bison,
}

impl Generator {
    pub fn from_path(path: &Path) -> Option<Self> {
        match path.extension()?.to_str()? {
            "l" | "ll" | "lpp" => Some(Self::Flex),
            "y" | "yy" | "ypp" => Some(Self::Bison),
            _ => None,
        }
    }

    pub fn tool(self) -> &'static str {
        match self {
            Self::Flex => "flex",
            Self::Bison => "bison",
        }
    }
}

#[derive(Debug)]
pub struct Input {
    pub path: PathBuf,
    pub generator: Generator,
    pub lang: Lang,
    stem: String,
}

impl Input {
    pub fn source_name(&self) -> String {
        let kind = match self.generator {
            Generator::Flex => "lex",
            Generator::Bison => "tab",
        };
        let extension = if self.lang == Lang::Cpp { "cpp" } else { "c" };
        format!("{}.{kind}.{extension}", self.stem)
    }

    pub fn header_name(&self) -> Option<String> {
        let extension = if self.lang == Lang::Cpp { "hpp" } else { "h" };
        (self.generator == Generator::Bison).then(|| format!("{}.tab.{extension}", self.stem))
    }

    pub fn private_output_dir(&self, directory: &Path) -> Option<PathBuf> {
        (self.generator == Generator::Bison && self.lang == Lang::Cpp)
            .then(|| directory.join(format!("{}.bison", self.stem)))
    }

    pub fn arguments(&self, source: &str, header: Option<&str>, input: &str) -> Vec<String> {
        let mut args = vec!["-o".into(), source.into()];
        if self.lang == Lang::Cpp {
            args.push(match self.generator {
                Generator::Flex => "--c++".into(),
                Generator::Bison => "--language=c++".into(),
            });
        }
        if let Some(header) = header {
            args.push(format!("--defines={header}"));
        }
        args.extend(["--".into(), input.into()]);
        args
    }
}

pub fn discover(files: &[PathBuf]) -> Result<Vec<Input>, String> {
    let mut names = BTreeSet::new();
    let mut inputs = Vec::new();
    for path in files {
        let Some(generator) = Generator::from_path(path) else {
            continue;
        };
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .ok_or_else(|| format!("invalid grammar filename {}", path.display()))?;
        let lang = match path.extension().and_then(|ext| ext.to_str()) {
            Some("l" | "y") => Lang::C,
            _ => Lang::Cpp,
        };
        if !names.insert((generator, stem, lang == Lang::Cpp)) {
            return Err(format!(
                "{} would generate a duplicate {} source for '{stem}'",
                path.display(),
                generator.tool()
            ));
        }
        let tool = generator.tool();
        if !process::in_path(tool) {
            return Err(format!(
                "{} needs {tool}; install {tool} and make sure it is on PATH",
                path.display()
            ));
        }
        inputs.push(Input {
            path: path.clone(),
            generator,
            lang,
            stem: stem.to_owned(),
        });
    }
    Ok(inputs)
}

pub fn include_dirs(inputs: &[Input], directory: &Path) -> Vec<PathBuf> {
    if inputs.is_empty() {
        return Vec::new();
    }
    std::iter::once(directory.to_path_buf())
        .chain(
            inputs
                .iter()
                .filter_map(|input| input.private_output_dir(directory)),
        )
        .collect()
}

pub fn plan(inputs: &[Input], directory: &Path) -> Vec<Step> {
    inputs
        .iter()
        .map(|input| {
            let private = input.private_output_dir(directory);
            let outputs = private.as_deref().unwrap_or(directory);
            let output = outputs.join(input.source_name());
            let header = input.header_name().map(|name| outputs.join(name));
            let tool = input.generator.tool();
            let mut cmd = vec![tool.to_owned()];
            cmd.extend(
                input.arguments(
                    &output.to_string_lossy(),
                    header
                        .as_ref()
                        .map(|path| path.to_string_lossy())
                        .as_deref(),
                    &input.path.to_string_lossy(),
                ),
            );
            Step {
                tool,
                stdout: false,
                track_auxiliary: private.is_some(),
                input: input.path.clone(),
                output,
                cmd,
                inputs: vec![input.path.clone()],
                additional_outputs: header.into_iter().collect(),
            }
        })
        .collect()
}
