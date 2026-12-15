//! Every external code generator easypp runs, where to find it, and what to
//! install when it is missing.

use easypp_core::process;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;

/// Where a tool is installed.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Lookup {
    /// Qt 6 keeps most tools in libexecdir, which is not on PATH. Only
    /// searched when the project uses Qt 6 packages.
    Qt,
    /// KDE Frameworks 6 tools in their private library directories or PATH.
    Kf6,
    /// Keep a bare command name so PATH order doesn't affect command stamps.
    Path,
    /// Plugins and binding generators need a resolved executable.
    Executable,
    KdSoap,
}

// Keep each generator's executable, lookup policy and diagnostic together.
macro_rules! tools {
    ($($id:ident: $name:literal, $lookup:ident, $hint:literal;)*) => {
        #[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
        pub enum Tool { $($id),* }

        impl Tool {
            pub fn name(self) -> &'static str {
                match self { $(Self::$id => $name),* }
            }
            fn lookup(self) -> Lookup {
                match self { $(Self::$id => Lookup::$lookup),* }
            }
            fn install(self) -> &'static str {
                match self { $(Self::$id => concat!("install ", $hint)),* }
            }
        }
    };
}

tools! {
    Moc: "moc", Qt, "the Qt 6 base development tools";
    Uic: "uic", Qt, "the Qt 6 base development tools";
    Rcc: "rcc", Qt, "the Qt 6 base development tools";
    Qsb: "qsb", Qt, "the Qt 6 Shader Tools package";
    QDBusXml2Cpp: "qdbusxml2cpp", Qt, "the Qt 6 D-Bus development tools";
    QmlTypeRegistrar: "qmltyperegistrar", Qt, "the Qt 6 declarative development tools";
    QmlLint: "qmllint", Qt, "the Qt 6 declarative development tools";
    LConvert: "lconvert", Qt, "the Qt 6 Linguist tools";
    LRelease: "lrelease", Qt, "the Qt 6 Linguist tools";
    QtWaylandScanner: "qtwaylandscanner", Qt, "the Qt 6 Wayland development tools";
    WaylandScanner: "wayland-scanner", Path, "the Wayland development tools";
    KConfigCompiler: "kconfig_compiler_kf6", Kf6, "the KF6 Config development tools";
    Flex: "flex", Path, "flex and make sure it is on PATH";
    Bison: "bison", Path, "bison and make sure it is on PATH";
    Msgfmt: "msgfmt", Path, "the gettext tools";
    GlibCompileResources: "glib-compile-resources", Path, "the GLib development tools";
    GdbusCodegen: "gdbus-codegen", Executable, "the GLib development tools";
    Protoc: "protoc", Executable, "the Protocol Buffers compiler";
    ProtocGenC: "protoc-gen-c", Executable, "the protobuf-c compiler plugin";
    GrpcCppPlugin: "grpc_cpp_plugin", Executable, "the gRPC C++ compiler plugin";
    KdWsdl2Cpp: "kdwsdl2cpp", KdSoap, "the Qt 6 KD SOAP development tools";
    Wsdl2h: "wsdl2h", Executable, "the gSOAP development tools";
    SoapCpp2: "soapcpp2", Executable, "the gSOAP development tools";
}

impl Tool {
    pub fn is_qt(self) -> bool {
        self.lookup() == Lookup::Qt
    }

    /// Executable names in search order. Frameworks locate their own tools.
    pub fn path_names(self) -> Vec<&'static str> {
        match self.lookup() {
            Lookup::Qt | Lookup::Kf6 => Vec::new(),
            Lookup::KdSoap => vec!["kdwsdl2cpp-qt6", self.name()],
            Lookup::Path | Lookup::Executable => vec![self.name()],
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
            if tool.is_qt() && !uses_qt {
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
        self.found.keys().any(|tool| tool.is_qt())
    }

    pub fn iter(&self) -> impl Iterator<Item = (Tool, &Path)> {
        self.found
            .iter()
            .map(|(tool, path)| (*tool, path.as_path()))
    }
}

fn locate(tool: Tool, qt_dirs: &mut Option<Vec<PathBuf>>) -> Option<PathBuf> {
    let name = tool.name();
    match tool.lookup() {
        Lookup::KdSoap | Lookup::Executable => tool
            .path_names()
            .into_iter()
            .find_map(process::executable_in_path),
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
                .flat_map(|dir| [name, "kconfig_compiler6"].map(|n| dir.join(n)))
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
