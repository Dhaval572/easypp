//! Discover local SOAP client bindings from includes and WSDL files.

use crate::codegen::{Context, Need, Plan, Role, Stage, Step, Tool};
use crate::system::{SysDep, System};
use easypp_core::project_config::{SoapBackend, SoapBinding, header_name};
use easypp_core::source::Lang;
use quick_xml::{Reader, events::Event};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

pub const KD_CLIENT: &str = "KDSoap::kdsoap";
pub const KD_SERVER: &str = "KDSoap::kdsoap-server";
pub const KD_CMAKE_PACKAGE: &str = "KDSoap CONFIG NAMES KDSoap-qt6 KDSoap-Qt6 KDSoap";
pub const OUTPUT_DIR: &str = "soap";

#[derive(Clone, Debug)]
pub struct Input {
    wsdl: PathBuf,
    imports: Vec<PathBuf>,
    generator: Generator,
}

#[derive(Clone, Debug)]
enum Generator {
    Kdsoap {
        header: String,
        server: bool,
    },
    Gsoap {
        c: bool,
        proxies: Vec<String>,
        maps: Vec<String>,
        alias: Option<String>,
    },
}

impl Generator {
    fn headers(&self) -> Vec<&str> {
        match self {
            Self::Kdsoap { header, .. } => vec![header],
            Self::Gsoap {
                proxies,
                maps,
                alias,
                ..
            } => ["soapH.h", "soapStub.h"]
                .into_iter()
                .chain(proxies.iter().chain(maps).chain(alias).map(String::as_str))
                .collect(),
        }
    }
}

pub(crate) fn discover(
    component: &Path,
    files: &[PathBuf],
    includes: &mut BTreeSet<String>,
    settings: &[SoapBinding],
) -> Result<Vec<Input>, String> {
    let mut schemas: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for file in files
        .iter()
        .filter(|p| p.extension().is_some_and(|ext| ext == "wsdl"))
    {
        if let Some(stem) = file.file_stem().and_then(|s| s.to_str()) {
            schemas
                .entry(stem.to_owned())
                .or_default()
                .push(file.clone());
        }
    }
    let bindings: Vec<_> = settings
        .iter()
        .filter(|entry| {
            entry
                .component
                .as_deref()
                .map_or_else(|| files.contains(&entry.wsdl), |p| p == component)
        })
        .collect();
    if schemas.is_empty() && bindings.is_empty() {
        return Ok(Vec::new());
    }
    let context = || {
        format!(
            "{}: set wsdl, backend and header in [[soap]] in easypp.conf",
            component.display()
        )
    };
    let kd_server = includes.iter().any(|header| {
        header.starts_with("KDSoapServer/") || header.starts_with("KDSoapServerObjectInterface")
    });
    let mut selected = BTreeMap::new();
    for binding in bindings {
        let kind = match binding.backend {
            SoapBackend::Kdsoap => Generator::Kdsoap {
                header: binding.header.clone().unwrap_or_else(|| {
                    format!(
                        "wsdl_{}.h",
                        binding.wsdl.file_stem().unwrap().to_string_lossy()
                    )
                }),
                server: kd_server,
            },
            SoapBackend::Gsoap => gsoap(files, includes, binding.header.clone())?,
        };
        if selected.insert(binding.wsdl.clone(), kind).is_some() {
            return Err(format!(
                "{}: SOAP WSDL {} is configured twice",
                component.display(),
                binding.wsdl.display()
            ));
        }
    }
    let explicit = !selected.is_empty();
    for header in includes.iter().filter(|header| header_name(header)) {
        let Some(stem) = header
            .strip_prefix("wsdl_")
            .and_then(|s| s.strip_suffix(".h"))
        else {
            continue;
        };
        let Some(paths) = schemas.get(stem) else {
            continue;
        };
        if selected.values().any(|generator| matches!(generator, Generator::Kdsoap { header: name, .. } if name == header)) {
            continue;
        }
        let [path] = paths.as_slice() else {
            return Err(format!("multiple WSDLs match {header}. {}", context()));
        };
        if selected.contains_key(path) {
            return Err(format!(
                "{header} conflicts with the configured output for {}",
                path.display()
            ));
        }
        selected.insert(
            path.clone(),
            Generator::Kdsoap {
                header: header.clone(),
                server: kd_server,
            },
        );
    }
    let has_gsoap = selected
        .values()
        .any(|generator| matches!(generator, Generator::Gsoap { .. }));
    if !has_gsoap && includes.iter().any(|h| is_gsoap_header(h)) {
        let candidates: Vec<_> = schemas
            .values()
            .flatten()
            .filter(|p| !selected.contains_key(*p))
            .collect();
        let [wsdl] = candidates.as_slice() else {
            return Err(format!(
                "cannot choose a WSDL for the gSOAP headers. {}",
                context()
            ));
        };
        selected.insert((*wsdl).clone(), gsoap(files, includes, None)?);
    }
    if !explicit
        && selected.is_empty()
        && schemas
            .keys()
            .any(|stem| includes.contains(&format!("{stem}.h")))
    {
        return Err(format!("ambiguous SOAP header. {}", context()));
    }
    if selected
        .values()
        .filter(|g| matches!(g, Generator::Gsoap { .. }))
        .count()
        > 1
    {
        return Err(format!(
            "{}: gSOAP client bindings share generated symbols. Select one WSDL per component",
            component.display()
        ));
    }
    let mut headers = BTreeSet::new();
    let mut inputs = Vec::new();
    for (wsdl, generator) in selected {
        for header in generator.headers() {
            if !header_name(header) && !namespace_map(header) {
                return Err(format!(
                    "{}: invalid SOAP output filename {header:?}",
                    wsdl.display()
                ));
            }
            if !headers.insert(header.to_owned()) {
                return Err(format!(
                    "{}: multiple SOAP bindings generate {header}",
                    component.display()
                ));
            }
            if files
                .iter()
                .any(|p| p.file_name().is_some_and(|name| name == header))
            {
                return Err(format!(
                    "{}: {header} already exists in the component",
                    wsdl.display()
                ));
            }
            includes.remove(header);
        }
        if let Generator::Gsoap { .. } = generator {
            includes.remove("stdsoap2.h");
            includes.remove("gsoap/stdsoap2.h");
        }
        let imports = schema_imports(&wsdl)?;
        inputs.push(Input {
            wsdl,
            imports,
            generator,
        });
    }
    Ok(inputs)
}

fn namespace_map(include: &str) -> bool {
    include
        .strip_suffix(".nsmap")
        .is_some_and(|stem| header_name(&format!("{stem}.h")))
}

fn is_proxy(include: &str) -> bool {
    header_name(include) && include.starts_with("soap") && include.ends_with("Proxy.h")
}

fn is_gsoap_header(include: &str) -> bool {
    matches!(include, "soapH.h" | "soapStub.h") || is_proxy(include)
}

fn gsoap(
    files: &[PathBuf],
    includes: &BTreeSet<String>,
    header: Option<String>,
) -> Result<Generator, String> {
    let c = files.iter().any(|p| Lang::of(p) == Some(Lang::C))
        && !files.iter().any(|p| Lang::of(p) == Some(Lang::Cpp));
    let proxies: Vec<_> = includes
        .iter()
        .chain(&header)
        .filter(|h| is_proxy(h))
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if c && !proxies.is_empty() {
        return Err("gSOAP Proxy.h needs C++; include soapH.h for the C client API".into());
    }
    let maps = includes
        .iter()
        .filter(|header| namespace_map(header))
        .cloned()
        .collect();
    let alias = header.filter(|header| !is_gsoap_header(header));
    Ok(Generator::Gsoap {
        c,
        proxies,
        maps,
        alias,
    })
}

fn schema_imports(wsdl: &Path) -> Result<Vec<PathBuf>, String> {
    let root = std::env::current_dir()
        .map_err(|e| e.to_string())?
        .canonicalize()
        .map_err(|e| e.to_string())?;
    let mut pending = vec![wsdl.to_path_buf()];
    let mut seen = BTreeSet::new();
    while let Some(path) = pending.pop() {
        let real = path
            .canonicalize()
            .map_err(|e| format!("cannot resolve SOAP schema {}: {e}", path.display()))?;
        let file = real
            .strip_prefix(&root)
            .map_err(|_| format!("SOAP schema {} is outside the project", path.display()))?;
        if !seen.insert(file.to_path_buf()) {
            continue;
        }
        let text = fs::read_to_string(&path)
            .map_err(|e| format!("cannot read SOAP schema {}: {e}", path.display()))?;
        let error = |e| format!("{}: malformed SOAP schema: {e}", path.display());
        let mut reader = Reader::from_str(&text);
        loop {
            match reader.read_event().map_err(|e| error(e.to_string()))? {
                Event::Start(tag) | Event::Empty(tag)
                    if matches!(
                        tag.local_name().as_ref(),
                        "import" | "include" | "redefine" | "override"
                    ) =>
                {
                    for attr in tag.attributes() {
                        let attr = attr.map_err(|e| error(e.to_string()))?;
                        if !matches!(attr.key.as_ref(), "location" | "schemaLocation") {
                            continue;
                        }
                        let value = attr
                            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                            .map_err(|e| error(e.to_string()))?;
                        if value.is_empty() {
                            continue;
                        }
                        if value.contains(':') || Path::new(value.as_ref()).is_absolute() {
                            return Err(format!(
                                "{}: use a local relative path for SOAP import {value:?}",
                                path.display()
                            ));
                        }
                        pending.push(path.parent().unwrap_or(Path::new("")).join(value.as_ref()));
                    }
                }
                Event::Eof => break,
                _ => {}
            }
        }
    }
    seen.remove(wsdl);
    Ok(seen.into_iter().collect())
}

impl Input {
    pub fn path(&self) -> &Path {
        &self.wsdl
    }
    pub fn imports(&self) -> &[PathBuf] {
        &self.imports
    }

    pub fn headers(&self) -> Vec<&str> {
        self.generator.headers()
    }
    pub fn uses_qt(&self) -> bool {
        matches!(self.generator, Generator::Kdsoap { .. })
    }

    pub fn needs(&self) -> Vec<Need> {
        let tools: &[_] = if self.uses_qt() {
            &[Tool::KdWsdl2Cpp]
        } else {
            &[Tool::Wsdl2h, Tool::SoapCpp2]
        };
        tools
            .iter()
            .map(|&tool| Need::new(tool, self.wsdl.display().to_string()))
            .collect()
    }

    pub fn packages(&self, system: &System) -> Result<Vec<SysDep>, String> {
        let names: &[&str] = match self.generator {
            Generator::Kdsoap { server: true, .. } => &[KD_SERVER, KD_CLIENT, "Qt6Core"],
            Generator::Kdsoap { .. } => &[KD_CLIENT, "Qt6Core"],
            Generator::Gsoap { c: true, .. } => &["gsoap"],
            Generator::Gsoap { .. } => &["gsoap++"],
        };
        names
            .iter()
            .map(|name| {
                system.exact_package(name).ok_or_else(|| {
                    format!(
                        "{} needs the {name} development package",
                        self.wsdl.display()
                    )
                })
            })
            .collect()
    }

    pub fn plan(&self, plan: &mut Plan, ctx: &Context) {
        let out = ctx.gen_dir.join(OUTPUT_DIR);
        let gs = if self.uses_qt() {
            GsoapSupport::default()
        } else {
            GsoapSupport::installed(ctx.tools.path(Tool::Wsdl2h))
        };
        let header = self.build(
            plan,
            &out,
            |tool| ctx.tools.path(tool).to_string_lossy().into_owned(),
            Path::to_path_buf,
            &gs,
        );
        if let Some(header) = header {
            let stem = header.file_stem().unwrap().to_string_lossy();
            let moc = out.join(format!("moc_{stem}.cpp"));
            plan.push(crate::qt::moc_step(ctx, &header, moc).role(Role::Source));
        }
    }

    /// Plan schema generation with caller-provided tool names and source paths.
    /// Returns the header that needs Qt moc when using KD SOAP.
    pub fn build(
        &self,
        plan: &mut Plan,
        out: &Path,
        tool: impl Fn(Tool) -> String,
        source: impl Fn(&Path) -> PathBuf,
        gs: &GsoapSupport,
    ) -> Option<PathBuf> {
        let wsdl = source(&self.wsdl);
        let with_imports = |step: Step| {
            self.imports
                .iter()
                .fold(step, |step, path| step.depends_on(source(path)))
        };
        match &self.generator {
            Generator::Kdsoap { header, server } => {
                let header = out.join(header);
                let cpp = header.with_extension("cpp");
                let base = header.with_extension("");
                let mut step = Step::new("kdwsdl2cpp", tool(Tool::KdWsdl2Cpp), &wsdl, cpp)
                    .role(Role::Source)
                    .also_writes(&header)
                    .arg("--use-local-files-only");
                if *server {
                    step = step.arg("--server");
                }
                plan.push(with_imports(step.arg("--both").arg(base).arg(&wsdl)));
                Some(header)
            }
            Generator::Gsoap {
                c,
                proxies,
                maps,
                alias,
            } => {
                let interface = out.join("wsdl-interface.h");
                let mut wsdl_step =
                    Step::new("wsdl2h", tool(Tool::Wsdl2h), &wsdl, &interface).stage(Stage::Input);
                if *c {
                    wsdl_step = wsdl_step.arg("-c");
                }
                if let Some(typemap) = &gs.typemap {
                    wsdl_step = wsdl_step.arg("-t").arg(typemap).depends_on(typemap);
                }
                plan.push(with_imports(wsdl_step.arg("-o").arg(&interface).arg(&wsdl)));
                let ext = if *c { "c" } else { "cpp" };
                let mut step = Step::new(
                    "soapcpp2",
                    tool(Tool::SoapCpp2),
                    &interface,
                    out.join(format!("soapC.{ext}")),
                )
                .role(Role::Source)
                .also_writes(out.join("soapH.h"))
                .also_writes(out.join("soapStub.h"))
                .args(["-C", "-L", "-x", "-d"])
                .arg(out);
                if *c {
                    step = step.arg("-c");
                }
                if let Some(imports) = &gs.imports {
                    step = step.arg("-I").arg(imports);
                }
                if proxies.is_empty() {
                    step = step.also_compiles(out.join(format!("soapClient.{ext}")));
                } else {
                    step = step.arg("-j");
                    for proxy in proxies {
                        let header = out.join(proxy);
                        step = step
                            .also_compiles(header.with_extension("cpp"))
                            .also_writes(header);
                    }
                }
                for map in maps {
                    step = step.also_writes(out.join(map));
                }
                plan.push(step.arg(&interface));
                if let Some(alias) = alias {
                    plan.write(
                        out.join(alias),
                        "#pragma once\n#include \"soapH.h\"\n".into(),
                        Role::Other,
                    );
                }
                None
            }
        }
    }
}

#[derive(Default)]
pub struct GsoapSupport {
    pub typemap: Option<PathBuf>,
    pub imports: Option<PathBuf>,
}

impl GsoapSupport {
    fn installed(tool: &Path) -> Self {
        let dir = tool
            .parent()
            .and_then(Path::parent)
            .map(|p| p.join("share/gsoap"));
        let find = |name| {
            dir.iter()
                .cloned()
                .chain([
                    PathBuf::from("/usr/local/share/gsoap"),
                    PathBuf::from("/usr/share/gsoap"),
                ])
                .map(|dir| dir.join(name))
                .find(|path| path.exists())
        };
        Self {
            typemap: find("WS/typemap.dat"),
            imports: find("import"),
        }
    }
}
