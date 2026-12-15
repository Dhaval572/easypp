use crate::{cross, options::Options, process, source::Lang};
use std::fmt;
use std::process::Command;
use std::sync::LazyLock;

static C: LazyLock<Result<Compiler, String>> = LazyLock::new(|| select("CC", "clang", "gcc"));
static CPP: LazyLock<Result<Compiler, String>> = LazyLock::new(|| select("CXX", "clang++", "g++"));
static CLANG: LazyLock<Compiler> = LazyLock::new(|| Compiler::new("clang"));
static CLANG_CPP: LazyLock<Compiler> = LazyLock::new(|| Compiler::new("clang++"));
static NVCC: LazyLock<Compiler> = LazyLock::new(|| Compiler::new("nvcc"));
static FLAGS: LazyLock<Result<[Vec<String>; 4], String>> = LazyLock::new(|| {
    let read = |key| match std::env::var(key) {
        Ok(value) => shlex::split(&value).ok_or_else(|| format!("invalid quoting in {key}")),
        Err(std::env::VarError::NotPresent) => Ok(Vec::new()),
        Err(error) => Err(format!("cannot read {key}: {error}")),
    };
    Ok([
        read("CPPFLAGS")?,
        read("CFLAGS")?,
        read("CXXFLAGS")?,
        read("LDFLAGS")?,
    ])
});

pub struct Compiler {
    program: String,
    args: Vec<String>,
}

impl Compiler {
    fn new(program: &str) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
        }
    }

    pub fn program(&self) -> &str {
        &self.program
    }

    pub fn args(&self) -> &[String] {
        &self.args
    }

    pub fn argv(&self) -> Vec<String> {
        std::iter::once(self.program.clone())
            .chain(self.args.iter().cloned())
            .collect()
    }

    pub fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command.args(&self.args);
        command
    }

    pub fn identity(&self) -> String {
        let program = process::program_identity(&self.program);
        if self.args.is_empty() {
            program
        } else {
            format!("{program} {:?}", self.args)
        }
    }

    pub fn environment_value(&self) -> String {
        if self.args.is_empty() {
            self.program.clone()
        } else {
            shlex::try_join(
                std::iter::once(self.program.as_str()).chain(self.args.iter().map(String::as_str)),
            )
            .expect("compiler arguments cannot contain NUL bytes")
        }
    }
}

impl fmt::Display for Compiler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.environment_value())
    }
}

fn select(variable: &str, clang: &str, gcc: &str) -> Result<Compiler, String> {
    let value = match std::env::var(variable) {
        Ok(value) if !value.is_empty() => value,
        Ok(_) | Err(std::env::VarError::NotPresent) => {
            let program = if process::in_path(clang) || !process::in_path(gcc) {
                clang
            } else {
                gcc
            };
            return Ok(Compiler::new(program));
        }
        Err(error) => return Err(format!("cannot read {variable}: {error}")),
    };
    // Keep an existing executable path intact, including spaces in its name.
    if std::path::Path::new(&value).is_file() || process::in_path(&value) {
        return Ok(Compiler::new(&value));
    }
    let mut command = shlex::split(&value)
        .ok_or_else(|| format!("invalid quoting in {variable}"))?
        .into_iter();
    let program = command
        .next()
        .filter(|word| !word.is_empty() && word != "$@")
        .ok_or_else(|| format!("{variable} needs a compiler executable"))?;
    let mut args: Vec<_> = command.collect();
    if args.last().is_some_and(|arg| arg == "$@") {
        args.pop();
    }
    if args.iter().any(|arg| arg == "$@") {
        return Err(format!("$@ is only supported at the end of {variable}"));
    }
    Ok(Compiler { program, args })
}

fn program_is_zig(program: &str) -> bool {
    std::path::Path::new(program)
        .file_stem()
        .unwrap_or_default()
        == "zig"
}

/// Whether the selected driver for `lang` is zig, which links only its own
/// UBSan and TSan runtimes.
pub fn is_zig(lang: Lang) -> bool {
    program_is_zig(host(lang).program())
}

pub fn host(lang: Lang) -> &'static Compiler {
    match lang {
        Lang::C => C.as_ref().unwrap_or(&CLANG),
        Lang::Cpp => CPP.as_ref().unwrap_or(&CLANG_CPP),
        Lang::Cuda => &NVCC,
    }
}

pub fn cross_driver(lang: Lang) -> &'static Compiler {
    match lang {
        Lang::C => &CLANG,
        Lang::Cpp => &CLANG_CPP,
        Lang::Cuda => &NVCC,
    }
}

fn explicit(variable: &str) -> bool {
    std::env::var(variable)
        .ok()
        .is_some_and(|value| !value.trim().is_empty())
}

/// Whether an explicit `CC` or `CXX` names zig. Zig carries its own libc and
/// headers for every target it supports, so a cross build through it needs
/// no target sysroot.
pub fn zig_cross() -> bool {
    (explicit("CC") && is_zig(Lang::C)) || (explicit("CXX") && is_zig(Lang::Cpp))
}

/// An explicit `CC` or `CXX` wins over the built-in cross driver, so a
/// toolchain named there (such as zig) can serve the target itself.
pub fn selected(opts: &Options, lang: Lang) -> &'static Compiler {
    match lang {
        Lang::Cuda => &NVCC,
        _ if opts.cross.is_some() && !explicit(if lang == Lang::C { "CC" } else { "CXX" }) => {
            cross_driver(lang)
        }
        _ => host(lang),
    }
}

pub fn driver(opts: &Options, lang: Lang) -> &'static Compiler {
    selected(opts, lang)
}

/// Flags that select a cross target for the resolved driver. Zig spells the
/// target with its own `-target` and carries its own libc, so it needs no
/// sysroot; clang-family drivers keep `--target` plus `--sysroot`.
pub fn target_flags(opts: &Options, target: &cross::Target, lang: Lang) -> Vec<String> {
    if program_is_zig(selected(opts, lang).program()) {
        vec!["-target".into(), target.triple.clone()]
    } else {
        target.flags().into_iter().collect()
    }
}

/// Link-time flags for a cross target: target selection plus the sysroot
/// library search paths, which only the clang-family drivers consume.
pub fn target_link_flags(opts: &Options, target: &cross::Target, lang: Lang) -> Vec<String> {
    let mut args = target_flags(opts, target, lang);
    if !args.first().is_some_and(|arg| arg == "-target") {
        args.extend(target.search_dirs());
    }
    args
}

pub fn validate_flags() -> Result<(), String> {
    C.as_ref().map_err(Clone::clone)?;
    CPP.as_ref().map_err(Clone::clone)?;
    FLAGS.as_ref().map(|_| ()).map_err(Clone::clone)
}

pub fn compile_flags(lang: Lang) -> impl Iterator<Item = &'static String> {
    let flags = FLAGS.as_ref().expect("validated toolchain flags");
    flags[0]
        .iter()
        .chain(&flags[if lang == Lang::C { 1 } else { 2 }])
}

/// Directories supplied by the common `CPPFLAGS` preprocessor flags.
pub fn preprocessor_include_dirs() -> Vec<std::path::PathBuf> {
    let Ok(flags) = FLAGS.as_ref() else {
        return Vec::new();
    };
    let mut args = flags[0].iter().peekable();
    let mut directories = Vec::new();
    while let Some(flag) = args.next() {
        if let Some(path) = flag.strip_prefix("-I") {
            let path = if path.is_empty() {
                args.next_if(|next| !next.starts_with('-'))
                    .map(String::as_str)
            } else {
                Some(path)
            };
            directories.extend(
                path.filter(|path| !path.is_empty())
                    .map(std::path::PathBuf::from),
            );
        }
    }
    directories
}

pub fn link_flags() -> &'static [String] {
    &FLAGS.as_ref().expect("validated toolchain flags")[3]
}

pub fn clang_cpp() -> bool {
    static CLANG: LazyLock<bool> = LazyLock::new(|| {
        (host(Lang::Cpp).program() == "clang++" && host(Lang::Cpp).args().is_empty())
            || host(Lang::Cpp)
                .command()
                .arg("--version")
                .output()
                .is_ok_and(|output| {
                    output.status.success()
                        && String::from_utf8_lossy(&output.stdout)
                            .lines()
                            .next()
                            .is_some_and(|line| line.to_ascii_lowercase().contains("clang"))
                })
    });
    *CLANG
}

pub const HEADER_PROVIDERS: &str = "EASYPP_HEADER_PROVIDERS";
pub const ENV_FILE_ID: &str = "EASYPP_ENV_FILE_ID";

pub const ENVIRONMENT_VARIABLES: &[&str] = &[
    HEADER_PROVIDERS,
    "LOADEDMODULES",
    "MODULEPATH",
    "CPATH",
    "C_INCLUDE_PATH",
    "CPLUS_INCLUDE_PATH",
    "LIBRARY_PATH",
    "LD_LIBRARY_PATH",
    "SDKROOT",
    "MACOSX_DEPLOYMENT_TARGET",
    "GCC_EXEC_PREFIX",
    "COMPILER_PATH",
    "PKG_CONFIG_PATH",
    "PKG_CONFIG_LIBDIR",
    "PKG_CONFIG_SYSROOT_DIR",
    "CPPFLAGS",
    "CFLAGS",
    "CXXFLAGS",
    "LDFLAGS",
];

pub fn environment_identity() -> &'static str {
    static IDENTITY: LazyLock<String> = LazyLock::new(|| {
        let mut parts = Vec::new();
        for variable in ENVIRONMENT_VARIABLES {
            parts.push(format!("{variable}={:?}", std::env::var_os(variable)));
        }
        if let Some(identity) = std::env::var_os(ENV_FILE_ID) {
            parts.push(format!("{ENV_FILE_ID}={identity:?}"));
        }
        parts.join("\n")
    });
    &IDENTITY
}
