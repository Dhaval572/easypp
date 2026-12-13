//! Every external code generator easypp runs, where to find it, and what to
//! install when it is missing.

use easypp_core::process;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Tool {
    Moc,
    Uic,
    Rcc,
    Qsb,
    QDBusXml2Cpp,
    QmlTypeRegistrar,
    QmlLint,
    LConvert,
    LRelease,
    QtWaylandScanner,
    WaylandScanner,
    KConfigCompiler,
    Flex,
    Bison,
    Msgfmt,
    GlibCompileResources,
    GdbusCodegen,
    Protoc,
    ProtocGenC,
    GrpcCppPlugin,
    KdWsdl2Cpp,
    Wsdl2h,
    SoapCpp2,
}

/// Where a tool is installed.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Lookup {
    /// Qt 6 keeps most tools in libexecdir, which is not on PATH. Only
    /// searched when the project uses Qt 6 packages.
    Qt,
    /// KDE Frameworks 6 tools in their private library directories or PATH.
    Kf6,
    /// Run by name from PATH.
    Path,
}

impl Tool {
    pub fn name(self) -> &'static str {
        match self {
            Self::Moc => "moc",
            Self::Uic => "uic",
            Self::Rcc => "rcc",
            Self::Qsb => "qsb",
            Self::QDBusXml2Cpp => "qdbusxml2cpp",
            Self::QmlTypeRegistrar => "qmltyperegistrar",
            Self::QmlLint => "qmllint",
            Self::LConvert => "lconvert",
            Self::LRelease => "lrelease",
            Self::QtWaylandScanner => "qtwaylandscanner",
            Self::WaylandScanner => "wayland-scanner",
            Self::KConfigCompiler => "kconfig_compiler_kf6",
            Self::Flex => "flex",
            Self::Bison => "bison",
            Self::Msgfmt => "msgfmt",
            Self::GlibCompileResources => "glib-compile-resources",
            Self::GdbusCodegen => "gdbus-codegen",
            Self::Protoc => "protoc",
            Self::ProtocGenC => "protoc-gen-c",
            Self::GrpcCppPlugin => "grpc_cpp_plugin",
            Self::KdWsdl2Cpp => "kdwsdl2cpp",
            Self::Wsdl2h => "wsdl2h",
            Self::SoapCpp2 => "soapcpp2",
        }
    }

    fn lookup(self) -> Lookup {
        match self {
            Self::Moc
            | Self::Uic
            | Self::Rcc
            | Self::Qsb
            | Self::QDBusXml2Cpp
            | Self::QmlTypeRegistrar
            | Self::QmlLint
            | Self::LConvert
            | Self::LRelease
            | Self::QtWaylandScanner => Lookup::Qt,
            Self::KConfigCompiler => Lookup::Kf6,
            Self::WaylandScanner
            | Self::Flex
            | Self::Bison
            | Self::Msgfmt
            | Self::GlibCompileResources
            | Self::GdbusCodegen
            | Self::Protoc
            | Self::ProtocGenC
            | Self::GrpcCppPlugin
            | Self::KdWsdl2Cpp
            | Self::Wsdl2h
            | Self::SoapCpp2 => Lookup::Path,
        }
    }

    /// What to install when the tool is missing.
    fn install(self) -> &'static str {
        match self {
            Self::Moc | Self::Uic | Self::Rcc => "install the Qt 6 base development tools",
            Self::Qsb => "install the Qt 6 Shader Tools package",
            Self::QDBusXml2Cpp => "install the Qt 6 D-Bus development tools",
            Self::QmlTypeRegistrar | Self::QmlLint => {
                "install the Qt 6 declarative development tools"
            }
            Self::LConvert | Self::LRelease => "install the Qt 6 Linguist tools",
            Self::QtWaylandScanner => "install the Qt 6 Wayland development tools",
            Self::WaylandScanner => "install the Wayland development tools",
            Self::KConfigCompiler => "install the KF6 Config development tools",
            Self::Flex => "install flex and make sure it is on PATH",
            Self::Bison => "install bison and make sure it is on PATH",
            Self::Msgfmt => "install the gettext tools",
            Self::GlibCompileResources | Self::GdbusCodegen => "install the GLib development tools",
            Self::Protoc => "install the Protocol Buffers compiler",
            Self::ProtocGenC => "install the protobuf-c compiler plugin",
            Self::GrpcCppPlugin => "install the gRPC C++ compiler plugin",
            Self::KdWsdl2Cpp => "install the Qt 6 KD SOAP development tools",
            Self::Wsdl2h | Self::SoapCpp2 => "install the gSOAP development tools",
        }
    }
}

/// A tool some input needs, and the feature to name when it is missing.
#[derive(Clone, Debug)]
pub struct Need {
    pub tool: Tool,
    pub feature: String,
}

impl Need {
    pub fn new(tool: Tool, feature: impl Into<String>) -> Self {
        Self {
            tool,
            feature: feature.into(),
        }
    }
}

/// The generators a project needs, located once during discovery.
#[derive(Clone, Debug, Default)]
pub struct Tools {
    found: BTreeMap<Tool, PathBuf>,
}

impl Tools {
    /// Locate every needed tool. `owner` names the component for errors;
    /// `uses_qt` tells whether the project's includes resolved to Qt 6.
    pub fn resolve<'a>(
        needs: impl IntoIterator<Item = (&'a str, Need)>,
        uses_qt: bool,
    ) -> Result<Self, String> {
        let mut tools = Self::default();
        let mut qt_dirs = None;
        for (owner, need) in needs {
            if tools.found.contains_key(&need.tool) {
                continue;
            }
            let tool = need.tool;
            if tool.lookup() == Lookup::Qt && !uses_qt {
                return Err(format!(
                    "'{owner}' needs Qt code generation, but no Qt installation \
                     was found through its #includes and pkg-config"
                ));
            }
            let path = locate(tool, &mut qt_dirs).ok_or_else(|| {
                format!("{} needs {}; {}", need.feature, tool.name(), tool.install())
            })?;
            tools.found.insert(tool, path);
        }
        // Linting is a separate command, so a missing linter is reported there.
        if tools.uses_qt()
            && let Some(path) = locate(Tool::QmlLint, &mut qt_dirs)
        {
            tools.found.insert(Tool::QmlLint, path);
        }
        Ok(tools)
    }

    /// Tools at known paths, for tests.
    pub fn from_paths(paths: impl IntoIterator<Item = (Tool, PathBuf)>) -> Self {
        Self {
            found: paths.into_iter().collect(),
        }
    }

    pub fn find(&self, tool: Tool) -> Option<&Path> {
        self.found.get(&tool).map(PathBuf::as_path)
    }

    /// A tool that discovery already validated.
    pub fn path(&self, tool: Tool) -> &Path {
        self.find(tool)
            .unwrap_or_else(|| panic!("{} was not validated", tool.name()))
    }

    pub fn uses_qt(&self) -> bool {
        self.found.keys().any(|tool| tool.lookup() == Lookup::Qt)
    }

    pub fn iter(&self) -> impl Iterator<Item = (Tool, &Path)> {
        self.found
            .iter()
            .map(|(tool, path)| (*tool, path.as_path()))
    }
}

fn locate(tool: Tool, qt_dirs: &mut Option<Vec<PathBuf>>) -> Option<PathBuf> {
    let name = tool.name();
    if tool == Tool::KdWsdl2Cpp {
        return ["kdwsdl2cpp-qt6", name]
            .into_iter()
            .find_map(process::executable_in_path);
    }
    if matches!(
        tool,
        Tool::Wsdl2h
            | Tool::SoapCpp2
            | Tool::Protoc
            | Tool::ProtocGenC
            | Tool::GrpcCppPlugin
            | Tool::GdbusCodegen
    ) {
        return process::executable_in_path(name);
    }
    match tool.lookup() {
        // Commands keep the bare name so they do not change with PATH order.
        Lookup::Path => process::in_path(name).then(|| PathBuf::from(name)),
        Lookup::Qt => qt_dirs
            .get_or_insert_with(qt_tool_dirs)
            .iter()
            .find_map(|dir| {
                [name.to_owned(), format!("{name}-qt6")]
                    .iter()
                    .map(|name| dir.join(name))
                    .find(|path| path.is_file())
            }),
        Lookup::Kf6 => {
            let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
                .map(|paths| std::env::split_paths(&paths).collect())
                .unwrap_or_default();
            for prefix in ["/usr", "/usr/local"] {
                for sub in ["lib/kf6", "lib64/kf6", "libexec/kf6", "bin"] {
                    dirs.push(Path::new(prefix).join(sub));
                }
            }
            dirs.iter()
                .flat_map(|dir| ["kconfig_compiler_kf6", "kconfig_compiler6"].map(|n| dir.join(n)))
                .find(|path| path.is_file())
        }
    }
}

fn qt_tool_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = ["libexecdir", "bindir"]
        .iter()
        .filter_map(|var| {
            let out = crate::system::pkg_config_command()
                .args([&format!("--variable={var}"), "Qt6Core"])
                .stdin(Stdio::null())
                .output()
                .ok()?;
            let dir = String::from_utf8_lossy(&out.stdout).trim().to_string();
            (out.status.success() && !dir.is_empty()).then(|| PathBuf::from(dir))
        })
        .collect();
    if let Some(paths) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&paths));
    }
    dirs
}
