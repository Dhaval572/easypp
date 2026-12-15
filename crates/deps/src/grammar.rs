//! Flex and Bison sources discovered inside a library or executable folder.

use crate::codegen::{Plan, Role, Step, Tool, arg};
use easypp_core::source::Lang;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

pub fn flags(lang: Lang) -> &'static [&'static str] {
    match lang {
        Lang::Cpp => &["-Wno-error"],
        _ => &[
            "-std=gnu17",
            "-Wno-unused-function",
            "-Wno-unused-but-set-variable",
            "-Wno-error",
        ],
    }
}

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
        self.code_generator().name()
    }

    pub fn code_generator(self) -> Tool {
        match self {
            Self::Flex => Tool::Flex,
            Self::Bison => Tool::Bison,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Input {
    pub path: PathBuf,
    pub generator: Generator,
    pub lang: Lang,
    stem: String,
    cpp_skeleton: bool,
}

impl Input {
    fn private_output_dir(&self, directory: &Path, stem: &str) -> Option<PathBuf> {
        self.tracks_auxiliary()
            .then(|| directory.join(format!("{stem}.bison")))
    }

    pub fn tracks_auxiliary(&self) -> bool {
        self.generator == Generator::Bison && self.cpp_skeleton
    }

    /// Only the stem is literal text. The directory and input may contain CMake variables.
    pub fn step(
        &self,
        directory: &Path,
        program: &str,
        input: &Path,
        literal: impl Fn(&str) -> String,
    ) -> Step {
        let stem = literal(&self.stem);
        let private = self.private_output_dir(directory, &stem);
        let dir = private.as_deref().unwrap_or(directory);
        let kind = match self.generator {
            Generator::Flex => "lex",
            Generator::Bison => "tab",
        };
        let base = dir.join(format!("{stem}.{kind}"));
        let cpp = self.lang == Lang::Cpp;
        let output = base.with_added_extension(if cpp { "cpp" } else { "c" });
        let mut step = Step::new(self.generator.tool(), program, input, &output)
            .role(Role::Source)
            .track_auxiliary(private.is_some())
            .arg("-o")
            .arg(output);
        if self.cpp_skeleton {
            step = step.arg(match self.generator {
                Generator::Flex => "--c++",
                Generator::Bison => "--language=c++",
            });
        }
        let header = base.with_added_extension(if cpp { "hpp" } else { "h" });
        let option = match self.generator {
            Generator::Bison => Some("--defines"),
            Generator::Flex if !self.cpp_skeleton => Some("--header-file"),
            Generator::Flex => None,
        };
        if let Some(option) = option {
            step = step
                .arg(format!("{option}={}", arg(&header)))
                .also_writes(header);
        }
        step.arg("--").arg(input)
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
        // A C parser or reentrant C scanner can be compiled as C++ without
        // changing its generated interface.
        let cpp_skeleton = if lang == Lang::Cpp {
            let contents =
                fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
            !contents
                .lines()
                .map(str::trim_start)
                .take_while(|line| !line.starts_with("%%"))
                .any(|line| match generator {
                    Generator::Bison => line
                        .strip_prefix("%language")
                        .is_some_and(|lang| lang.trim_start().starts_with("\"c\"")),
                    Generator::Flex => line.strip_prefix("%option").is_some_and(|options| {
                        options
                            .split_whitespace()
                            .any(|option| matches!(option, "reentrant" | "bison-bridge"))
                    }),
                })
        } else {
            false
        };
        if !names.insert((generator, stem, lang == Lang::Cpp)) {
            return Err(format!(
                "{} would generate a duplicate {} source for '{stem}'",
                path.display(),
                generator.tool()
            ));
        }
        inputs.push(Input {
            path: path.clone(),
            generator,
            lang,
            stem: stem.to_owned(),
            cpp_skeleton,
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
                .filter_map(|input| input.private_output_dir(directory, &input.stem)),
        )
        .collect()
}

pub fn plan(plan: &mut Plan, inputs: &[Input], directory: &Path) {
    for input in inputs {
        plan.push(input.step(
            directory,
            input.generator.tool(),
            &input.path,
            str::to_owned,
        ));
    }
}
