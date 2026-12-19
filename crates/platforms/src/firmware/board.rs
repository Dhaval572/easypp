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

/// An output target and its filename suffix; format "copy" copies the
/// linked image instead of running objcopy.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Output {
    pub format: String,
    pub extension: String,
}

impl Output {
    pub fn needs_objcopy(&self) -> bool {
        self.format != "copy"
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
enum OutputSpec {
    Shorthand(String),
    Custom(Output),
}

impl OutputSpec {
    fn resolve(self) -> Result<Output, String> {
        let output = match self {
            Self::Custom(output) => output,
            Self::Shorthand(extension) => {
                let format = match extension.as_str() {
                    "bin" => "binary",
                    "hex" => "ihex",
                    _ => {
                        return Err(format!(
                            "unknown output {extension:?}. Use \"bin\", \"hex\" or specify format and extension."
                        ));
                    }
                };
                Output {
                    format: format.into(),
                    extension,
                }
            }
        };
        if !valid_name(&output.extension) || output.extension.eq_ignore_ascii_case("elf") {
            return Err(format!(
                "invalid or reserved output extension {:?}",
                output.extension
            ));
        }
        if !valid_name(&output.format) || output.format.starts_with('-') {
            return Err(format!("invalid output format {:?}", output.format));
        }
        Ok(output)
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Run {
    /// QEMU system emulator and its machine arguments.
    Qemu(Vec<String>),
    /// Any program, such as a flasher, with image placeholders.
    Command(Vec<String>),
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Toolchain {
    #[default]
    Gcc,
    Clang,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Spec {
    extends: Option<String>,
    description: Option<String>,
    triple: Option<String>,
    toolchain: Option<Toolchain>,
    cflags: Option<Vec<String>>,
    ldflags: Option<Vec<String>>,
    linker_script: Option<String>,
    startup: Option<String>,
    outputs: Option<Vec<OutputSpec>>,
    run: Option<Run>,
}

impl Spec {
    /// Keys set here replace the base board's; lists are not merged.
    fn over(self, base: Spec) -> Spec {
        Spec {
            extends: None,
            description: self.description.or(base.description),
            triple: self.triple.or(base.triple),
            toolchain: self.toolchain.or(base.toolchain),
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

/// Who provides the entry point and initializes the firmware runtime.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Startup {
    /// Project sources in startup/, with an optional embedded fallback.
    Local(Option<&'static str>),
    External,
    Driver,
}

/// A fully resolved board.
#[derive(Debug)]
pub struct Board {
    pub name: String,
    pub origin: Origin,
    pub description: Option<String>,
    pub triple: String,
    pub toolchain: Toolchain,
    pub startup: Startup,
    pub cflags: Vec<String>,
    pub ldflags: Vec<String>,
    pub linker_path: PathBuf,
    /// Embedded defaults, used when the project has no startup/ overrides.
    pub linker_script: Option<&'static str>,
    pub outputs: Vec<Output>,
    pub run: Option<Run>,
}

impl Board {
    /// Archive paths passed directly to the linker, relative to the project root.
    pub fn archives(&self) -> impl Iterator<Item = &Path> {
        self.ldflags
            .iter()
            .filter(|flag| !flag.starts_with('-') && flag.ends_with(".a"))
            .map(Path::new)
    }

    pub fn compiler(&self, cpp: bool) -> String {
        match (self.toolchain, cpp) {
            (Toolchain::Gcc, false) => format!("{}-gcc", self.triple),
            (Toolchain::Gcc, true) => format!("{}-g++", self.triple),
            (Toolchain::Clang, false) => "clang".into(),
            (Toolchain::Clang, true) => "clang++".into(),
        }
    }

    pub fn objcopy(&self) -> String {
        match self.toolchain {
            Toolchain::Gcc => format!("{}-objcopy", self.triple),
            Toolchain::Clang => "llvm-objcopy".into(),
        }
    }

    pub fn driver(&self, cpp: bool) -> Vec<String> {
        let compiler = self.compiler(cpp);
        // Keep the clang++ driver name even when it is a symlink to clang.
        let path = easypp_core::process::executable_in_path(&compiler)
            .and_then(|path| path.into_os_string().into_string().ok())
            .unwrap_or(compiler);
        let mut args = vec![path];
        if self.toolchain == Toolchain::Clang {
            args.push(format!("--target={}", self.triple));
        }
        args.extend_from_slice(&self.cflags);
        args
    }

    /// Expand the ELF path and the board's declared output extensions.
    pub fn expand(&self, argument: &str, elf: &Path) -> Result<String, String> {
        let mut value = argument.replace("{elf}", &elf.to_string_lossy());
        for output in &self.outputs {
            let placeholder = format!("{{{}}}", output.extension);
            let image = elf.with_extension(&output.extension);
            value = value.replace(&placeholder, &image.to_string_lossy());
        }
        for ext in ["bin", "hex"] {
            if value.contains(&format!("{{{ext}}}")) {
                return Err(format!(
                    "board '{}' runs with {{{ext}}} but does not build it; add outputs = [\"{ext}\"]",
                    self.name
                ));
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
    let mut linker_path = None;
    let (spec, origin) = match fs::read_to_string(&file) {
        Ok(text) => {
            let mut spec: Spec =
                toml::from_str(&text).map_err(|e| format!("invalid {}: {e}", file.display()))?;
            linker_path = spec.linker_script.take().map(|path| board_dir.join(path));
            if spec.startup.as_deref() == Some("driver") && linker_path.is_some() {
                return Err(format!(
                    "{}: startup = \"driver\" cannot be combined with linker_script",
                    file.display()
                ));
            }
            if !matches!(spec.startup.as_deref(), None | Some("external" | "driver")) {
                return Err(format!(
                    "{}: use startup = \"external\", startup = \"driver\" or put startup code in {}/startup/",
                    file.display(),
                    board_dir.display()
                ));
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
            "{where_} needs triple = \"...\", the target triple such as \"arm-none-eabi\", or extends = \"<built-in board>\""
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
    let mut outputs: Vec<Output> = Vec::new();
    for spec in spec.outputs.unwrap_or_default() {
        let output = spec
            .resolve()
            .map_err(|error| format!("{where_}: {error}"))?;
        if outputs.contains(&output) {
            continue;
        }
        if outputs
            .iter()
            .any(|other| other.extension == output.extension)
        {
            return Err(format!(
                "{where_}: conflicting formats for firmware.{}",
                output.extension
            ));
        }
        outputs.push(output);
    }
    let startup = match spec.startup.as_deref() {
        Some("driver") => Startup::Driver,
        Some("external") => Startup::External,
        _ => Startup::Local(embedded(spec.startup, "startup", name)?),
    };
    Ok(Board {
        toolchain: spec.toolchain.unwrap_or_default(),
        startup,
        linker_script: embedded(
            spec.linker_script
                .filter(|_| linker_path.is_none() && startup != Startup::Driver),
            "linker_script",
            name,
        )?,
        linker_path: linker_path.unwrap_or_else(|| board_dir.join("startup/link.ld")),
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
            assert!(matches!(board.startup, Startup::Local(Some(_))), "{name}");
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
    fn custom_outputs_use_distinct_safe_extensions() {
        let dir = tempfile::tempdir().unwrap();
        let board = |outputs: &str| {
            fs::write(
                dir.path().join(PROJECT_FILE),
                format!("extends = 'mps2-an385'\noutputs = [{outputs}]\n"),
            )
            .unwrap();
            resolve("custom", dir.path())
        };
        let custom = board("'bin', { format = 'binary', extension = 'cart.rom' }, 'bin'").unwrap();
        assert_eq!(custom.outputs.len(), 2);
        assert_eq!(
            custom
                .expand("--image={cart.rom}", Path::new("firmware.elf"))
                .unwrap(),
            "--image=firmware.cart.rom"
        );
        for bad in [
            "'rom'",
            "{ format = 'binary', extension = 'elf' }",
            "{ format = 'binary', extension = '../other' }",
            "{ format = '', extension = 'rom' }",
            "'bin', { format = 'ihex', extension = 'bin' }",
        ] {
            assert!(board(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn project_boards_report_mistakes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(PROJECT_FILE);
        for (text, expected) in [
            ("cflag = []\n", "unknown field `cflag`"),
            ("cflags = []\n", "needs triple"),
            (
                "triple = 'x'\nstartup = 'driver'\nlinker_script = 'app.ld'",
                "cannot be combined",
            ),
            ("extends = \"nope\"\n", "cannot extend unknown board 'nope'"),
            ("triple = \"x\"\nstartup = \"a.c\"\n", "startup code"),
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
