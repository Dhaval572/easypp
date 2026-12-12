//! `easypp export-cmake`: writes a CMakeLists.txt that builds the project the
//! way easypp does, so a course can move on to CMake with a project the
//! students already know. Every folder becomes the CMake target it always was.

use easypp_build::{
    builder, cuda,
    project::{Kind, Library, Project, Target, shared_export_symbol},
};
use easypp_core::{generated, layout::LIBS_DIR, source::Lang};
use easypp_deps::{codegen, conan, glib, grammar, kde, qt, system::SysDep};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::path::{Path, PathBuf};

pub fn write(project: &Project, force: bool, shared: bool) -> Result<(), String> {
    if !project.gettext.is_empty() {
        return Err("CMake export does not support gettext catalog generation yet".into());
    }
    if project.modules.has_header_units() {
        return Err(
            "CMake export does not support C++ header units. Build this project with easypp."
                .into(),
        );
    }
    let path = project.root.join("CMakeLists.txt");
    let already_exists = "CMakeLists.txt already exists; use --force to replace it";
    if !force && path.symlink_metadata().is_ok() {
        return Err(already_exists.into());
    }
    validate_inputs(project)?;
    generated::publish(&path, &cmake(project, shared)?, force).map_err(|e| {
        if !force && e.kind() == std::io::ErrorKind::AlreadyExists {
            already_exists.into()
        } else {
            format!("cannot write CMakeLists.txt: {e}")
        }
    })
}

/// What a system dependency is called in CMake.
fn cmake_dep(dep: &SysDep) -> String {
    match dep {
        SysDep::Pkg(name) if kde::is_native(name) || name.starts_with("Qt6::") => name.clone(),
        SysDep::Pkg(name) if name.starts_with("Qt6") => format!("Qt6::{}", &name[3..]),
        SysDep::Pkg(name) => format!("PkgConfig::{}", pkg_var(name)),
        SysDep::Lib { name, .. } => name.clone(),
        SysDep::OpenMp => "OpenMP::OpenMP_CXX".into(),
        SysDep::CudaRuntime => "CUDA::cudart".into(),
    }
}

fn pkg_var(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect()
}

fn list(items: impl IntoIterator<Item = String>) -> String {
    items.into_iter().collect::<Vec<_>>().join(" ")
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'_' | b'.' | b'+' | b'-'))
}

fn check_name(name: &str) -> Result<(), String> {
    if !valid_name(name) {
        return Err(format!("cannot export {name:?} as a CMake name"));
    }
    Ok(())
}

fn check_literal(value: &str) -> Result<(), String> {
    // Lists and generator expressions can be interpreted after parsing,
    // even when their original argument was quoted.
    if value.contains([';', '\\']) || value.contains("$<") || value.chars().any(char::is_control) {
        return Err(format!(
            "cannot export {value:?} as a literal CMake argument"
        ));
    }
    Ok(())
}

fn check_path(path: &Path) -> Result<(), String> {
    check_literal(
        path.to_str()
            .ok_or_else(|| format!("cannot export non-UTF-8 CMake path {path:?}"))?,
    )
}

fn validate_inputs(project: &Project) -> Result<(), String> {
    let check_sources = |name: &str, sources: &[PathBuf], inputs: &codegen::Inputs| {
        check_name(name)?;
        let files = &inputs.qt;
        if inputs.uses_dbus() {
            return Err(format!(
                "cannot export {name:?}: CMake export does not support Qt D-Bus XML generation yet"
            ));
        }
        if inputs.uses_wayland() {
            return Err(format!(
                "cannot export {name:?}: CMake export does not support Qt Wayland protocol generation yet"
            ));
        }
        if inputs.uses_translations() {
            return Err(format!(
                "cannot export {name:?}: CMake export does not support Qt translation generation yet"
            ));
        }
        if inputs.uses_shaders() {
            return Err(format!(
                "cannot export {name:?}: CMake export does not support Qt shader compilation yet"
            ));
        }
        for source in sources
            .iter()
            .chain(&files.moc)
            .chain(&files.ui)
            .chain(&files.qrc)
            .chain(&inputs.kconfig)
            .chain(&inputs.gresource)
        {
            check_path(source)?;
        }
        if let Some(qml) = &files.qml {
            check_literal(&qml.prefix)?;
            check_path(&qml.base)?;
            for file in &qml.files {
                check_path(file)?;
            }
        }
        Ok::<_, String>(())
    };
    for lib in project.libs.values() {
        check_path(&lib.dir)?;
        if lib
            .codegen
            .qt
            .qml
            .as_ref()
            .is_some_and(|qml| qml.module.is_some())
        {
            return Err(format!(
                "cannot export {:?}: CMake export does not support named QML libraries yet",
                lib.name
            ));
        }
        check_sources(&lib.name, &lib.sources, &lib.codegen)?;
        for input in &lib.codegen.grammar {
            check_path(&input.path)?;
            check_grammar(input)?;
        }
    }
    for target in project.targets() {
        check_sources(&target.name, &target.sources, &target.codegen)?;
        for input in &target.codegen.grammar {
            check_path(&input.path)?;
            check_grammar(input)?;
        }
    }
    for dep in project
        .libs
        .values()
        .flat_map(|lib| &lib.system)
        .chain(project.targets().flat_map(|target| &target.system))
    {
        match dep {
            SysDep::Pkg(name) if kde::is_native(name) || name.starts_with("Qt6::") => {
                for part in name.split("::") {
                    check_name(part)?;
                }
            }
            SysDep::Pkg(name) => check_name(name)?,
            SysDep::Lib { name, dir } => {
                check_name(name)?;
                if let Some(dir) = dir {
                    check_path(dir)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn quoted_body(value: &str) -> String {
    value.replace('"', "\\\"").replace('$', "\\$")
}

fn quoted(value: &str) -> String {
    format!("\"{}\"", quoted_body(value))
}

fn path(p: &Path) -> String {
    quoted(&p.to_string_lossy())
}

fn cmake(project: &Project, shared: bool) -> Result<String, String> {
    let name = project.root.file_name().map_or("project".into(), |n| {
        n.to_string_lossy()
            .replace(|c: char| !c.is_ascii_alphanumeric(), "_")
    });
    let targets: Vec<&Target> = project.targets().collect();

    // Library target names: a library may share its name with a program
    // (examples/life has both), which CMake does not allow.
    let program_names: BTreeSet<&str> = targets.iter().map(|t| t.name.as_str()).collect();
    let lib_target: BTreeMap<&str, String> = project
        .libs
        .keys()
        .map(|n| {
            let target = if program_names.contains(n.as_str()) {
                format!("{n}_lib")
            } else {
                n.clone()
            };
            (n.as_str(), target)
        })
        .collect();

    let all_deps: BTreeSet<&SysDep> = project
        .libs
        .values()
        .flat_map(|l| l.system.iter())
        .chain(targets.iter().flat_map(|t| t.system.iter()))
        .collect();
    let mut qt: BTreeSet<String> = all_deps
        .iter()
        .filter_map(|d| match d {
            SysDep::Pkg(n) => n
                .strip_prefix("Qt6::")
                .or_else(|| n.strip_prefix("Qt6"))
                .map(str::to_owned),
            _ => None,
        })
        .collect();
    if all_deps
        .iter()
        .any(|d| matches!(d, SysDep::Pkg(n) if kde::is_native(n)))
    {
        qt.insert("Core".into());
    }
    let pkgs: Vec<&String> = all_deps
        .iter()
        .filter_map(|d| match d {
            SysDep::Pkg(n) if !n.starts_with("Qt6") && !kde::is_native(n) => Some(n),
            _ => None,
        })
        .collect();
    let lib_dirs: BTreeSet<String> = all_deps
        .iter()
        .filter_map(|d| match d {
            SysDep::Lib { dir: Some(dir), .. } => Some(path(dir)),
            _ => None,
        })
        .collect();

    let mut out = String::new();
    let w = &mut out;
    let _ = writeln!(
        w,
        "# Generated by `easypp export-cmake` from the project's folders and #includes."
    );
    let _ = writeln!(
        w,
        "# Each folder in src/libs, src/bin and src/tests is the target it was in easypp.\n"
    );
    let standard_modules = project.modules.standard_sources().next().is_some();
    let version = if standard_modules {
        "4.5"
    } else if project.modules.is_empty() {
        "3.25"
    } else {
        "3.28"
    };
    let _ = writeln!(w, "cmake_minimum_required(VERSION {version})");
    let cuda = if project.has_cuda_sources() {
        " CUDA"
    } else {
        ""
    };
    if !cuda.is_empty()
        && let Some(code) = project
            .cuda
            .as_ref()
            .and_then(cuda::Toolkit::architecture)
            .and_then(|arch| arch.strip_prefix("sm_"))
    {
        let _ = writeln!(
            w,
            "set(CMAKE_CUDA_ARCHITECTURES {code} CACHE STRING \"CUDA architectures\")"
        );
    }
    let _ = writeln!(w, "project({name} LANGUAGES C CXX{cuda})\n");
    if !cuda.is_empty() {
        let _ = writeln!(
            w,
            "set(CMAKE_CUDA_STANDARD {})\nset(CMAKE_CUDA_STANDARD_REQUIRED ON)\nset(CMAKE_CUDA_SEPARABLE_COMPILATION ON)",
            cuda::STANDARD
        );
    }
    if project.cuda.is_some() {
        let _ = writeln!(w, "find_package(CUDAToolkit REQUIRED)\n");
    }
    if standard_modules {
        let _ = writeln!(
            w,
            r#"if(NOT CMAKE_GENERATOR MATCHES "^Ninja($| Multi-Config$)")
  message(FATAL_ERROR "Standard library modules require a Ninja generator.")
endif()
if(NOT EXISTS "${{CMAKE_CXX_STDLIB_MODULES_JSON}}")
  message(FATAL_ERROR "The selected C++ toolchain does not provide a standard library module manifest.")
endif()
"#
        );
    }
    let _ = writeln!(
        w,
        "set(CMAKE_CXX_STANDARD 23)\nset(CMAKE_CXX_STANDARD_REQUIRED ON)\nset(CMAKE_CXX_EXTENSIONS OFF)"
    );
    let _ = writeln!(
        w,
        "set(CMAKE_C_STANDARD 17)\nset(CMAKE_C_STANDARD_REQUIRED ON)\nset(CMAKE_C_EXTENSIONS OFF)"
    );
    let _ = writeln!(w, "set(CMAKE_EXPORT_COMPILE_COMMANDS ON)");
    let _ = writeln!(
        w,
        "if(NOT CMAKE_BUILD_TYPE)\n  set(CMAKE_BUILD_TYPE Debug)\nendif()\n"
    );
    let _ = writeln!(
        w,
        "# The project's own code: every warning is an error. Third-party code: no warnings."
    );
    if project.cuda.is_some() {
        let _ = writeln!(
            w,
            "set(EASYPP_WARNINGS \"$<$<COMPILE_LANGUAGE:CUDA>:{}>\" \"$<$<NOT:$<COMPILE_LANGUAGE:CUDA>>:{}>\")\n",
            cuda::HOST_WARNINGS,
            builder::WARNINGS.join(";")
        );
    } else {
        let _ = writeln!(w, "set(EASYPP_WARNINGS {})\n", builder::WARNINGS.join(" "));
    }
    let _ = writeln!(
        w,
        "# Debug builds: AddressSanitizer and UBSan, as in easypp."
    );
    let sanitize = "$<$<CONFIG:Debug>:-fsanitize=address,undefined;-fno-sanitize-recover=undefined;-fno-omit-frame-pointer>";
    let _ = writeln!(
        w,
        "add_compile_options(\"$<$<NOT:$<COMPILE_LANGUAGE:CUDA>>:{sanitize}>\")\nadd_link_options(\"$<HOST_LINK:{sanitize}>\")"
    );
    let _ = writeln!(
        w,
        "# Leak reports about GUI/system libraries that keep memory until exit are suppressed."
    );
    let _ = writeln!(
        w,
        "set(EASYPP_SANITIZER_DEFAULTS ${{CMAKE_BINARY_DIR}}/easypp_sanitizer_defaults.c)"
    );
    let _ = writeln!(
        w,
        "file(WRITE ${{EASYPP_SANITIZER_DEFAULTS}} [=[\n{}]=])\n",
        builder::SANITIZER_DEFAULTS
    );

    if !lib_dirs.is_empty() {
        let _ = writeln!(w, "link_directories({})\n", list(lib_dirs.into_iter()));
    }
    if !pkgs.is_empty() {
        if pkgs.iter().any(|name| conan::provides(name))
            && let Some(dir) = conan::package_dir()
            && let Ok(dir) = dir.strip_prefix(&project.root)
        {
            check_path(dir)?;
            let _ = writeln!(
                w,
                "set(ENV{{PKG_CONFIG_PATH}} \"${{CMAKE_CURRENT_SOURCE_DIR}}/{}:$ENV{{PKG_CONFIG_PATH}}\")",
                quoted_body(&dir.to_string_lossy())
            );
        }
        let _ = writeln!(w, "find_package(PkgConfig REQUIRED)");
        for pkg in &pkgs {
            let _ = writeln!(
                w,
                "pkg_check_modules({} REQUIRED IMPORTED_TARGET {pkg})",
                pkg_var(pkg)
            );
        }
        let _ = writeln!(w);
    }
    if all_deps.contains(&SysDep::OpenMp) {
        let _ = writeln!(w, "find_package(OpenMP REQUIRED)\n");
    }
    if !qt.is_empty() {
        let _ = writeln!(
            w,
            "find_package(Qt6 REQUIRED COMPONENTS {})",
            list(qt.iter().cloned())
        );
        let _ = writeln!(
            w,
            "set(CMAKE_AUTOMOC ON)\nset(CMAKE_AUTOUIC ON)\nset(CMAKE_AUTORCC ON)\n"
        );
    }

    let native: BTreeSet<String> = all_deps
        .iter()
        .filter_map(|d| match d {
            SysDep::Pkg(n) if kde::is_native(n) => kde::package_name(n),
            _ => None,
        })
        .collect();
    for package in native {
        check_name(&package)?;
        let _ = writeln!(w, "find_package({package} REQUIRED)");
    }

    for name in &project.lib_order {
        library(
            w,
            project,
            project.libs.get(name).unwrap(),
            &lib_target,
            shared,
        );
    }

    if !project.tests.is_empty() {
        let _ = writeln!(w, "enable_testing()\n");
    }
    for target in &targets {
        program(w, project, target, &lib_target);
    }
    Ok(out)
}

fn kconfig_sources(w: &mut String, files: &codegen::Inputs, name: &str, sources: &mut Vec<String>) {
    if files.kconfig.is_empty() {
        return;
    }
    let var = format!("EASYPP_KCONFIG_{}", pkg_var(name));
    let _ = writeln!(w, "find_package(KF6Config REQUIRED)");
    let _ = writeln!(
        w,
        "kconfig_add_kcfg_files({var} {})",
        list(files.kconfig.iter().map(|p| path(p)))
    );
    sources.push(format!("${{{var}}}"));
}

fn module_sources(project: &Project, sources: &[std::path::PathBuf]) -> (Vec<String>, Vec<String>) {
    let (modules, ordinary): (Vec<_>, Vec<_>) = sources
        .iter()
        .partition(|src| project.modules.provides(src));
    (
        ordinary.into_iter().map(|src| path(src)).collect(),
        modules.into_iter().map(|src| path(src)).collect(),
    )
}

// These arguments already escape literal paths and may contain CMake variables.
fn cmake_arguments(args: impl IntoIterator<Item = impl AsRef<str>>) -> String {
    list(args.into_iter().map(|arg| format!("\"{}\"", arg.as_ref())))
}

fn check_grammar(input: &grammar::Input) -> Result<(), String> {
    if input.lang == Lang::Cpp {
        return Err(format!(
            "cannot export {}: CMake export does not support C++ grammar generation yet",
            input.path.display()
        ));
    }
    Ok(())
}

fn grammar_sources(
    w: &mut String,
    inputs: &[grammar::Input],
    target: &str,
    sources: &mut Vec<String>,
) -> Option<String> {
    if inputs.is_empty() {
        return None;
    }
    let dir = format!("${{CMAKE_CURRENT_BINARY_DIR}}/easypp-grammar/{target}");
    for input in inputs {
        let tool = input.generator.tool();
        let variable = format!("EASYPP_{}", tool.to_ascii_uppercase());
        let source = format!("{dir}/{}", quoted_body(&input.source_name()));
        let header = input
            .header_name()
            .map(|name| format!("{dir}/{}", quoted_body(&name)));
        let outputs = std::iter::once(&source)
            .chain(header.as_ref())
            .map(|path| format!("\"{path}\""))
            .collect::<Vec<_>>();
        let input_path = format!(
            "${{CMAKE_CURRENT_SOURCE_DIR}}/{}",
            quoted_body(&input.path.to_string_lossy())
        );
        let args = cmake_arguments(input.arguments(&source, header.as_deref(), &input_path));
        let _ = writeln!(w, "find_program({variable} {tool} REQUIRED)");
        let _ = writeln!(
            w,
            "add_custom_command(OUTPUT {} COMMAND \"${{CMAKE_COMMAND}}\" -E make_directory \"{dir}\" COMMAND \"${{{variable}}}\" {args} DEPENDS \"{input_path}\" VERBATIM)",
            list(outputs.iter().cloned())
        );
        let flags = grammar::C_FLAGS.join(";");
        let _ = writeln!(
            w,
            "set_source_files_properties(\"{source}\" PROPERTIES COMPILE_OPTIONS \"{flags}\")"
        );
        sources.extend(outputs);
    }
    Some(dir)
}

fn export_modules(w: &mut String, target: &str, visibility: &str, modules: Vec<String>) {
    if !modules.is_empty() {
        let _ = writeln!(
            w,
            "target_sources({target} {visibility} FILE_SET CXX_MODULES FILES {})",
            list(modules)
        );
    }
}

/// Listed so AUTOMOC and AUTOUIC see every Q_OBJECT header and .ui form.
fn autogen_sources(files: &qt::QtFiles) -> impl Iterator<Item = String> {
    files
        .moc_headers()
        .chain(files.ui.iter().map(PathBuf::as_path))
        .map(path)
}

fn library(
    w: &mut String,
    project: &Project,
    lib: &Library,
    names: &BTreeMap<&str, String>,
    shared: bool,
) {
    let target = &names[lib.name.as_str()];
    let (mut sources, modules) = module_sources(project, &lib.sources);
    let grammar_dir = grammar_sources(w, &lib.codegen.grammar, target, &mut sources);
    kconfig_sources(w, &lib.codegen, target, &mut sources);
    sources.extend(autogen_sources(&lib.codegen.qt));
    let deps: Vec<String> = lib
        .deps
        .iter()
        .map(|d| names[d.as_str()].clone())
        .chain(lib.system.iter().map(cmake_dep))
        .collect();
    let include_dir = if lib.third_party {
        let include = lib.dir.join("include");
        path(if include.is_dir() { &include } else { &lib.dir })
    } else {
        LIBS_DIR.to_string()
    };

    let _ = writeln!(w, "# {}", lib.dir.display());
    if sources.is_empty() && modules.is_empty() {
        let _ = writeln!(w, "add_library({target} INTERFACE)");
        let system = if lib.third_party { "SYSTEM " } else { "" };
        let _ = writeln!(
            w,
            "target_include_directories({target} {system}INTERFACE {include_dir})"
        );
        if !deps.is_empty() {
            let _ = writeln!(
                w,
                "target_link_libraries({target} INTERFACE {})",
                list(deps)
            );
        }
    } else {
        let kind = if shared { "SHARED" } else { "STATIC" };
        let _ = writeln!(w, "add_library({target} {kind} {})", list(sources));
        if let Some(dir) = grammar_dir {
            let _ = writeln!(w, "target_include_directories({target} PUBLIC \"{dir}\")");
        }
        export_modules(w, target, "PUBLIC", modules);
        if target != &lib.name {
            if shared {
                let symbol = shared_export_symbol(&lib.name);
                let _ = writeln!(
                    w,
                    "set_property(TARGET {target} PROPERTY DEFINE_SYMBOL {symbol})"
                );
            }
            let _ = writeln!(
                w,
                "set_target_properties({target} PROPERTIES OUTPUT_NAME {})",
                lib.name
            );
        }
        if lib.third_party {
            let _ = writeln!(
                w,
                "target_include_directories({target} SYSTEM PUBLIC {include_dir} ${{CMAKE_CURRENT_BINARY_DIR}})"
            );
            let _ = writeln!(w, "target_compile_options({target} PRIVATE -w)");
        } else {
            let _ = writeln!(
                w,
                "target_include_directories({target} PUBLIC {include_dir} ${{CMAKE_CURRENT_BINARY_DIR}})"
            );
            let _ = writeln!(
                w,
                "target_compile_options({target} PRIVATE ${{EASYPP_WARNINGS}})"
            );
        }
        if !deps.is_empty() {
            let _ = writeln!(w, "target_link_libraries({target} PUBLIC {})", list(deps));
        }
    }
    let _ = writeln!(w);
}

fn program(w: &mut String, project: &Project, target: &Target, names: &BTreeMap<&str, String>) {
    let (mut sources, modules) = module_sources(project, &target.sources);
    let grammar_dir = grammar_sources(w, &target.codegen.grammar, &target.name, &mut sources);
    kconfig_sources(w, &target.codegen, &target.name, &mut sources);
    sources.extend(autogen_sources(&target.codegen.qt));
    sources.extend(target.codegen.qt.qrc.iter().map(|p| path(p)));
    // Resources of used libraries go straight into the program, as in easypp:
    // inside a static library their registration would be dropped.
    for lib in &target.libs {
        sources.extend(project.libs[lib].codegen.qt.qrc.iter().map(|s| path(s)));
    }
    let manifests = target.codegen.gresource.iter().chain(
        target
            .libs
            .iter()
            .flat_map(|lib| &project.libs[lib].codegen.gresource),
    );
    for (i, manifest) in manifests.enumerate() {
        let name = glib::symbol(&target.name, i);
        let output = format!("${{CMAKE_CURRENT_BINARY_DIR}}/{name}.c");
        let depfile = format!("${{CMAKE_CURRENT_BINARY_DIR}}/{name}.d");
        let input = format!(
            "${{CMAKE_CURRENT_SOURCE_DIR}}/{}",
            quoted_body(&manifest.to_string_lossy())
        );
        let directory = format!(
            "${{CMAKE_CURRENT_SOURCE_DIR}}/{}",
            quoted_body(&manifest.parent().unwrap().to_string_lossy())
        );
        let tool = glib::TOOL;
        let args = cmake_arguments(glib::arguments(
            &name, &directory, &output, &depfile, &input,
        ));
        let _ = writeln!(
            w,
            "find_program(EASYPP_GLIB_COMPILE_RESOURCES {tool} REQUIRED)"
        );
        let _ = writeln!(
            w,
            "add_custom_command(OUTPUT \"{output}\" COMMAND \"${{EASYPP_GLIB_COMPILE_RESOURCES}}\" {args} DEPENDS \"{input}\" DEPFILE \"{depfile}\" VERBATIM)"
        );
        let _ = writeln!(
            w,
            "set_source_files_properties(\"{output}\" PROPERTIES COMPILE_OPTIONS -Wno-overlength-strings)"
        );
        sources.push(format!("\"{output}\""));
    }
    let deps: Vec<String> = target
        .libs
        .iter()
        .map(|l| names[l.as_str()].clone())
        .chain(target.system.iter().map(cmake_dep))
        .collect();

    let name = &target.name;
    let _ = writeln!(w, "add_executable({name} {})", list(sources));
    if let Some(dir) = grammar_dir {
        let _ = writeln!(w, "target_include_directories({name} PRIVATE \"{dir}\")");
    }
    if project.target_has_cuda_sources(target) {
        let _ = writeln!(
            w,
            "set_target_properties({name} PROPERTIES LINKER_LANGUAGE CXX CUDA_RUNTIME_LIBRARY Shared CUDA_RESOLVE_DEVICE_SYMBOLS ON)"
        );
    }
    if let Some(module) = target
        .codegen
        .qt
        .qml
        .as_ref()
        .and_then(|qml| qml.module.as_ref())
    {
        for dir in target.codegen.qt.qml_header_dirs() {
            let _ = writeln!(
                w,
                "target_include_directories({name} PRIVATE {})",
                path(dir)
            );
        }
        let _ = writeln!(
            w,
            "qt6_add_qml_module({name} URI {} VERSION {}.{} RESOURCE_PREFIX /qt/qml NO_PLUGIN NO_GENERATE_QMLDIR NO_CACHEGEN TYPEINFO {} OUTPUT_DIRECTORY \"${{CMAKE_CURRENT_BINARY_DIR}}/easypp-qml/{name}\")",
            module.uri,
            module.version.0,
            module.version.1,
            qt::QML_TYPEINFO
        );
    }
    let qml = target.codegen.qt.qml.iter().chain(
        target
            .libs
            .iter()
            .filter_map(|lib| project.libs[lib].codegen.qt.qml.as_ref()),
    );
    for (index, resources) in qml.enumerate() {
        let _ = writeln!(
            w,
            "qt6_add_resources({name} easypp_qml_{index} PREFIX {} BASE {} FILES",
            quoted(&resources.prefix),
            path(&resources.base)
        );
        for file in &resources.files {
            let _ = writeln!(w, "    {}", path(file));
        }
        let _ = writeln!(w, ")");
    }
    export_modules(w, name, "PRIVATE", modules);
    let _ = writeln!(
        w,
        "target_include_directories({name} PRIVATE {} ${{CMAKE_CURRENT_BINARY_DIR}})",
        LIBS_DIR
    );
    let _ = writeln!(
        w,
        "target_compile_options({name} PRIVATE ${{EASYPP_WARNINGS}})"
    );
    let _ = writeln!(
        w,
        "target_sources({name} PRIVATE $<$<CONFIG:Debug>:${{EASYPP_SANITIZER_DEFAULTS}}>)"
    );
    if !deps.is_empty() {
        let _ = writeln!(w, "target_link_libraries({name} PRIVATE {})", list(deps));
    }
    if target.kind == Kind::Test {
        let _ = writeln!(
            w,
            "add_test(NAME {name} COMMAND {name} WORKING_DIRECTORY ${{CMAKE_SOURCE_DIR}})"
        );
        let _ = writeln!(w, "set_tests_properties({name} PROPERTIES TIMEOUT 60)");
        if target.system.iter().any(qt::is_qt) {
            let environment = crate::testrun::QT_TEST_ENVIRONMENT
                .map(|(name, value)| format!("{name}=set:{value}"))
                .join(";");
            let _ = writeln!(
                w,
                "set_tests_properties({name} PROPERTIES ENVIRONMENT_MODIFICATION \"{environment}\")"
            );
        }
    }
    let _ = writeln!(w);
}
