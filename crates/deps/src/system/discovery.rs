//! Compiler search paths, pkg-config metadata, and the discovery cache snapshot.

use super::{Flags, LinkInput, declared_library_names, flag_dirs, linker_arguments};
use crate::dependency::pc_paths;
use easypp_core::{cross, generated, process, source::Lang, toolchain};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::{ffi::OsStr, fs};

/// Bump whenever the header-to-library rules change, so cached answers from
/// older rules are thrown away (it is part of the fingerprint).
const RULES_VERSION: u32 = 22; // Discover native macOS and Windows linker inputs.

const FALLBACK_INCLUDE_DIRS: &[&str] = &["/usr/local/include", "/usr/include"];
const EXTRA_LIB_DIRS: &[&str] = &[
    "/usr/local/lib",
    "/usr/local/lib64",
    "/usr/lib",
    "/usr/lib64",
    "/lib",
    "/lib64",
];
const FALLBACK_PC_DIRS: &[&str] = &[
    "/usr/local/lib/pkgconfig",
    "/usr/local/share/pkgconfig",
    "/usr/lib/pkgconfig",
    "/usr/lib64/pkgconfig",
    "/usr/share/pkgconfig",
];

#[derive(Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
#[cfg_attr(test, derive(Default))]
pub struct Package {
    pub name: String,
    /// `-I` folders from Cflags, minus the compiler's default ones.
    pub include_dirs: Vec<PathBuf>,
    pub cflags: Vec<String>,
    pub libs: Vec<String>,
    /// Library names declared by this provider before expanding dependencies.
    pub declared_libraries: Vec<String>,
}

/// Everything learned by asking clang and reading pkg-config files. This is
/// the slow part of start-up (tens of milliseconds), so it is cached per
/// project and only redone when [`Snapshot::fingerprint`] changes.
#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct Snapshot {
    /// The compiler's `#include <...>` search list.
    pub include_dirs: Vec<PathBuf>,
    /// The C++ standard library and compiler built-ins: never a library to link.
    pub builtin_dirs: Vec<PathBuf>,
    /// Folders searched for shared libraries, import libraries and static archives.
    pub lib_dirs: Vec<PathBuf>,
    /// Folders the linker searches without any additional flags from Easypp.
    pub default_lib_dirs: Vec<PathBuf>,
    /// Folders searched for `.pc` files, existing or not.
    pub pc_dirs: Vec<PathBuf>,
    pub packages: Vec<Package>,
    /// Imported target to owning CMake package, including nonstandard SDK roots.
    pub cmake_packages: BTreeMap<String, String>,
    pub pkg_config: bool,
    #[serde(default)]
    pub target_tools: Vec<PathBuf>,
}

impl Snapshot {
    pub(super) fn detect_with_host_cache() -> Self {
        let Some(path) = host_cache_path() else {
            return Self::detect();
        };
        #[derive(serde::Deserialize, serde::Serialize)]
        struct Cached<S> {
            fingerprint: u64,
            snapshot: S,
        }
        if let Some(cached) = generated::read_cache::<Cached<Self>>(&path)
            && cached.fingerprint == cached.snapshot.fingerprint()
        {
            return cached.snapshot;
        }

        let snapshot = Self::detect();
        let cached = Cached {
            fingerprint: snapshot.fingerprint(),
            snapshot: &snapshot,
        };
        if let Ok(content) = generated::encode_cache(&path, &cached) {
            let _ = generated::write_if_changed(&path, &content);
        }
        snapshot
    }

    fn compiler_paths(
        include_dirs: Vec<PathBuf>,
        default_lib_dirs: Vec<PathBuf>,
        builtin: impl Fn(&Path) -> bool,
    ) -> Self {
        let builtin_dirs = include_dirs
            .iter()
            .filter(|dir| dir.components().any(|c| c.as_os_str() == "c++") || builtin(dir))
            .cloned()
            .collect();
        Self {
            include_dirs,
            builtin_dirs,
            lib_dirs: default_lib_dirs.clone(),
            default_lib_dirs,
            ..Self::default()
        }
    }

    pub fn detect() -> Self {
        let mut includes = compiler_include_dirs(None);
        if includes.is_empty() {
            includes = existing(FALLBACK_INCLUDE_DIRS.iter().map(PathBuf::from));
        }
        let resource = capture(
            toolchain::host(Lang::C)
                .command()
                .arg("-print-resource-dir"),
        )
        .and_then(|out| fs::canonicalize(out.trim()).ok());
        // -print-search-dirs can omit -L arguments. The linker searches them
        // before its default paths, including for SDKs installed outside /usr.
        let flags = toolchain::link_flags();
        let mut libs: Vec<_> = linker_arguments(flags)
            .filter_map(|arg| match arg {
                LinkInput::Search(path) => Some(path.to_owned()),
                _ => None,
            })
            .collect();
        libs.extend(compiler_lib_dirs(toolchain::host(Lang::Cpp), flags));
        let mut snapshot = Self::compiler_paths(includes, libs, |dir| {
            resource.as_ref().is_some_and(|root| dir.starts_with(root))
        });
        for dir in existing(EXTRA_LIB_DIRS.iter().map(PathBuf::from)) {
            if !snapshot.lib_dirs.contains(&dir) {
                snapshot.lib_dirs.push(dir);
            }
        }
        snapshot.pkg_config = process::in_path("pkg-config");
        snapshot.load_packages();
        crate::kde::packages(&mut snapshot);
        snapshot
    }

    pub(super) fn detect_cross(target: &cross::Target) -> Self {
        let includes = compiler_include_dirs(Some(target));
        let in_sdk = |dir: &Path| {
            target
                .sysroot
                .as_ref()
                .is_some_and(|root| dir.starts_with(root))
        };
        let mut libs = Vec::new();
        if target.sysroot.is_some() {
            for lang in [Lang::Cpp, Lang::C] {
                for dir in compiler_lib_dirs(target.driver(lang), &target.flags(lang)) {
                    if in_sdk(&dir) && !libs.contains(&dir) {
                        libs.push(dir);
                    }
                }
            }
        }
        let mut snapshot = Self::compiler_paths(includes, libs, |dir| !in_sdk(dir));
        snapshot.pc_dirs = target.pkg_config_dirs();
        // Keep pkg_config false so resolution uses only the flags captured for this sysroot.
        if let Some(mxe) = &target.mxe {
            snapshot.target_tools = vec![
                mxe.pkg_config.clone(),
                target.driver(Lang::C).program().into(),
                target.driver(Lang::Cpp).program().into(),
            ];
        }
        if target.mxe.is_some() || process::in_path("pkg-config") {
            snapshot.load_target_packages(target);
        }
        snapshot
    }

    fn load_target_packages(&mut self, target: &cross::Target) {
        let mut packages = BTreeMap::new();
        for path in self.pc_dirs.iter().flat_map(pc_paths) {
            if let Some(name) = path.file_stem().and_then(|stem| stem.to_str()) {
                packages.entry(name.to_owned()).or_insert(path);
            }
        }
        for (name, path) in packages {
            let Ok((cflags, libs)) = query_pkg_flags(&name, || target.pkg_config(&self.pc_dirs))
            else {
                continue;
            };
            let include_dirs = flag_dirs(&cflags, "-I")
                .map(Path::to_owned)
                .filter(|path| !self.include_dirs.contains(path))
                .collect();
            self.packages.push(Package {
                name,
                include_dirs,
                cflags,
                libs,
                declared_libraries: parse_pc(&path)
                    .map(|(package, _)| package.declared_libraries)
                    .unwrap_or_default(),
            });
        }
    }

    /// The project database, host cache and dependency probes must all
    /// invalidate the same packages, including metadata edited in place.
    pub fn fingerprint(&self) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};

        let mut key = DefaultHasher::new();
        (env!("CARGO_PKG_VERSION"), RULES_VERSION, pkg_config_paths()).hash(&mut key);
        for program in ["clang", "clang++", "pkg-config"] {
            process::program_identity(program).hash(&mut key);
        }
        for lang in [Lang::C, Lang::Cpp] {
            toolchain::host(lang).identity().hash(&mut key);
        }
        toolchain::environment_identity().hash(&mut key);
        toolchain::host_response_files().hash(&mut key);
        let dirs = self
            .include_dirs
            .iter()
            .chain(&self.lib_dirs)
            .chain(&self.pc_dirs);
        // Qt installs private headers under the public module's include directory.
        // Include that directory in the fingerprint so installing them refreshes
        // an existing project's snapshot.
        let qt_dirs: BTreeSet<_> = self
            .packages
            .iter()
            .filter(|package| package.name.starts_with("Qt6") && !package.name.contains("::"))
            .flat_map(|package| &package.include_dirs)
            .collect();
        let files: BTreeSet<_> = self.pc_dirs.iter().flat_map(pc_paths).collect();
        for path in dirs.chain(qt_dirs).chain(&files).chain(&self.target_tools) {
            path.hash(&mut key);
            process::input_metadata(path)
                .ok()
                .map(|(metadata, changed)| (changed, metadata.len()))
                .hash(&mut key);
        }
        key.finish()
    }

    fn config_dirs(&self, prefix: &Path) -> impl Iterator<Item = PathBuf> {
        super::sdk_library_dirs(prefix, &self.lib_dirs)
            .chain([prefix.join("share")])
            .map(|path| path.join("cmake"))
    }

    /// Take the package spelling from an installed config. Never run CMake
    /// during discovery. Generated projects test for the actual imported target.
    pub(super) fn component_package(&self, prefix: &Path, namespace: &str) -> Option<String> {
        if !namespace
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_')
        {
            return None;
        }
        let mut names = BTreeSet::new();
        for root in self.config_dirs(prefix) {
            let Ok(entries) = fs::read_dir(root) else {
                continue;
            };
            for entry in entries.flatten() {
                let dir = entry.file_name();
                let Some(dir) = dir.to_str() else { continue };
                let name = super::package_api_version(dir).map_or(dir, |(name, _)| name);
                if name.eq_ignore_ascii_case(namespace)
                    && (entry.path().join(format!("{name}Config.cmake")).is_file()
                        || entry
                            .path()
                            .join(format!("{}-config.cmake", name.to_ascii_lowercase()))
                            .is_file())
                {
                    names.insert(name.to_owned());
                }
            }
        }
        if names.len() == 1 {
            names.pop_first()
        } else {
            None
        }
    }

    fn load_packages(&mut self) {
        self.pc_dirs = pkg_config_paths();
        if let Some(paths) = std::env::var_os("PKG_CONFIG_LIBDIR") {
            self.pc_dirs.extend(std::env::split_paths(&paths));
        } else if self.pkg_config
            && let Some(paths) =
                capture(Command::new("pkg-config").args(["--variable", "pc_path", "pkg-config"]))
        {
            self.pc_dirs
                .extend(paths.trim().split(':').map(PathBuf::from));
        } else {
            self.pc_dirs
                .extend(FALLBACK_PC_DIRS.iter().map(PathBuf::from));
        }

        let mut seen = HashSet::new();
        for dir in &self.pc_dirs {
            let mut files: Vec<_> = pc_paths(dir).collect();
            files.sort();
            for file in files {
                let Some((mut package, version)) = parse_pc(&file) else {
                    continue;
                };
                // Earlier folders win, like pkg-config itself.
                if !seen.insert(package.name.clone()) {
                    continue;
                }
                if let Some(private) = qt_private_package(&package, &version) {
                    self.packages.push(private);
                }
                package
                    .include_dirs
                    .retain(|d| !self.include_dirs.contains(d));
                self.packages.push(package);
            }
        }
    }
}

fn qt_private_package(public: &Package, version: &str) -> Option<Package> {
    let module = public.name.strip_prefix("Qt6")?;
    if !super::is_numeric_version(version) {
        return None;
    }
    let include = format!("Qt{module}");
    let dir = public
        .include_dirs
        .iter()
        .find(|dir| dir.ends_with(&include))?;
    let private = qt_private_dir(dir, OsStr::new(version))?;
    Some(Package {
        name: format!("Qt6::{module}Private"),
        include_dirs: vec![private],
        cflags: Vec::new(),
        libs: Vec::new(),
        declared_libraries: public.declared_libraries.clone(),
    })
}

pub(super) fn qt_private_dir(module: &Path, version: &OsStr) -> Option<PathBuf> {
    let name = module.file_name()?.to_str()?;
    if !name.starts_with("Qt") {
        return None;
    }
    let dir = module.join(version);
    dir.join(name).join("private").is_dir().then_some(dir)
}

fn split_flags(s: &str) -> Vec<String> {
    let mut flags = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' if quote != Some('\'') => word.push(chars.next().unwrap_or(ch)),
            '\'' | '"' if quote == Some(ch) => quote = None,
            '\'' | '"' if quote.is_none() => quote = Some(ch),
            ch if ch.is_whitespace() && quote.is_none() => {
                if !word.is_empty() {
                    flags.push(std::mem::take(&mut word));
                }
            }
            ch => word.push(ch),
        }
    }
    if !word.is_empty() {
        flags.push(word);
    }
    flags
}

fn existing(dirs: impl Iterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for dir in dirs {
        if let Ok(dir) = fs::canonicalize(&dir)
            && dir.is_dir()
            && !out.contains(&dir)
        {
            out.push(dir);
        }
    }
    out
}

/// Merge the selected drivers' C++ and C include search lists in that order.
fn compiler_include_dirs(target: Option<&cross::Target>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for (lang, name) in [(Lang::Cpp, "c++"), (Lang::C, "c")] {
        let mut command;
        if let Some(target) = target {
            command = target.driver(lang).command();
            command.args(target.flags(lang));
        } else {
            command = toolchain::host(lang).command();
            command.args(toolchain::compile_flags(lang));
        }
        let Ok(out) = command
            .args(["-E", "-x", name, "-", "-v"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .output()
        else {
            continue;
        };
        dirs.extend(
            String::from_utf8_lossy(&out.stderr)
                .lines()
                .skip_while(|l| !l.starts_with("#include <...> search starts here:"))
                .skip(1)
                .take_while(|l| !l.starts_with("End of search list."))
                .map(|l| PathBuf::from(l.trim())),
        );
    }
    existing(dirs.into_iter())
}

fn compiler_lib_dirs(driver: &toolchain::Compiler, flags: &[String]) -> Vec<PathBuf> {
    let Some(output) = capture(driver.command().args(flags).arg("-print-search-dirs")) else {
        return Vec::new();
    };
    output
        .lines()
        .find_map(|line| line.strip_prefix("libraries: ="))
        .map(|dirs| existing(std::env::split_paths(dirs)))
        .unwrap_or_default()
}

fn pkg_config_paths() -> Vec<PathBuf> {
    crate::dependency::pkg_config_dirs()
        .chain(
            std::env::var_os("PKG_CONFIG_PATH")
                .iter()
                .flat_map(std::env::split_paths),
        )
        .collect()
}

/// Follow managed packages and explicit SDK paths without scanning the
/// host's entire system package index on every editor poll.
pub fn watched_packages(target: Option<&cross::Target>) -> BTreeSet<PathBuf> {
    let dirs = match target {
        Some(target) => target.pkg_config_dirs(),
        None => {
            let mut paths = pkg_config_paths();
            if let Some(extra) = std::env::var_os("PKG_CONFIG_LIBDIR") {
                paths.extend(std::env::split_paths(&extra));
            }
            paths
        }
    };
    dirs.into_iter().flat_map(pc_paths).collect()
}

fn host_cache_path() -> Option<PathBuf> {
    use std::hash::{DefaultHasher, Hash, Hasher};

    // Keep package-manager overlays and explicit compiler options, including relative
    // response files and search flags, in the checkout's existing cache.
    if crate::dependency::pkg_config_dirs().next().is_some()
        || [Lang::C, Lang::Cpp].into_iter().any(|lang| {
            !toolchain::host(lang).args().is_empty()
                || toolchain::compile_flags(lang).next().is_some()
        })
        || !toolchain::link_flags().is_empty()
    {
        return None;
    }
    if toolchain::SEARCH_PATHS
        .iter()
        .filter_map(std::env::var_os)
        .any(|value| std::env::split_paths(&value).any(|path| !path.is_absolute()))
    {
        return None;
    }

    if ["SDKROOT", "GCC_EXEC_PREFIX"]
        .iter()
        .filter_map(std::env::var_os)
        .any(|value| !value.is_empty() && !Path::new(&value).is_absolute())
    {
        return None;
    }

    let root = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .map(|home| {
                    home.join(if cfg!(target_os = "macos") {
                        "Library/Caches"
                    } else {
                        ".cache"
                    })
                })
        })?;
    let mut key = DefaultHasher::new();
    toolchain::host(Lang::C).identity().hash(&mut key);
    toolchain::host(Lang::Cpp).identity().hash(&mut key);
    toolchain::environment_identity().hash(&mut key);
    Some(
        root.join("easypp/toolchains")
            .join(format!("host-v1-{:016x}.json", key.finish())),
    )
}

pub(crate) fn pkg_config_command() -> Command {
    let mut command = Command::new("pkg-config");
    if let Ok(paths) = std::env::join_paths(pkg_config_paths()) {
        command.env("PKG_CONFIG_PATH", paths);
    }
    command
}

pub(crate) fn pkg_variable(name: &str, variable: &str) -> Option<Vec<u8>> {
    output(pkg_config_command().args([&format!("--variable={variable}"), name])).ok()
}

/// Version and metadata location reported by the same pkg-config setup used for builds.
pub fn package_metadata(
    name: &str,
    target: Option<&cross::Target>,
) -> (Option<String>, Option<String>) {
    let value = |option: &str| {
        let mut command = target.map_or_else(pkg_config_command, |target| {
            target.pkg_config(&target.pkg_config_dirs())
        });
        capture(command.args([option, name]))
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    };
    let version = value("--modversion");
    let metadata = value("--variable=pcfiledir").map(|dir| {
        Path::new(&dir)
            .join(format!("{name}.pc"))
            .to_string_lossy()
            .into_owned()
    });
    (version, metadata)
}

pub(crate) fn query_pkg_flag(
    mut command: Command,
    name: &str,
    flag: &str,
) -> Result<Vec<String>, String> {
    let bytes = output(command.args([flag, name]))?;
    Ok(split_flags(&String::from_utf8_lossy(&bytes)))
}

pub(super) fn query_pkg_flags(name: &str, command: impl Fn() -> Command) -> Result<Flags, String> {
    Ok((
        query_pkg_flag(command(), name, "--cflags")?,
        query_pkg_flag(command(), name, "--libs")?,
    ))
}

fn output(command: &mut Command) -> Result<Vec<u8>, String> {
    let out = command.output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    Ok(out.stdout)
}

fn capture(command: &mut Command) -> Option<String> {
    Some(String::from_utf8_lossy(&output(command).ok()?).into_owned())
}

/// Minimal `.pc` reader: variables, `Cflags:` and `Libs:`.
fn parse_pc(path: &Path) -> Option<(Package, String)> {
    let text = fs::read_to_string(path).ok()?;
    let name = path.file_stem()?.to_string_lossy().into_owned();
    let mut vars: HashMap<String, String> = HashMap::new();
    if let Some(dir) = path.parent() {
        vars.insert("pcfiledir".into(), dir.to_string_lossy().into_owned());
    }
    let (mut cflags, mut libs) = (String::new(), String::new());
    let mut version = String::new();

    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if let Some((key, value)) = line.split_once('=')
            && !key.contains(':')
        {
            vars.insert(key.trim().to_owned(), expand(value.trim(), &vars));
        } else if let Some((key, value)) = line.split_once(':') {
            let field = match key.trim() {
                "Cflags" | "CFlags" => &mut cflags,
                "Libs" => &mut libs,
                "Version" => &mut version,
                _ => continue,
            };
            *field = expand(value.trim(), &vars);
        }
    }

    let cflags = split_flags(&cflags);
    let include_dirs = existing(flag_dirs(&cflags, "-I").map(Path::to_owned));
    let libs = split_flags(&libs);
    Some((
        Package {
            name,
            include_dirs,
            cflags,
            declared_libraries: declared_library_names(&libs),
            libs,
        },
        version,
    ))
}

fn expand(value: &str, vars: &HashMap<String, String>) -> String {
    let mut out = String::new();
    let mut rest = value;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let Some(end) = rest[start..].find('}') else {
            break;
        };
        let key = &rest[start + 2..start + end];
        out.push_str(vars.get(key).map_or("", String::as_str));
        rest = &rest[start + end + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_pc_variables() {
        let mut vars = HashMap::new();
        vars.insert("prefix".to_string(), "/usr".to_string());
        vars.insert("includedir".to_string(), expand("${prefix}/include", &vars));
        assert_eq!(
            expand("-I${includedir}/SDL2 -D_REENTRANT", &vars),
            "-I/usr/include/SDL2 -D_REENTRANT"
        );
    }
    #[test]
    #[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
    fn resolves_private_headers_for_the_selected_qt_version() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let gui = root.join("QtGui");
        let core = root.join("QtCore");
        let current = "6.12.1";
        let header = "QtGui/private/qtx11extras_p.h";
        for path in [
            gui.join(current).join(header),
            gui.join("6.11.0").join(header),
        ] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "").unwrap();
        }
        fs::create_dir_all(core.join(current).join("QtCore/private")).unwrap();
        let public = Package {
            name: "Qt6Gui".into(),
            include_dirs: vec![gui.clone()],
            cflags: vec![
                format!("-I{}", gui.display()),
                format!("-I{}", core.display()),
            ],
            libs: vec!["-lQt6Gui".into(), "-lQt6Core".into()],
            declared_libraries: vec!["Qt6Gui".into()],
        };
        assert!(qt_private_package(&public, "6.12.0").is_none());
        let private = qt_private_package(&public, current).unwrap();
        let system = Snapshot {
            packages: vec![public, private],
            ..Default::default()
        }
        .into_system();
        let dependency = system.resolve(header).unwrap();
        assert_eq!(dependency.label(), "Qt6::GuiPrivate");
        let flags = system.compile_flags(&[dependency.clone()].into());
        assert!(flags.contains(&gui.join(current).to_string_lossy().into_owned()));
        assert!(flags.contains(&core.join(current).to_string_lossy().into_owned()));
        assert!(!flags.iter().any(|flag| flag.contains("6.11.0")));
        assert!(
            system
                .link_flags(&[dependency])
                .contains(&"-lQt6Gui".into())
        );
    }
}
