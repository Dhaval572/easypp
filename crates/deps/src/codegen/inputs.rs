//! The code-generation inputs of one library or program.

use super::{Need, Plan, Tool, Tools};
use crate::qt::{self, QtFiles, dbus, shaders, translations, wayland};
use crate::system::{SysDep, System};
use crate::{glib, grammar, kde, protobuf, soap};
use easypp_core::project_config::SoapBinding;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Clone)]
pub struct Inputs {
    /// moc, uic, rcc and QML inputs.
    pub qt: QtFiles,
    /// KConfig `.kcfgc` files, each with a valid schema.
    pub kconfig: Vec<PathBuf>,
    pub dbus: Vec<dbus::Input>,
    pub translations: Vec<translations::Input>,
    pub wayland: Vec<wayland::Input>,
    pub shaders: Vec<shaders::Input>,
    pub gresource: Vec<PathBuf>,
    pub gdbus: Vec<glib::DbusInput>,
    pub grammar: Vec<grammar::Input>,
    pub protobuf: Vec<protobuf::Input>,
    pub soap: Vec<soap::Input>,
}

/// What a component's generators need to plan their commands.
pub struct Context<'a> {
    pub release: bool,
    pub tools: &'a Tools,
    /// The component's private output directory.
    pub gen_dir: &'a Path,
    /// The component's -I/-D flags, so moc sees macros and base classes.
    pub moc_flags: &'a [String],
    pub moc_predefines: &'a Path,
    pub collect_qml_metatypes: bool,
    pub foreign_qml_metatypes: &'a [PathBuf],
}

impl Inputs {
    /// `files` are the files the component owns under `base`. Headers that
    /// code generation provides are removed from `unresolved`.
    pub fn discover(
        base: &Path,
        files: &[PathBuf],
        moc: Vec<PathBuf>,
        unresolved: &mut BTreeSet<String>,
        system: &System,
        soap_bindings: &[SoapBinding],
    ) -> Result<Self, String> {
        let kconfig: Vec<_> = files
            .iter()
            .filter(|file| file.extension().is_some_and(|ext| ext == "kcfgc"))
            .cloned()
            .collect();
        for config in &kconfig {
            kde::kconfig_schema(config)?;
        }
        Ok(Self {
            qt: QtFiles::from_files(base, files, moc, unresolved)?,
            kconfig,
            dbus: dbus::discover(base, files)?,
            translations: translations::discover(base, files)?,
            wayland: wayland::discover(files, unresolved, system)?,
            shaders: shaders::discover(base, files),
            gresource: glib::manifests(files),
            gdbus: glib::discover_dbus(files, unresolved)?,
            grammar: grammar::discover(files)?,
            protobuf: protobuf::discover(base, files, unresolved),
            soap: soap::discover(base, files, unresolved, soap_bindings)?,
        })
    }

    /// Whether any input is generated with Qt or KDE tools.
    pub fn uses_qt(&self) -> bool {
        self.uses_moc() || !self.qt.ui.is_empty() || self.uses_rcc() || self.uses_wayland()
    }

    fn uses_rcc(&self) -> bool {
        !self.qt.qrc.is_empty()
            || self.qt.qml.is_some()
            || self.uses_translations()
            || self.uses_shaders()
    }

    pub fn is_empty(&self) -> bool {
        !self.uses_qt()
            && self.gresource.is_empty()
            && self.gdbus.is_empty()
            && self.grammar.is_empty()
            && self.protobuf.is_empty()
            && self.soap.is_empty()
    }

    pub fn uses_dbus(&self) -> bool {
        !self.dbus.is_empty()
    }

    pub fn uses_translations(&self) -> bool {
        !self.translations.is_empty()
    }

    pub fn uses_wayland(&self) -> bool {
        !self.wayland.is_empty()
    }

    pub fn uses_shaders(&self) -> bool {
        !self.shaders.is_empty()
    }

    pub fn uses_moc(&self) -> bool {
        !self.qt.moc.is_empty()
            || !self.kconfig.is_empty()
            || self.uses_dbus()
            || self.soap.iter().any(soap::Input::uses_qt)
    }

    /// Generators these inputs run.
    pub fn needs(&self) -> Vec<Need> {
        use Tool::*;

        let mut needs = Vec::new();
        let mut need = |used: bool, tool, feature: &str| {
            if used {
                needs.push(Need::new(tool, feature));
            }
        };
        let qt = "Qt code generation";
        need(self.uses_moc(), Moc, qt);
        need(!self.qt.ui.is_empty(), Uic, qt);
        need(self.uses_rcc(), Rcc, qt);
        need(self.uses_shaders(), Qsb, "Qt shader compilation");
        need(self.uses_dbus(), QDBusXml2Cpp, "Qt D-Bus generation");
        let named = self.qt.qml_module().is_some();
        need(named, QmlTypeRegistrar, "Named QML modules");
        need(self.uses_translations(), LRelease, "Qt translations");
        let convert = self
            .translations
            .iter()
            .any(translations::Input::needs_conversion);
        need(convert, LConvert, "Qt .po catalogs");
        let wayland = self.uses_wayland();
        need(wayland, WaylandScanner, "Wayland protocol generation");
        need(wayland, QtWaylandScanner, "Qt Wayland protocol generation");
        need(
            !self.kconfig.is_empty(),
            KConfigCompiler,
            "KConfig generation",
        );
        need(
            !self.gresource.is_empty(),
            GlibCompileResources,
            "GResource manifests",
        );
        need(!self.gdbus.is_empty(), GdbusCodegen, "GDBus bindings");

        let protobuf_c = self.protobuf.iter().any(protobuf::Input::uses_c_plugin);
        let grpc = self.protobuf.iter().any(protobuf::Input::uses_grpc);
        need(
            !self.protobuf.is_empty(),
            Protoc,
            "Protocol Buffer bindings",
        );
        need(protobuf_c, ProtocGenC, "C Protocol Buffer bindings");
        need(grpc, GrpcCppPlugin, "gRPC C++ bindings");
        needs.extend(self.grammar.iter().map(|input| {
            Need::new(
                input.generator.code_generator(),
                input.path.display().to_string(),
            )
        }));
        needs.extend(self.soap.iter().flat_map(soap::Input::needs));
        needs
    }

    /// Libraries the generated code uses, even when no source includes them.
    pub fn packages(&self, system: &System) -> Result<Vec<SysDep>, String> {
        let mut deps = Vec::new();
        let mut require = |name: &str, feature: &str| {
            let dep = system.package(name).ok_or_else(|| {
                format!("{feature} requires {name} development files (via pkg-config)")
            })?;
            deps.push(dep);
            Ok::<_, String>(())
        };
        if self.uses_wayland() {
            require("Qt6Core", "Qt Wayland protocol generation")?;
            require("wayland-client", "Qt Wayland protocol generation")?;
        }
        if self.uses_dbus() {
            require("Qt6DBus", "D-Bus XML generation")?;
        }
        if self.qt.qml.is_some() {
            require("Qt6Qml", "QML resource generation")?;
        }
        if self.uses_translations() || !self.qt.qrc.is_empty() || self.uses_shaders() {
            require("Qt6Core", "Qt resource generation")?;
        }
        if !self.gresource.is_empty() || !self.gdbus.is_empty() {
            require("gio-2.0", "GResource and GDBus generation")?;
        }
        deps.extend(protobuf::Input::packages(&self.protobuf, system)?);
        if !self.kconfig.is_empty() {
            deps.extend(system.resolve("KConfigSkeleton"));
        }
        for input in &self.soap {
            deps.extend(input.packages(system)?);
        }
        Ok(deps)
    }

    /// Include flags for the generated headers of a component, for itself and
    /// for everything that uses it.
    pub fn public_include_flags(&self, gen_dir: &Path) -> Vec<String> {
        let grammar_dir = gen_dir.join("grammar");
        let mut flags: Vec<_> = grammar::include_dirs(&self.grammar, &grammar_dir)
            .iter()
            .map(|dir| format!("-I{}", dir.display()))
            .collect();
        if self.uses_qt() || !self.gresource.is_empty() {
            flags.push(format!("-I{}", gen_dir.display()));
        }
        flags.extend(
            self.binding_dirs()
                .map(|dir| format!("-I{}", gen_dir.join(dir).display())),
        );
        flags
    }

    pub fn binding_dirs(&self) -> impl Iterator<Item = &'static str> {
        [
            (!self.soap.is_empty(), soap::OUTPUT_DIR),
            (!self.protobuf.is_empty(), protobuf::OUTPUT_DIR),
            (!self.gdbus.is_empty(), glib::DBUS_OUTPUT_DIR),
        ]
        .into_iter()
        .filter_map(|(used, dir)| used.then_some(dir))
    }

    /// Generated headers to publish, paired with their path inside the library's include directory.
    pub fn install_headers(&self) -> impl Iterator<Item = (&'static str, PathBuf)> + '_ {
        self.soap
            .iter()
            .flat_map(soap::Input::headers)
            .map(|name| (soap::OUTPUT_DIR, PathBuf::from(name)))
            .chain(
                self.protobuf
                    .iter()
                    .flat_map(protobuf::Input::headers)
                    .map(|header| (protobuf::OUTPUT_DIR, header)),
            )
            .chain(
                self.gdbus
                    .iter()
                    .map(|input| (glib::DBUS_OUTPUT_DIR, PathBuf::from(input.header()))),
            )
    }

    /// Include flags the component's own sources compile with.
    pub fn include_flags(&self, gen_dir: &Path) -> Vec<String> {
        let mut flags = self.public_include_flags(gen_dir);
        if self.uses_dbus() {
            // qdbusxml2cpp names its generated header relative to the project root.
            flags.extend(["-iquote".into(), ".".into()]);
        }
        if self.qt.qml_module().is_some() {
            flags.extend(
                self.qt
                    .qml_header_dirs()
                    .iter()
                    .map(|dir| format!("-I{}", dir.display())),
            );
        }
        flags
    }

    pub fn plan(&self, ctx: &Context) -> Plan {
        let mut plan = Plan::default();
        if self.uses_qt() {
            wayland::plan(&mut plan, &self.wayland, ctx);
            kde::plan_kconfig(&mut plan, &self.kconfig, ctx);
            for input in &self.dbus {
                input.plan(&mut plan, ctx);
            }
            qt::plan(&mut plan, &self.qt, &self.translations, ctx);
            let module = self.qt.qml_module();
            shaders::plan(&mut plan, &self.shaders, module, ctx);
        }
        glib::plan(&mut plan, &self.gresource, ctx);
        grammar::plan(&mut plan, &self.grammar, &ctx.gen_dir.join("grammar"));
        let headers = self.plan_bindings(
            &mut plan,
            |name| ctx.gen_dir.join(name),
            |tool| ctx.tools.path(tool).to_owned(),
            Path::to_owned,
            soap::GsoapSupport::installed,
        );
        for header in headers {
            let stem = header.file_stem().unwrap().to_string_lossy();
            let moc = header.with_file_name(format!("moc_{stem}.cpp"));
            plan.push(qt::moc_step(ctx, &header, moc).role(super::Role::Source));
        }
        plan
    }

    /// Both backends compile these sources with warnings suppressed. Return headers
    /// that require a native moc step or inclusion in CMake's AUTOMOC sources.
    pub fn plan_bindings(
        &self,
        plan: &mut Plan,
        dir: impl Fn(&str) -> PathBuf,
        tool: impl Fn(Tool) -> PathBuf,
        source: impl Fn(&Path) -> PathBuf,
        support: impl Fn(&Path) -> soap::GsoapSupport,
    ) -> Vec<PathBuf> {
        for input in &self.gdbus {
            input.plan(
                plan,
                &dir(glib::DBUS_OUTPUT_DIR),
                &tool(Tool::GdbusCodegen),
                source(&input.path),
            );
        }
        for input in &self.protobuf {
            input.plan(plan, &dir(protobuf::OUTPUT_DIR), &tool, &source);
        }
        self.soap
            .iter()
            .filter_map(|input| input.build(plan, &dir(soap::OUTPUT_DIR), &tool, &source, &support))
            .collect()
    }

    /// One line per generator, for `easypp info`.
    pub fn summary(&self) -> Vec<String> {
        let mut lines = Vec::new();
        let mut parts = Vec::new();
        for (tool, files) in [
            ("moc", &self.qt.moc),
            ("uic", &self.qt.ui),
            ("rcc", &self.qt.qrc),
            ("kconfig", &self.kconfig),
        ] {
            if !files.is_empty() {
                let names: Vec<String> = files
                    .iter()
                    .map(|f| f.file_name().unwrap().to_string_lossy().into_owned())
                    .collect();
                parts.push(format!("{tool} {}", names.join(" ")));
            }
        }
        if let Some(qml) = &self.qt.qml {
            parts.push(format!("qml: {} files", qml.files.len()));
        }
        for (tool, count, unit) in [
            (Tool::QDBusXml2Cpp, self.dbus.len(), "outputs"),
            (Tool::LRelease, self.translations.len(), "catalogs"),
            (Tool::QtWaylandScanner, self.wayland.len(), "protocols"),
        ] {
            if count > 0 {
                parts.push(format!("{}: {count} {unit}", tool.name()));
            }
        }
        if !parts.is_empty() {
            lines.push(format!("qt: {}", parts.join("; ")));
        }
        if self.uses_shaders() {
            lines.push(format!("qsb: {} shaders", self.shaders.len()));
        }
        for file in &self.gresource {
            lines.push(format!("GResource {}", file.display()));
        }
        for input in &self.grammar {
            lines.push(format!(
                "{} {}",
                input.generator.tool(),
                input.path.display()
            ));
        }
        for input in &self.gdbus {
            lines.push(format!("gdbus-codegen {}", input.path.display()));
        }
        for input in &self.protobuf {
            lines.push(format!("protoc {}", input.path.display()));
        }
        lines.extend(self.soap.iter().map(|input| {
            let tool = if input.uses_qt() {
                "kdwsdl2cpp"
            } else {
                "wsdl2h / soapcpp2"
            };
            format!("{tool} {}", input.path().display())
        }));
        lines
    }
}
