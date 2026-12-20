//! Development metadata shared by the native installer and the CMake export.

use easypp_build::project::{Library, Project, private_header};
use easypp_core::source::has_header_extension;
use easypp_deps::{kde, system::SysDep};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};

pub(crate) fn cmake_version_file(version: &str) -> String {
    format!(
        "set(PACKAGE_VERSION \"{version}\")\n\
         set(PACKAGE_VERSION_COMPATIBLE FALSE)\n\
         set(PACKAGE_VERSION_EXACT FALSE)\n\
         if(NOT DEFINED PACKAGE_FIND_VERSION_RANGE AND PACKAGE_FIND_VERSION VERSION_EQUAL PACKAGE_VERSION)\n  \
         set(PACKAGE_VERSION_COMPATIBLE TRUE)\n  \
         set(PACKAGE_VERSION_EXACT TRUE)\n\
         endif()\n"
    )
}

pub(crate) fn project_name(project: &Project) -> String {
    project.root.file_name().map_or_else(
        || "project".into(),
        |name| {
            name.to_string_lossy()
                .replace(|c: char| !c.is_ascii_alphanumeric(), "_")
        },
    )
}

pub(crate) fn libraries(project: &Project) -> BTreeSet<&str> {
    project
        .libs
        .values()
        .filter(|lib| !lib.third_party)
        .flat_map(|lib| {
            std::iter::once(lib.name.as_str()).chain(lib.build.libs.iter().map(String::as_str))
        })
        .chain(
            project
                .bins
                .iter()
                .flat_map(|bin| bin.build.libs.iter().map(String::as_str)),
        )
        .collect()
}

pub(crate) fn header_dir(lib: &Library) -> PathBuf {
    if lib.third_party {
        Path::new("easypp/thirdparty").join(&lib.name)
    } else {
        PathBuf::from(&lib.name)
    }
}

/// Search roots used by pkg-config and both kinds of CMake consumers.
pub(crate) fn include_dirs(lib: &Library, base: &str) -> Vec<String> {
    if lib.third_party {
        vec![format!("{base}/easypp/thirdparty/{}", lib.name)]
    } else if lib.build.codegen.protobuf.is_empty() {
        vec![base.into()]
    } else {
        vec![base.into(), format!("{base}/{}", lib.name)]
    }
}

/// Native installation uses filesystem paths, CMake uses quoted expressions.
/// Both must install the same headers and reject the same name collisions.
pub(crate) fn headers<T>(
    project: &Project,
    lib: &Library,
    file: impl Fn(&Path) -> Result<T, String>,
    bindings: impl Iterator<Item = (PathBuf, T)>,
) -> Result<BTreeMap<PathBuf, T>, String> {
    let dir = header_dir(lib);
    let mut headers = BTreeMap::new();
    let mut add = |path: &Path, source| {
        if !lib.third_party && private_header(path) {
            return Ok(());
        }
        let dest = dir.join(path);
        if headers.insert(dest.clone(), source).is_some() {
            return Err(format!(
                "multiple headers would install to include/{}",
                dest.display()
            ));
        }
        Ok(())
    };
    let mut base = project.root.join(&lib.dir);
    let resolved = base
        .canonicalize()
        .map_err(|e| format!("cannot resolve {}: {e}", base.display()))?;
    // On Windows canonicalize also adds a verbatim path prefix. Compare
    // against the same spelling without following links inside the project.
    let expected = project
        .root
        .canonicalize()
        .map_err(|e| format!("cannot resolve {}: {e}", project.root.display()))?
        .join(&lib.dir);
    if resolved == expected {
        if lib.third_party {
            let include = project.root.join(&lib.include_root);
            if easypp_core::generated::directory_exists(&include).unwrap_or(false) {
                base = include;
            }
        }
        walk(&base, false, &mut |path, kind| {
            if kind.is_file() && has_header_extension(&path) {
                let relative = path.strip_prefix(&base).unwrap();
                add(relative, file(&path)?)?;
            }
            Ok(())
        })?;
    }
    for (relative, source) in bindings {
        add(&relative, source)?;
    }
    for (relative, source) in project.generated_files(&lib.dir) {
        if has_header_extension(source) {
            add(relative, file(source)?)?;
        }
    }
    Ok(headers)
}

/// Package trees must report unreadable entries and never follow symlinks.
pub(crate) fn walk(
    dir: &Path,
    include_hidden: bool,
    visit: &mut impl FnMut(PathBuf, fs::FileType) -> Result<(), String>,
) -> Result<(), String> {
    let error = |e| format!("cannot read {}: {e}", dir.display());
    for entry in fs::read_dir(dir).map_err(error)? {
        let entry = entry.map_err(error)?;
        if !include_hidden && entry.file_name().as_encoded_bytes().starts_with(b".") {
            continue;
        }
        let path = entry.path();
        #[cfg(windows)]
        if easypp_core::generated::is_reparse_point(&entry.metadata().map_err(error)?) {
            return Err(format!(
                "cannot install a reparse point at {}",
                path.display()
            ));
        }
        let kind = entry
            .file_type()
            .map_err(|e| format!("cannot inspect {}: {e}", path.display()))?;
        if kind.is_dir() {
            walk(&path, include_hidden, visit)?;
        } else {
            visit(path, kind)?;
        }
    }
    Ok(())
}

pub(crate) fn check_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.starts_with('-')
        || !name
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'_' | b'.' | b'+' | b'-'))
    {
        return Err(format!("cannot export {name:?} as a CMake name"));
    }
    Ok(())
}

pub(crate) fn check_literal(value: &str) -> Result<(), String> {
    // Lists and generator expressions can be interpreted after parsing,
    // even when their original argument was quoted.
    if value.contains([';', '\\']) || value.contains("$<") || value.chars().any(char::is_control) {
        return Err(format!(
            "cannot export {value:?} as a literal CMake argument"
        ));
    }
    Ok(())
}

pub(crate) fn check_path(path: &Path) -> Result<(), String> {
    let value = path
        .to_str()
        .ok_or_else(|| format!("cannot export non-UTF-8 CMake path {path:?}"))?;
    #[cfg(windows)]
    let value = &value.replace('\\', "/");
    check_literal(value)
}

pub(crate) fn quoted_body(value: &str) -> String {
    // CMake treats backslashes as escapes, including inside double quotes.
    // Non-path literals with backslashes are rejected by check_literal.
    #[cfg(windows)]
    let value = &value.replace('\\', "/");
    value.replace('"', "\\\"").replace('$', "\\$")
}

pub(crate) fn quoted(value: &str) -> String {
    format!("\"{}\"", quoted_body(value))
}

// check_name already restricts names to valid CMake target characters.
// Punctuation and case distinguish packages in the same build.
fn pkg_var(name: &str) -> String {
    format!("EASYPP_PC_{name}")
}

fn qt_component(name: &str) -> Option<&str> {
    name.strip_prefix("Qt6::")
        .or_else(|| name.strip_prefix("Qt6"))
}

fn cmake_dep(dep: &SysDep) -> String {
    match dep {
        SysDep::Pkg(name) if kde::is_native(name) => name.clone(),
        SysDep::Pkg(name) => qt_component(name).map_or_else(
            || format!("PkgConfig::{}", pkg_var(name)),
            |component| format!("Qt6::{component}"),
        ),
        SysDep::Lib { name, .. } => name.clone(),
        SysDep::Component {
            package,
            component,
            library,
            ..
        } => {
            // Resolve this again in the consuming project for installed targets.
            let target = format!("{package}::{component}");
            match library {
                Some(name) => format!("$<IF:$<TARGET_EXISTS:{target}>,{target},{name}>"),
                None => format!("$<TARGET_NAME_IF_EXISTS:{target}>"),
            }
        }
        // FindOpenMP provides flags per language. A consumer of the installed
        // package may enable just C or just C++, even for a mixed build.
        SysDep::OpenMp => {
            "$<TARGET_NAME_IF_EXISTS:OpenMP::OpenMP_C>;$<TARGET_NAME_IF_EXISTS:OpenMP::OpenMP_CXX>"
                .into()
        }
        SysDep::CudaRuntime => "CUDA::cudart".into(),
    }
}

/// Classify dependencies once for both the build tree and installed package.
#[derive(Default)]
pub(crate) struct CMakePackages<'a> {
    components: BTreeMap<&'a str, BTreeSet<&'a str>>,
    pub qt: BTreeSet<&'a str>,
    pub pc: BTreeMap<&'a str, &'a [String]>,
    native: BTreeSet<&'a str>,
    pub needs_qt_core: bool,
}

impl<'a> CMakePackages<'a> {
    pub fn collect(
        project: &'a Project,
        deps: impl Iterator<Item = &'a SysDep>,
    ) -> Result<Self, String> {
        let mut packages = Self::default();
        for dep in deps {
            match dep {
                SysDep::Component {
                    package,
                    component,
                    library,
                    ..
                } => {
                    check_name(package)?;
                    check_name(component)?;
                    if let Some(name) = library {
                        check_name(name)?;
                    }
                    packages
                        .components
                        .entry(package)
                        .or_default()
                        .insert(component);
                }
                SysDep::Pkg(name) if kde::is_native(name) => {
                    name.split("::").try_for_each(check_name)?;
                    packages.needs_qt_core = true;
                    if name.starts_with("KDSoap::") {
                        packages.native.insert(easypp_deps::soap::KD_CMAKE_PACKAGE);
                    } else if let Some(package) = project.cmake_packages.get(name) {
                        check_name(package)?;
                        packages.native.insert(package);
                    }
                }
                SysDep::Pkg(name) => {
                    if name.starts_with("Qt6::") {
                        name.split("::").try_for_each(check_name)?;
                    } else {
                        check_name(name)?;
                    }
                    if let Some(component) = qt_component(name) {
                        packages.qt.insert(component);
                    } else {
                        let abi = project.package_abi.get(name).map_or(&[][..], Vec::as_slice);
                        packages.pc.insert(name, abi);
                    }
                }
                SysDep::OpenMp => {
                    packages.native.insert("OpenMP");
                }
                SysDep::CudaRuntime => {
                    packages.native.insert("CUDAToolkit");
                }
                SysDep::Lib { name, dir, .. } => {
                    check_name(name)?;
                    if let Some(dir) = dir {
                        check_path(dir)?;
                    }
                }
            }
        }
        Ok(packages)
    }

    pub fn write(&self, w: &mut String, installed: bool) {
        let (find, required) = if installed {
            ("find_dependency", "")
        } else {
            ("find_package", " REQUIRED")
        };
        if !self.pc.is_empty() {
            let _ = writeln!(w, "{find}(PkgConfig{required})");
            let recognized = easypp_build::project::recognized_abi_flags()
                .collect::<Vec<_>>()
                .join("|");
            for (&name, &flags) in &self.pc {
                let var = pkg_var(name);
                let _ = writeln!(
                    w,
                    "pkg_check_modules({var} REQUIRED IMPORTED_TARGET {name})"
                );
                // A replacement SDK can add an ABI option or override one
                // already present. Compare sets, including the empty set.
                let expected = flags
                    .iter()
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(";");
                let _ = writeln!(
                    w,
                    r#"set({var}_ABI "${{{var}_CFLAGS_OTHER}}")
list(FILTER {var}_ABI INCLUDE REGEX "^({recognized})$")
list(REMOVE_DUPLICATES {var}_ABI)
list(SORT {var}_ABI)
if(NOT "${{{var}_ABI}}" STREQUAL "{expected}")
  message(FATAL_ERROR "Incompatible ABI for {name}. Expected [{expected}] but version ${{{var}_VERSION}} declares [${{{var}_ABI}}]. Check PKG_CONFIG_PATH.")
endif()
unset({var}_ABI)"#
                );
            }
        }
        for (package, names) in &self.components {
            let components = names.iter().copied().collect::<Vec<_>>().join(" ");
            let _ = writeln!(
                w,
                "find_package({package} CONFIG QUIET OPTIONAL_COMPONENTS {components})"
            );
        }
        if !self.qt.is_empty() {
            let components = self.qt.iter().copied().collect::<Vec<_>>().join(" ");
            let _ = writeln!(w, "{find}(Qt6{required} COMPONENTS {components})");
            if !installed {
                w.push_str(
                    "set(CMAKE_AUTOMOC ON)\nset(CMAKE_AUTOUIC ON)\nset(CMAKE_AUTORCC ON)\n\n",
                );
            }
        }
        for package in &self.native {
            let _ = writeln!(w, "{find}({package}{required})");
        }
    }
}

pub(crate) fn cmake_dependencies(
    w: &mut String,
    project: &Project,
    packages: &BTreeSet<&str>,
    shared: bool,
) -> Result<(), String> {
    for &name in packages {
        check_name(name)?;
    }
    let _ = writeln!(w, "include(CMakeFindDependencyMacro)");
    let deps = CMakePackages::collect(
        project,
        packages.iter().flat_map(|&name| {
            let lib = &project.libs[name];
            lib.build
                .system
                .iter()
                .filter(move |dep| !shared || !lib.visibility.private_system(dep))
        }),
    )?;
    deps.write(w, true);
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum LinkScope {
    Public,
    Interface,
    Private,
    StaticPrivate,
    LinkOnly,
}

impl LinkScope {
    pub fn keyword(self) -> &'static str {
        match self {
            Self::Public => "PUBLIC",
            Self::Interface | Self::LinkOnly => "INTERFACE",
            Self::Private | Self::StaticPrivate => "PRIVATE",
        }
    }
}

/// Emit the CMake link interface and return it for imported module metadata.
pub(crate) fn link_dependencies<'a>(
    w: &mut String,
    target: &str,
    scope: LinkScope,
    libraries: impl Iterator<Item = String>,
    deps: impl IntoIterator<Item = &'a SysDep> + Clone,
    directory: impl Fn(&Path) -> String,
) -> Vec<String> {
    let link_only = scope == LinkScope::LinkOnly;
    // A static archive has no link step. Its private -l dependencies
    // need their search directories at the final consumer's link step.
    let dir_scope = if scope == LinkScope::StaticPrivate {
        "INTERFACE"
    } else {
        scope.keyword()
    };
    let scope = scope.keyword();
    let dirs: BTreeSet<_> = deps
        .clone()
        .into_iter()
        .filter_map(|dep| match dep {
            SysDep::Lib { dir: Some(dir), .. } => Some(directory(dir)),
            _ => None,
        })
        .collect();
    if !dirs.is_empty() {
        let dirs = dirs.into_iter().collect::<Vec<_>>().join(" ");
        let _ = writeln!(w, "target_link_directories({target} {dir_scope} {dirs})");
    }
    let mut links: Vec<_> = libraries.chain(deps.into_iter().map(cmake_dep)).collect();
    if link_only {
        for link in &mut links {
            *link = link
                .split(';')
                .map(|item| format!("\"$<LINK_ONLY:{item}>\""))
                .collect::<Vec<_>>()
                .join(" ");
        }
    }
    if !links.is_empty() {
        let _ = writeln!(
            w,
            "target_link_libraries({target} {scope} {})",
            links.join(" ")
        );
    }
    links
}

pub(crate) fn abi_options(out: &mut String, target: &str, lib: &Library) {
    if !lib.abi_flags.is_empty() {
        let _ = writeln!(
            out,
            "target_compile_options({target} INTERFACE {})",
            lib.abi_flags.join(" ")
        );
    }
}

pub(crate) fn pkg_config(
    project: &Project,
    lib: &Library,
    dirs: &str,
    library: Option<&str>,
    sanitizer: &str,
    shared: bool,
) -> String {
    let name = &lib.name;
    let version = project.version.as_deref().unwrap_or("0");
    let mut out =
        format!("{dirs}\nName: {name}\nDescription: {name} library\nVersion: {version}\n");
    let mut requires: BTreeSet<_> = lib.public_libs().cloned().collect();
    let mut libs = Vec::new();
    let mut cflags = include_dirs(lib, "-I${includedir}");
    cflags.extend(lib.abi_flags.iter().cloned());
    if let Some(library) = library {
        libs.extend(["-L${libdir}".to_string(), library.to_owned()]);
        if !sanitizer.is_empty() {
            libs.push(sanitizer.to_string());
        }
    }
    if !shared {
        libs.extend(lib.private_link_flags.iter().map(|flag| pc_quote(flag)));
    }
    for dep in lib.public_system() {
        match dep {
            SysDep::Pkg(name) if kde::is_native(name) => continue,
            SysDep::Pkg(name) => {
                requires.insert(
                    qt_component(name)
                        .map_or_else(|| name.clone(), |component| format!("Qt6{component}")),
                );
            }
            SysDep::Lib { name, dir, .. } => {
                if let Some(dir) = dir {
                    libs.push(pc_quote(&format!("-L{}", dir.display())));
                }
                libs.push(format!("-l{name}"));
            }
            SysDep::Component { library, .. } => {
                libs.extend(library.iter().map(|name| format!("-l{name}")));
            }
            SysDep::OpenMp => {
                cflags.push("-fopenmp".into());
                libs.push("-fopenmp".into());
            }
            SysDep::CudaRuntime => {
                if let Some(cuda) = &project.cuda {
                    cflags.push(pc_quote(&format!("-I{}", cuda.include.display())));
                    libs.push(pc_quote(&format!("-L{}", cuda.lib.display())));
                }
                libs.push("-lcudart".into());
            }
        }
    }
    let (compile, link) = &lib.native_flags;
    cflags.extend(compile.iter().map(|flag| pc_quote(flag)));
    libs.extend(link.iter().map(|flag| pc_quote(flag)));
    let _ = writeln!(
        out,
        "Requires: {}",
        requires.into_iter().collect::<Vec<_>>().join(", ")
    );
    if !shared && !lib.private_link_packages.is_empty() {
        let packages = lib
            .private_link_packages
            .iter()
            .cloned()
            .collect::<Vec<_>>();
        let _ = writeln!(out, "Requires.internal: {}", packages.join(", "));
    }
    let _ = writeln!(out, "Libs: {}", libs.join(" "));
    let _ = writeln!(out, "Cflags: {}", cflags.join(" "));
    out
}

fn pc_quote(value: &str) -> String {
    format!(
        "\"{}\"",
        value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('$', "\\$")
    )
}
