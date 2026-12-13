use crate::{options::Options, process, source::Lang};
use std::sync::LazyLock;

static C: LazyLock<String> = LazyLock::new(|| select("CC", "clang", "gcc"));
static CPP: LazyLock<String> = LazyLock::new(|| select("CXX", "clang++", "g++"));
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

fn select(variable: &str, clang: &str, gcc: &str) -> String {
    std::env::var(variable)
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| {
            if process::in_path(clang) || !process::in_path(gcc) {
                clang
            } else {
                gcc
            }
            .into()
        })
}

pub fn host(lang: Lang) -> &'static str {
    match lang {
        Lang::C => &C,
        Lang::Cpp => &CPP,
        Lang::Cuda => "nvcc",
    }
}

pub fn driver(opts: &Options, lang: Lang) -> &'static str {
    if opts.cross.is_some() {
        return match lang {
            Lang::C => "clang",
            Lang::Cpp => "clang++",
            Lang::Cuda => "nvcc",
        };
    }
    host(lang)
}

pub fn validate_flags() -> Result<(), String> {
    FLAGS.as_ref().map(|_| ()).map_err(Clone::clone)
}

pub fn compile_flags(lang: Lang) -> impl Iterator<Item = &'static String> {
    let flags = FLAGS.as_ref().expect("validated toolchain flags");
    flags[0]
        .iter()
        .chain(&flags[if lang == Lang::C { 1 } else { 2 }])
}

pub fn link_flags() -> &'static [String] {
    &FLAGS.as_ref().expect("validated toolchain flags")[3]
}

pub fn clang_cpp() -> bool {
    static CLANG: LazyLock<bool> = LazyLock::new(|| {
        host(Lang::Cpp) == "clang++"
            || std::process::Command::new(host(Lang::Cpp))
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
        parts.join("\n")
    });
    &IDENTITY
}
