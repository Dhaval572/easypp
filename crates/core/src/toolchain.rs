pub mod cluster;

use crate::{options::Options, process, source::Lang};
use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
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

#[derive(Debug)]
pub struct Compiler {
    program: String,
    args: Vec<String>,
}

impl Compiler {
    pub(crate) fn new(program: &str) -> Self {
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

    pub(crate) fn target_args(&self, triple: &str) -> Vec<String> {
        if program_is_zig(self.program()) {
            return vec!["-target".into(), triple.to_owned()];
        }
        // A prefixed GNU driver already targets its own architecture and ABI.
        let name = std::path::Path::new(self.program())
            .file_name()
            .and_then(|s| s.to_str());
        if matches!(
            name.and_then(|n| n.strip_prefix(triple)),
            Some("-gcc" | "-g++")
        ) {
            return Vec::new();
        }
        vec![format!("--target={triple}")]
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

/// Cross builds default to Clang unless the user selected a driver for this language.
pub fn cross_driver(lang: Lang) -> &'static Compiler {
    let (variable, fallback) = match lang {
        Lang::C => ("CC", &*CLANG),
        Lang::Cpp => ("CXX", &*CLANG_CPP),
        Lang::Cuda => return &NVCC,
    };
    if std::env::var_os(variable).is_some_and(|value| !value.is_empty()) {
        host(lang)
    } else {
        fallback
    }
}

pub fn driver(opts: &Options, lang: Lang) -> &Compiler {
    if let Some(target) = &opts.cross {
        target.driver(lang)
    } else {
        host(lang)
    }
}

pub fn validate_flags(opts: &Options) -> Result<(), String> {
    C.as_ref().map_err(Clone::clone)?;
    CPP.as_ref().map_err(Clone::clone)?;
    if opts.cross.is_none() {
        FLAGS.as_ref().map_err(Clone::clone)?;
    }
    Ok(())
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
    let flags = expanded_compile_flags(&flags[0]);
    let mut args = flags.iter().peekable();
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

pub const SEARCH_PATHS: &[&str] = &[
    "CPATH",
    "C_INCLUDE_PATH",
    "CPLUS_INCLUDE_PATH",
    "LIBRARY_PATH",
    "PKG_CONFIG_PATH",
    "PKG_CONFIG_LIBDIR",
    "COMPILER_PATH",
];

/// Record missing or redirected directories. Discovery drops missing paths
/// and keeps only canonical names, so watching its results alone misses both.
pub fn resolved_search_paths() -> &'static BTreeMap<&'static str, Vec<Option<PathBuf>>> {
    static PATHS: LazyLock<BTreeMap<&str, Vec<Option<PathBuf>>>> = LazyLock::new(|| {
        let mut paths = BTreeMap::new();
        for &name in SEARCH_PATHS {
            let Some(value) = std::env::var_os(name) else {
                continue;
            };
            let mut changed = false;
            let resolved = std::env::split_paths(&value)
                .map(|path| {
                    let target = std::fs::canonicalize(&path).ok().filter(|p| p.is_dir());
                    changed |= target.as_ref() != Some(&path);
                    target
                })
                .collect();
            if changed {
                paths.insert(name, resolved);
            }
        }
        paths
    });
    &PATHS
}

/// Drivers, preprocessors and linkers expand @files without mentioning them in depfiles.
/// Hash their contents, including nested references, without recording flags.
pub fn response_files(
    args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>,
) -> BTreeMap<PathBuf, Option<String>> {
    use sha2::{Digest, Sha256};
    use std::io::Read;

    fn collect(arg: &str, pending: &mut Vec<PathBuf>) {
        let mut add = |value: &str| {
            if let Some(path) = value.strip_prefix('@').filter(|p| !p.is_empty()) {
                pending.push(PathBuf::from(path));
            }
        };
        if let Some(flags) = arg
            .strip_prefix("-Wl,")
            .or_else(|| arg.strip_prefix("-Wp,"))
        {
            flags.split(',').for_each(add);
        } else {
            add(arg);
        }
    }

    let mut pending = Vec::new();
    for arg in args {
        if let Some(value) = arg.as_ref().to_str() {
            collect(value, &mut pending);
        }
    }
    let mut files = BTreeMap::new();
    while let Some(path) = pending.pop() {
        if files.contains_key(&path) {
            continue;
        }
        let mut bytes = Vec::new();
        let digest = crate::generated::open_regular(&path)
            .and_then(|mut file| file.read_to_end(&mut bytes))
            .ok()
            .map(|_| format!("{:x}", Sha256::digest(&bytes)));
        if digest.is_some()
            && bytes.contains(&b'@')
            && let Some(nested) = shlex::split(&String::from_utf8_lossy(&bytes))
        {
            for arg in nested {
                collect(&arg, &mut pending);
            }
        }
        files.insert(path, digest);
    }
    files
}

/// Expose forwarded arguments for input discovery only. Keep the driver's
/// original arguments intact for execution and command stamps.
pub fn expanded_link_flags(flags: &[String]) -> std::borrow::Cow<'_, [String]> {
    expanded_flags(flags, "-Wl,", "-Xlinker")
}

/// Expand driver response files and options forwarded to the preprocessor.
pub fn expanded_compile_flags(flags: &[String]) -> std::borrow::Cow<'_, [String]> {
    expanded_flags(flags, "-Wp,", "-Xpreprocessor")
}

fn expanded_flags<'a>(
    flags: &'a [String],
    prefix: &str,
    forward: &str,
) -> std::borrow::Cow<'a, [String]> {
    if !flags
        .iter()
        .any(|arg| arg.starts_with('@') || arg.starts_with(prefix) || arg == forward)
    {
        return std::borrow::Cow::Borrowed(flags);
    }

    let mut pending: Vec<_> = flags.iter().rev().cloned().collect();
    let mut seen = std::collections::BTreeSet::new();
    let mut expanded = Vec::new();
    while let Some(arg) = pending.pop() {
        if let Some(parts) = arg.strip_prefix(prefix) {
            pending.extend(parts.rsplit(',').map(str::to_owned));
        } else if let Some(path) = arg.strip_prefix('@').filter(|path| !path.is_empty()) {
            // An input only needs watching once, even in cyclic response files.
            let path = PathBuf::from(path);
            if seen.insert(path.clone())
                && let Ok(file) = crate::generated::open_regular(&path)
                && let Ok(text) = std::io::read_to_string(file)
                && let Some(nested) = shlex::split(&text)
            {
                pending.extend(nested.into_iter().rev());
            }
        } else if arg != forward {
            expanded.push(arg);
        }
    }
    std::borrow::Cow::Owned(expanded)
}

pub fn host_response_files() -> BTreeMap<PathBuf, Option<String>> {
    let drivers = [Lang::C, Lang::Cpp]
        .into_iter()
        .flat_map(|lang| host(lang).args());
    let flags = FLAGS.as_ref().ok().into_iter().flatten().flatten();
    response_files(drivers.chain(flags))
}

pub fn environment_identity() -> &'static str {
    static IDENTITY: LazyLock<String> = LazyLock::new(|| {
        let mut parts = Vec::new();
        for &variable in ENVIRONMENT_VARIABLES {
            let mut entry = format!("{variable}={:?}", std::env::var_os(variable));
            if let Some(paths) = resolved_search_paths().get(variable) {
                entry.push_str(&format!(" -> {paths:?}"));
            }
            parts.push(entry);
        }
        if let Some(cluster) = cluster::identity() {
            parts.push(format!("HPC={cluster}"));
        }
        if let Some(identity) = std::env::var_os(ENV_FILE_ID) {
            parts.push(format!("{ENV_FILE_ID}={identity:?}"));
        }
        parts.join("\n")
    });
    &IDENTITY
}
