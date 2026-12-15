//! Generate client bindings for the qwayland-<protocol>.h includes in a component.

use crate::codegen::{Context, Plan, Role, Step, Tool};
use crate::system::System;
use easypp_core::layout;
use quick_xml::{Reader, events::Event};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;

#[derive(Clone, Debug)]
pub struct Input {
    name: String,
    xml: PathBuf,
    qt_bindings: bool,
}

#[derive(Default)]
struct Protocol {
    name: String,
    defines: BTreeSet<String>,
    references: BTreeSet<String>,
}

pub(crate) fn discover(
    files: &[PathBuf],
    includes: &mut BTreeSet<String>,
    system: &System,
) -> Result<Vec<Input>, String> {
    let names: Vec<_> = includes
        .iter()
        .filter_map(|header| protocol_name(header))
        .map(str::to_owned)
        .collect();
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let mut local = BTreeMap::<_, Vec<_>>::new();
    for file in files.iter().filter(|file| is_xml(file)) {
        if let Some(stem) = file.file_stem().and_then(|stem| stem.to_str()) {
            local.entry(stem).or_default().push(file);
        }
    }
    let mut installed = None;
    let mut inputs = Vec::new();
    let mut defines = BTreeSet::new();
    let mut references = BTreeSet::new();
    for name in names {
        let header = format!("qwayland-{name}.h");
        let xml = match local.get(name.as_str()).map(Vec::as_slice) {
            Some([file]) => (*file).clone(),
            Some(_) => return Err(format!("multiple project XML files match <qwayland-{name}.h>")),
            None if system.has_header(&header) => continue,
            None => installed
                .get_or_insert_with(installed_protocols)
                .get(&name)
                .cloned()
                .ok_or_else(|| {
                    format!(
                        "<qwayland-{name}.h> needs {name}.xml. Add the protocol XML to the component or install it in a Wayland protocol package under XDG_DATA_DIRS."
                    )
                })?,
        };
        let protocol = read_protocol(&xml)?
            .ok_or_else(|| format!("{} is missing a Wayland protocol name", xml.display()))?;
        if protocol.name != name {
            return Err(format!(
                "{} declares protocol '{}', expected '{name}' for <qwayland-{name}.h>",
                xml.display(),
                protocol.name
            ));
        }
        includes.remove(&header);
        defines.extend(protocol.defines);
        references.extend(protocol.references);
        inputs.push(Input {
            name,
            xml,
            qt_bindings: true,
        });
    }
    if !references.is_subset(&defines) {
        let installed = installed.get_or_insert_with(installed_protocols);
        resolve_interfaces(
            local.values().flatten().copied(),
            installed,
            &mut inputs,
            defines,
            references,
        )?;
    }
    Ok(inputs)
}

fn resolve_interfaces<'a>(
    local: impl Iterator<Item = &'a PathBuf>,
    installed: &'a BTreeMap<String, PathBuf>,
    inputs: &mut Vec<Input>,
    mut defines: BTreeSet<String>,
    mut references: BTreeSet<String>,
) -> Result<(), String> {
    // libwayland-client already provides the core protocol's interface descriptors.
    if let Some(core) = installed.get("wayland")
        && let Some(protocol) = read_protocol(core)?
    {
        defines.extend(protocol.defines);
    }
    if references.is_subset(&defines) {
        return Ok(());
    }

    let protocols: Vec<_> = local
        .chain(installed.values())
        .filter_map(|path| {
            let protocol = read_protocol(path).ok().flatten()?;
            Some((path, protocol))
        })
        .collect();
    let mut providers = BTreeMap::new();
    for (path, protocol) in &protocols {
        for interface in &protocol.defines {
            // Project XML precedes XML provided by the system.
            providers.entry(interface).or_insert((*path, protocol));
        }
    }

    while let Some(interface) = references.difference(&defines).next() {
        let (path, protocol) = providers.get(interface).ok_or_else(|| {
            format!("Wayland interface '{interface}' is referenced but no protocol XML defines it")
        })?;
        if inputs.iter().any(|input| input.name == protocol.name) {
            return Err(format!(
                "multiple XML files declare Wayland protocol '{}'",
                protocol.name
            ));
        }
        defines.extend(protocol.defines.iter().cloned());
        references.extend(protocol.references.iter().cloned());
        inputs.push(Input {
            name: protocol.name.clone(),
            xml: (*path).clone(),
            qt_bindings: false,
        });
    }
    Ok(())
}

fn protocol_name(header: &str) -> Option<&str> {
    let name = header.strip_prefix("qwayland-")?.strip_suffix(".h")?;
    valid_protocol_name(name).then_some(name)
}

fn valid_protocol_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn is_xml(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "xml")
}

fn read_protocol(file: &Path) -> Result<Option<Protocol>, String> {
    let mut reader =
        Reader::from_file(file).map_err(|error| format!("{}: {error}", file.display()))?;
    let mut buf = Vec::new();
    let mut protocol = Protocol::default();
    loop {
        let event = reader
            .read_event_into(&mut buf)
            .map_err(|error| format!("{}: {error}", file.display()))?;
        match event {
            Event::Start(node) | Event::Empty(node) => {
                let attribute = |key| -> Result<Option<String>, String> {
                    let value = node
                        .try_get_attribute(key)
                        .map_err(|error| format!("{}: {error}", file.display()))?;
                    value
                        .map(|attr| {
                            attr.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                                .map(|value| value.into_owned())
                        })
                        .transpose()
                        .map_err(|error| format!("{}: {error}", file.display()))
                };
                let tag = node.name();
                if protocol.name.is_empty() {
                    if tag.as_ref() != "protocol" {
                        return Ok(None);
                    }
                    let Some(name) = attribute("name")? else {
                        return Ok(None);
                    };
                    protocol.name = name.replace('_', "-");
                    if !valid_protocol_name(&protocol.name) {
                        return Err(format!(
                            "{} has an invalid Wayland protocol name",
                            file.display()
                        ));
                    }
                } else if tag.as_ref() == "interface"
                    && let Some(name) = attribute("name")?
                {
                    protocol.defines.insert(name);
                } else if tag.as_ref() == "arg"
                    && let Some(interface) = attribute("interface")?
                {
                    protocol.references.insert(interface);
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    Ok((!protocol.name.is_empty()).then_some(protocol))
}

fn installed_protocols() -> BTreeMap<String, PathBuf> {
    let mut protocol_dirs = Vec::new();
    for package in ["wayland-scanner", "wayland-protocols"] {
        if let Ok(result) = crate::system::pkg_config_command()
            .args(["--variable=pkgdatadir", package])
            .stdin(Stdio::null())
            .output()
            && result.status.success()
            && let Ok(dir) = std::str::from_utf8(&result.stdout)
            && !dir.trim().is_empty()
        {
            protocol_dirs.push(PathBuf::from(dir.trim()));
        }
    }
    let data_dirs = env::var_os("XDG_DATA_DIRS")
        .filter(|dirs| !dirs.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    for data_dir in env::split_paths(&data_dirs).filter(|dir| dir.is_absolute()) {
        let mut dirs: Vec<_> = fs::read_dir(data_dir)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry.file_name().to_str().is_some_and(|name| {
                    name == "wayland"
                        || name.ends_with("-wayland-protocols")
                        || name == "wayland-protocols"
                })
            })
            .map(|entry| entry.path())
            .collect();
        dirs.sort();
        protocol_dirs.extend(dirs);
    }
    let mut protocols = BTreeMap::new();
    for dir in protocol_dirs {
        for xml in layout::walk(&dir).into_iter().filter(|file| is_xml(file)) {
            if let Some(stem) = xml.file_stem().and_then(|stem| stem.to_str()) {
                protocols.entry(stem.to_owned()).or_insert(xml);
            }
        }
    }
    protocols
}

pub(crate) fn plan(plan: &mut Plan, inputs: &[Input], ctx: &Context) {
    for input in inputs {
        input.plan(plan, ctx.gen_dir, input.xml(), |tool| ctx.tools.path(tool));
    }
}

impl Input {
    pub fn xml(&self) -> &Path {
        &self.xml
    }

    pub fn plan<P: AsRef<Path>>(
        &self,
        plan: &mut Plan,
        gen_dir: &Path,
        xml: &Path,
        tool_path: impl Fn(Tool) -> P,
    ) {
        let name = &self.name;
        let scanner = tool_path(Tool::WaylandScanner);
        let header = gen_dir.join(format!("wayland-{name}-client-protocol.h"));
        let code = gen_dir
            .join("wayland-protocols")
            .join(format!("wayland-{name}-protocol.c"));
        for (mode, output, role) in [
            ("client-header", header, Role::Other),
            ("private-code", code, Role::Source),
        ] {
            plan.push(
                Step::new("wayland-scanner", scanner.as_ref(), xml, &output)
                    .role(role)
                    .args(["--include-core-only", mode])
                    .arg(xml)
                    .arg(&output),
            );
        }
        if !self.qt_bindings {
            return;
        }
        for (mode, extension, role) in [
            ("client-header", "h", Role::Other),
            ("client-code", "cpp", Role::Source),
        ] {
            let output = gen_dir.join(format!("qwayland-{name}.{extension}"));
            plan.push(
                Step::new(
                    "qtwaylandscanner",
                    tool_path(Tool::QtWaylandScanner).as_ref(),
                    xml,
                    output,
                )
                .role(role)
                .arg(mode)
                .arg(xml)
                .arg("--header-path=")
                .capture_stdout(),
            );
        }
    }
}
