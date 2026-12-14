//! Board definitions: the built-in catalog and project-local board.toml files.
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

pub const PROJECT_FILE: &str = "board.toml";

/// Files the built-in catalog can name as `linker_script` or `startup`.
const EMBEDDED: &[(&str, &str)] = &[
    ("mps2-an385.ld", include_str!("mps2-an385.ld")),
    ("mps2-an385-startup.c", include_str!("mps2-an385-startup.c")),
];

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Output {
    Bin,
    Hex,
}

impl Output {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Bin => "bin",
            Self::Hex => "hex",
        }
    }

    pub fn objcopy_format(self) -> &'static str {
        match self {
            Self::Bin => "binary",
            Self::Hex => "ihex",
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Run {
    /// QEMU system emulator and its machine arguments.
    Qemu(Vec<String>),
    /// Any program, such as a flasher; `{elf}`, `{bin}` and `{hex}` expand.
    Command(Vec<String>),
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Spec {
    extends: Option<String>,
    description: Option<String>,
    triple: Option<String>,
    cflags: Option<Vec<String>>,
    ldflags: Option<Vec<String>>,
    linker_script: Option<String>,
    startup: Option<String>,
    outputs: Option<Vec<Output>>,
    run: Option<Run>,
}

impl Spec {
    /// Keys set here replace the base board's; lists are not merged.
    fn over(self, base: Spec) -> Spec {
        Spec {
            extends: None,
            description: self.description.or(base.description),
            triple: self.triple.or(base.triple),
            cflags: self.cflags.or(base.cflags),
            ldflags: self.ldflags.or(base.ldflags),
            linker_script: self.linker_script.or(base.linker_script),
            startup: self.startup.or(base.startup),
            outputs: self.outputs.or(base.outputs),
            run: self.run.or(base.run),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    board: BTreeMap<String, Spec>,
}

static CATALOG: LazyLock<Catalog> = LazyLock::new(|| {
    toml::from_str(include_str!("boards.toml")).expect("valid built-in board catalog")
});

/// Where a board's definition came from.
#[derive(Debug)]
pub enum Origin {
    BuiltIn,
    Project {
        file: PathBuf,
        extends: Option<String>,
    },
}

/// A fully resolved board.
#[derive(Debug)]
pub struct Board {
    pub name: String,
    pub origin: Origin,
    pub description: Option<String>,
    pub triple: String,
    pub cflags: Vec<String>,
    pub ldflags: Vec<String>,
    /// Embedded defaults, used when the project has no startup/ overrides.
    pub linker_script: Option<&'static str>,
    pub startup: Option<&'static str>,
    pub outputs: Vec<Output>,
    pub run: Option<Run>,
}

impl Board {
    pub fn tool(&self, name: &str) -> String {
        format!("{}-{name}", self.triple)
    }

    /// Expand `{elf}`, `{bin}` and `{hex}` in a run command.
    pub fn expand(&self, argument: &str, elf: &Path) -> Result<String, String> {
        let mut value = argument.replace("{elf}", &elf.to_string_lossy());
        for output in [Output::Bin, Output::Hex] {
            let placeholder = format!("{{{}}}", output.extension());
            if value.contains(&placeholder) {
                if !self.outputs.contains(&output) {
                    return Err(format!(
                        "board '{}' runs with {placeholder} but does not build it; add outputs = [\"{}\"]",
                        self.name,
                        output.extension()
                    ));
                }
                let image = elf.with_extension(output.extension());
                value = value.replace(&placeholder, &image.to_string_lossy());
            }
        }
        Ok(value)
    }
}

pub fn built_in() -> impl Iterator<Item = &'static str> {
    CATALOG.board.keys().map(String::as_str)
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

fn embedded(name: Option<String>, key: &str, board: &str) -> Result<Option<&'static str>, String> {
    name.map(|name| {
        EMBEDDED
            .iter()
            .find(|(file, _)| *file == name)
            .map(|(_, contents)| *contents)
            .ok_or_else(|| format!("board '{board}' names unknown built-in {key} '{name}'"))
    })
    .transpose()
}

/// Resolve `name` from `board_dir/board.toml` when present, otherwise from
/// the built-in catalog.
pub fn resolve(name: &str, board_dir: &Path) -> Result<Board, String> {
    if !valid_name(name) {
        return Err(format!(
            "invalid board name '{name}'; use letters, digits, dots, underscores and hyphens"
        ));
    }
    let file = board_dir.join(PROJECT_FILE);
    let (spec, origin) = match fs::read_to_string(&file) {
        Ok(text) => {
            let spec: Spec =
                toml::from_str(&text).map_err(|e| format!("invalid {}: {e}", file.display()))?;
            for (key, set) in [
                ("linker_script", spec.linker_script.is_some()),
                ("startup", spec.startup.is_some()),
            ] {
                if set {
                    return Err(format!(
                        "{}: '{key}' is for built-in boards; put the linker script in {}/startup/link.ld and startup code in {}/startup/",
                        file.display(),
                        board_dir.display(),
                        board_dir.display()
                    ));
                }
            }
            let extends = spec.extends.clone();
            let spec = match &extends {
                Some(base) => {
                    let base = CATALOG.board.get(base).ok_or_else(|| {
                        format!(
                            "{}: cannot extend unknown board '{base}'; built-in boards: {}",
                            file.display(),
                            built_in().collect::<Vec<_>>().join(", ")
                        )
                    })?;
                    spec.over(base.clone())
                }
                None => spec,
            };
            (spec, Origin::Project { file, extends })
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let spec = CATALOG.board.get(name).cloned().ok_or_else(|| {
                format!(
                    "unknown firmware board '{name}'; built-in boards: {}. To define your own, add {}",
                    built_in().collect::<Vec<_>>().join(", "),
                    file.display()
                )
            })?;
            (spec, Origin::BuiltIn)
        }
        Err(e) => return Err(format!("cannot read {}: {e}", file.display())),
    };
    let where_ = match &origin {
        Origin::Project { file, .. } => file.display().to_string(),
        Origin::BuiltIn => format!("built-in board '{name}'"),
    };
    let triple = spec.triple.ok_or_else(|| {
        format!(
            "{where_} needs triple = \"...\", the GCC toolchain prefix such as \"arm-none-eabi\", or extends = \"<built-in board>\""
        )
    })?;
    if triple.is_empty()
        || !triple
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err(format!("{where_}: invalid triple '{triple}'"));
    }
    if let Some(Run::Qemu(args) | Run::Command(args)) = &spec.run
        && args.first().is_none_or(String::is_empty)
    {
        return Err(format!("{where_}: run needs a program name"));
    }
    let mut outputs = spec.outputs.unwrap_or_default();
    outputs.dedup();
    Ok(Board {
        linker_script: embedded(spec.linker_script, "linker_script", name)?,
        startup: embedded(spec.startup, "startup", name)?,
        name: name.into(),
        origin,
        description: spec.description,
        triple,
        cflags: spec.cflags.unwrap_or_default(),
        ldflags: spec.ldflags.unwrap_or_default(),
        outputs,
        run: spec.run,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_boards_resolve_with_their_embedded_files() {
        let missing = Path::new("/nonexistent/board");
        for name in built_in() {
            let board = resolve(name, missing).unwrap();
            assert!(board.linker_script.is_some(), "{name}");
            assert!(board.startup.is_some(), "{name}");
            assert!(board.run.is_some(), "{name}");
        }
    }

    #[test]
    fn project_boards_extend_and_override() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join(PROJECT_FILE),
            "extends = \"mps2-an385\"\ncflags = [\"-mcpu=cortex-m4\", \"-mthumb\"]\noutputs = [\"bin\"]\n",
        )
        .unwrap();
        let board = resolve("student", dir.path()).unwrap();
        assert_eq!(board.triple, "arm-none-eabi");
        assert_eq!(board.cflags, ["-mcpu=cortex-m4", "-mthumb"]);
        assert!(board.linker_script.is_some());
        assert_eq!(
            board.expand("{bin}", Path::new("/b/firmware.elf")).unwrap(),
            "/b/firmware.bin"
        );
        assert!(board.expand("{hex}", Path::new("/b/firmware.elf")).is_err());
    }

    #[test]
    fn project_boards_report_mistakes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(PROJECT_FILE);
        for (text, expected) in [
            ("cflag = []\n", "unknown field `cflag`"),
            ("cflags = []\n", "needs triple"),
            ("extends = \"nope\"\n", "cannot extend unknown board 'nope'"),
            ("triple = \"x\"\nstartup = \"a.c\"\n", "startup/link.ld"),
            (
                "triple = \"x\"\nrun = { qemu = [] }\n",
                "run needs a program",
            ),
        ] {
            fs::write(&file, text).unwrap();
            let error = resolve("student", dir.path()).unwrap_err();
            assert!(error.contains(expected), "{text}: {error}");
        }
        assert!(resolve("../escape", dir.path()).is_err());
        assert!(
            resolve("unknown", Path::new("/nonexistent"))
                .unwrap_err()
                .contains("unknown firmware board")
        );
    }
}
