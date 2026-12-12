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
pub(crate) struct Input {
    name: String,
    xml: PathBuf,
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
    for name in names {
        let header = format!("qwayland-{name}.h");
        let xml = match local.get(name.as_str()).map(Vec::as_slice) {
            Some([file]) => (*file).clone(),
            Some(_) => return Err(format!("multiple project XML files match <qwayland-{name}.h>")),
            None if system.has_header(&header) => continue,
            None => installed
                .get_or_insert_with(installed_protocols)
                .remove(&name)
                .ok_or_else(|| {
                    format!(
                        "<qwayland-{name}.h> needs {name}.xml. Add the protocol XML to the component or install it in a Wayland protocol package under XDG_DATA_DIRS."
                    )
                })?,
        };
        let declared_name = declared_name(&xml)?;
        if declared_name != name {
            return Err(format!(
                "{} declares protocol '{declared_name}', expected '{name}' for <qwayland-{name}.h>",
                xml.display()
            ));
        }
        includes.remove(&header);
        inputs.push(Input { name, xml });
    }
    Ok(inputs)
}

fn protocol_name(header: &str) -> Option<&str> {
    let name = header.strip_prefix("qwayland-")?.strip_suffix(".h")?;
    (!name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'))
    .then_some(name)
}

fn is_xml(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "xml")
}

fn declared_name(file: &Path) -> Result<String, String> {
    let mut reader =
        Reader::from_file(file).map_err(|error| format!("{}: {error}", file.display()))?;
    let mut buf = Vec::new();
    loop {
        match reader
            .read_event_into(&mut buf)
            .map_err(|error| format!("{}: {error}", file.display()))?
        {
            Event::Start(root) if root.name().as_ref() == "protocol" => {
                if let Ok(Some(name)) = root.try_get_attribute("name") {
                    return name
                        .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                        .map(|name| name.replace('_', "-"))
                        .map_err(|error| format!("{}: {error}", file.display()));
                }
                break;
            }
            Event::Start(_) | Event::Empty(_) | Event::Eof => break,
            _ => buf.clear(),
        }
    }
    Err(format!(
        "{} is missing a Wayland protocol name",
        file.display()
    ))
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
    let gen_dir = ctx.gen_dir;
    for Input { name, xml } in inputs {
        let scanner = ctx.tools.path(Tool::WaylandScanner);
        let header = gen_dir.join(format!("wayland-{name}-client-protocol.h"));
        let code = gen_dir
            .join("wayland-protocols")
            .join(format!("wayland-{name}-protocol.c"));
        for (mode, output, role) in [
            ("client-header", header, Role::Other),
            ("private-code", code, Role::Source),
        ] {
            plan.push(
                Step::new("wayland-scanner", scanner, xml, &output)
                    .role(role)
                    .args(["--include-core-only", mode])
                    .arg(xml)
                    .arg(&output),
            );
        }
        let qt_scanner = ctx.tools.path(Tool::QtWaylandScanner);
        for (mode, extension, role) in [
            ("client-header", "h", Role::Other),
            ("client-code", "cpp", Role::Source),
        ] {
            let output = gen_dir.join(format!("qwayland-{name}.{extension}"));
            plan.push(
                Step::new("qtwaylandscanner", qt_scanner, xml, output)
                    .role(role)
                    .arg(mode)
                    .arg(xml)
                    .arg("--header-path=")
                    .capture_stdout(),
            );
        }
    }
}
