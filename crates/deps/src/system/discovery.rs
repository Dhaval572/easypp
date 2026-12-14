//! Compiler search paths, pkg-config metadata, and the discovery cache snapshot.

use super::{Flags, declared_library_names};
use easypp_core::{cross, process, source::Lang, toolchain};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::{ffi::OsStr, fs};

/// Bump whenever the header-to-library rules change, so cached answers from
/// older rules are thrown away (it is part of the fingerprint).
const RULES_VERSION: u32 = 16; // Recognize installed KD SOAP targets.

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
#[derive(Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct Snapshot {
    /// The compiler's `#include <...>` search list.
    pub include_dirs: Vec<PathBuf>,
    /// The C++ standard library and compiler built-ins: never a library to link.
    pub builtin_dirs: Vec<PathBuf>,
    /// Folders searched for `lib<name>.so` / `.a`.
    pub lib_dirs: Vec<PathBuf>,
    /// Folders the linker already searches without `-L`.
    pub default_lib_dirs: Vec<PathBuf>,
    /// Folders searched for `.pc` files, existing or not.
    pub pc_dirs: Vec<PathBuf>,
    pub packages: Vec<Package>,
    pub pkg_config: bool,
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
        if let Ok(file) = easypp_core::generated::open_regular(&path)
            && let Ok(cached) =
                serde_json::from_reader::<_, Cached<Self>>(std::io::BufReader::new(file))
            && cached.fingerprint == cached.snapshot.host_cache_fingerprint()
        {
            return cached.snapshot;
        }

        let snapshot = Self::detect();
        let cached = Cached {
            fingerprint: snapshot.host_cache_fingerprint(),
            snapshot: &snapshot,
        };
        if let Ok(content) = serde_json::to_string(&cached) {
            let _ = easypp_core::generated::write_if_changed(&path, &content);
        }
        snapshot
    }

    fn host_cache_fingerprint(&self) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};

        let mut key = DefaultHasher::new();
        self.fingerprint().hash(&mut key);
        // A new checkout must see edits to installed metadata made in place,
        // even when the containing directory's timestamp is unchanged.
        let files: BTreeSet<_> = self
            .pc_dirs
            .iter()
            .filter_map(|directory| fs::read_dir(directory).ok())
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "pc"))
            .collect();
        for path in files {
            path.hash(&mut key);
            process::file_stamp(Some(&path)).hash(&mut key);
        }
        key.finish()
    }

    pub fn detect() -> Snapshot {
        let mut include_dirs = compiler_include_dirs(None);
        if include_dirs.is_empty() {
            include_dirs = existing(FALLBACK_INCLUDE_DIRS.iter().map(PathBuf::from));
        }

        let resource_dir = capture(
            toolchain::host(Lang::C)
                .command()
                .arg("-print-resource-dir"),
        )
        .and_then(|out| fs::canonicalize(out.trim()).ok());
        let builtin_dirs = include_dirs
            .iter()
            .filter(|d| {
                d.components().any(|c| c.as_os_str() == "c++")
                    || resource_dir.as_ref().is_some_and(|r| d.starts_with(r))
            })
            .cloned()
            .collect();

        let default_lib_dirs =
            compiler_lib_dirs(toolchain::host(Lang::Cpp), toolchain::link_flags());
        let mut lib_dirs = default_lib_dirs.clone();
        for dir in existing(EXTRA_LIB_DIRS.iter().map(PathBuf::from)) {
            if !lib_dirs.contains(&dir) {
                lib_dirs.push(dir);
            }
        }

        let pkg_config = process::in_path("pkg-config");
        let mut snapshot = Snapshot {
            include_dirs,
            builtin_dirs,
            lib_dirs,
            default_lib_dirs,
            pc_dirs: Vec::new(),
            packages: Vec::new(),
            pkg_config,
        };
        snapshot.load_packages();
        let tracked = crate::kde::packages(&snapshot.lib_dirs, &mut snapshot.packages);
        snapshot.pc_dirs.extend(tracked);
        snapshot
    }

    pub(super) fn detect_cross(target: &cross::Target) -> Self {
        let flags = target.flags();
        let include_dirs = compiler_include_dirs(Some(&flags));
        let mut lib_dirs = compiler_lib_dirs(toolchain::cross_driver(Lang::C), &flags);
        lib_dirs.retain(|dir| dir.starts_with(&target.sysroot));
        let pc_dirs = target.pkg_config_dirs();
        let mut snapshot = Self {
            builtin_dirs: include_dirs
                .iter()
                .filter(|dir| {
                    !dir.starts_with(&target.sysroot)
                        || dir
                            .components()
                            .any(|component| component.as_os_str() == "c++")
                })
                .cloned()
                .collect(),
            include_dirs,
            default_lib_dirs: lib_dirs.clone(),
            lib_dirs,
            packages: Vec::new(),
            pc_dirs,
            // Store the resolved target flags in the snapshot. Do not query
            // the host pkg-config or fall back to unexpanded target .pc files.
            pkg_config: false,
        };
        if process::in_path("pkg-config") {
            snapshot.load_target_packages(target);
        }
        snapshot
    }

    fn load_target_packages(&mut self, target: &cross::Target) {
        let files = self
            .pc_dirs
            .iter()
            .filter_map(|dir| fs::read_dir(dir).ok())
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "pc"));
        let mut packages = BTreeMap::new();
        for path in files {
            if let Some(name) = path.file_stem().and_then(|stem| stem.to_str()) {
                packages.entry(name.to_owned()).or_insert(path);
            }
        }
        for (name, path) in packages {
            let Ok((cflags, libs)) = query_pkg_flags(&name, || target.pkg_config(&self.pc_dirs))
            else {
                continue;
            };
            let include_dirs = cflags
                .iter()
                .filter_map(|flag| flag.strip_prefix("-I"))
                .map(PathBuf::from)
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

    /// Cheap to compute: the tools' and folders' modification times. Installing
    /// or removing a library or package changes at least one of them.
    pub fn fingerprint(&self) -> String {
        let mut parts = vec![
            format!("easypp {} rules {RULES_VERSION}", env!("CARGO_PKG_VERSION")),
            format!("PKG_CONFIG_PATH={:?}", pkg_config_paths()),
        ];
        for program in ["clang", "clang++", "pkg-config"] {
            parts.push(process::program_identity(program));
        }
        parts.extend([
            toolchain::host(Lang::C).identity(),
            toolchain::host(Lang::Cpp).identity(),
        ]);
        parts.push(toolchain::environment_identity().to_owned());
        let dirs = self
            .include_dirs
            .iter()
            .chain(&self.lib_dirs)
            .chain(&self.pc_dirs);
        for dir in dirs {
            parts.push(format!(
                "{} {}",
                dir.display(),
                process::file_stamp(Some(dir))
            ));
        }
        // Qt installs private headers under the public module's include directory.
        // Include that directory in the fingerprint so installing them refreshes
        // an existing project's snapshot.
        let qt_dirs: BTreeSet<_> = self
            .packages
            .iter()
            .filter(|package| package.name.starts_with("Qt6") && !package.name.contains("::"))
            .flat_map(|package| &package.include_dirs)
            .collect();
        for dir in qt_dirs {
            parts.push(format!(
                "{} {}",
                dir.display(),
                process::file_stamp(Some(dir))
            ));
        }
        for file in crate::dependency::metadata_files() {
            parts.push(format!(
                "{} {}",
                file.display(),
                process::file_stamp(Some(&file))
            ));
        }
        parts.join("\n")
    }

    fn load_packages(&mut self) {
        let mut dirs = pkg_config_paths();
        if let Some(paths) = std::env::var_os("PKG_CONFIG_LIBDIR") {
            dirs.extend(std::env::split_paths(&paths));
        } else {
            match self
                .pkg_config
                .then(|| {
                    capture(Command::new("pkg-config").args([
                        "--variable",
                        "pc_path",
                        "pkg-config",
                    ]))
                })
                .flatten()
            {
                Some(path) => dirs.extend(path.trim().split(':').map(PathBuf::from)),
                None => dirs.extend(FALLBACK_PC_DIRS.iter().map(PathBuf::from)),
            }
        }

        self.pc_dirs = dirs.clone();
        let mut seen = HashSet::new();
        for dir in dirs {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            let mut files: Vec<PathBuf> = entries
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().is_some_and(|e| e == "pc"))
                .collect();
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
    if !version
        .split('.')
        .all(|part| !part.is_empty() && part.bytes().all(|ch| ch.is_ascii_digit()))
    {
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

pub(crate) fn split_flags(s: &str) -> Vec<String> {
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

/// Merge Clang's C++ and C include search lists in that order.
fn compiler_include_dirs(cross_flags: Option<&[String]>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for (lang, name) in [(Lang::Cpp, "c++"), (Lang::C, "c")] {
        let (driver, flags) = if let Some(flags) = cross_flags {
            (toolchain::cross_driver(Lang::C), flags.to_vec())
        } else {
            (
                toolchain::host(lang),
                toolchain::compile_flags(lang).cloned().collect(),
            )
        };
        for dir in include_dirs_for(driver, name, &flags) {
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
    }
    dirs
}

fn include_dirs_for(driver: &toolchain::Compiler, lang: &str, flags: &[String]) -> Vec<PathBuf> {
    let Ok(out) = driver
        .command()
        .args(flags)
        .args(["-E", "-x", lang, "-", "-v"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    let stderr = String::from_utf8_lossy(&out.stderr);
    let dirs = stderr
        .lines()
        .skip_while(|l| !l.starts_with("#include <...> search starts here:"))
        .skip(1)
        .take_while(|l| !l.starts_with("End of search list."))
        .map(|l| PathBuf::from(l.trim()));
    existing(dirs)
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
    crate::dependency::metadata_dirs()
        .iter()
        .filter(|path| path.is_dir())
        .cloned()
        .chain(
            std::env::var_os("PKG_CONFIG_PATH")
                .iter()
                .flat_map(std::env::split_paths),
        )
        .collect()
}

fn host_cache_path() -> Option<PathBuf> {
    use std::hash::{DefaultHasher, Hash, Hasher};

    // Keep package-manager overlays and explicit compiler options, including relative
    // response files and search flags, in the checkout's existing cache.
    if crate::dependency::metadata_dirs()
        .iter()
        .any(|dir| dir.is_dir())
        || [Lang::C, Lang::Cpp].into_iter().any(|lang| {
            !toolchain::host(lang).args().is_empty()
                || toolchain::compile_flags(lang).next().is_some()
        })
        || !toolchain::link_flags().is_empty()
    {
        return None;
    }
    let search_paths = [
        "CPATH",
        "C_INCLUDE_PATH",
        "CPLUS_INCLUDE_PATH",
        "LIBRARY_PATH",
        "PKG_CONFIG_PATH",
        "PKG_CONFIG_LIBDIR",
        "COMPILER_PATH",
    ];
    if search_paths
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

/// Version and metadata location reported by the same pkg-config setup used for builds.
pub fn package_metadata(
    name: &str,
    target: Option<&cross::Target>,
) -> (Option<String>, Option<String>) {
    let command = || {
        target.map_or_else(pkg_config_command, |target| {
            target.pkg_config(&target.pkg_config_dirs())
        })
    };
    let version = capture(command().args(["--modversion", name]))
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let metadata = capture(command().args(["--variable=pcfiledir", name]))
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .map(|directory| {
            Path::new(&directory)
                .join(format!("{name}.pc"))
                .to_string_lossy()
                .into_owned()
        });
    (version, metadata)
}

pub(super) fn query_pkg_flags(name: &str, command: impl Fn() -> Command) -> Result<Flags, String> {
    let query = |flag| {
        let out = command()
            .args([flag, name])
            .output()
            .map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
        Ok(split_flags(&String::from_utf8_lossy(&out.stdout)))
    };
    Ok((query("--cflags")?, query("--libs")?))
}

fn capture(command: &mut Command) -> Option<String> {
    let out = command.output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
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
        let colon = line.find(':');
        let equals = line.find('=');
        match (colon, equals) {
            (Some(c), e) if e.is_none_or(|e| c < e) => {
                let value = expand(line[c + 1..].trim(), &vars);
                match line[..c].trim() {
                    "Cflags" | "CFlags" => cflags = value,
                    "Libs" => libs = value,
                    "Version" => version = value,
                    _ => {}
                }
            }
            (_, Some(e)) => {
                let value = expand(line[e + 1..].trim(), &vars);
                vars.insert(line[..e].trim().to_string(), value);
            }
            _ => {}
        }
    }

    let cflags = split_flags(&cflags);
    let include_dirs = existing(
        cflags
            .iter()
            .filter_map(|f| f.strip_prefix("-I"))
            .map(PathBuf::from),
    );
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
        let root = std::env::temp_dir().join(format!("easypp-qt-private-{}", std::process::id()));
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
        let snapshot = Snapshot {
            include_dirs: vec![],
            builtin_dirs: vec![],
            lib_dirs: vec![],
            default_lib_dirs: vec![],
            pc_dirs: vec![],
            packages: vec![public, private],
            pkg_config: false,
        };
        let system = super::super::System::new(snapshot, HashMap::new(), HashMap::new());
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
        fs::remove_dir_all(root).unwrap();
    }
}
