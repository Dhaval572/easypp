//! Generate client bindings for the qwayland-<protocol>.h includes in a component.

use super::{Plan, QtTools};
use crate::{codegen::Step, system::System};
use easypp_core::layout;
use quick_xml::{Reader, events::Event};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;

#[derive(Clone, Debug)]
pub(super) struct Input {
    name: String,
    xml: PathBuf,
}

pub(super) fn discover(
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

pub(super) fn extend(plan: &mut Plan, inputs: &[Input], tools: &QtTools, gen_dir: &Path) {
    if inputs.is_empty() {
        return;
    }
    let scanner = tools
        .wayland_scanner
        .as_ref()
        .expect("validated Wayland scanner");
    let qt_scanner = tools
        .qtwaylandscanner
        .as_ref()
        .expect("validated Qt Wayland scanner");
    let path = |p: &Path| p.to_string_lossy().into_owned();
    for Input { name, xml } in inputs {
        for (mode, file, source) in [
            (
                "client-header",
                format!("wayland-{name}-client-protocol.h"),
                false,
            ),
            ("private-code", format!("wayland-{name}-protocol.c"), true),
        ] {
            let output = if source {
                gen_dir.join("wayland-protocols").join(file)
            } else {
                gen_dir.join(file)
            };
            plan.ui.push(Step {
                tool: "wayland-scanner",
                input: xml.clone(),
                output: output.clone(),
                cmd: vec![
                    path(scanner),
                    "--include-core-only".into(),
                    mode.into(),
                    path(xml),
                    path(&output),
                ],
                stdout: false,
                track_auxiliary: false,
                inputs: vec![xml.clone()],
                additional_outputs: vec![],
            });
            if source {
                plan.sources.push(output);
            }
        }
        for (mode, extension) in [("client-header", "h"), ("client-code", "cpp")] {
            let output = gen_dir.join(format!("qwayland-{name}.{extension}"));
            plan.ui.push(Step {
                tool: "qtwaylandscanner",
                input: xml.clone(),
                output: output.clone(),
                cmd: vec![
                    path(qt_scanner),
                    mode.into(),
                    path(xml),
                    "--header-path=".into(),
                ],
                stdout: true,
                track_auxiliary: false,
                inputs: vec![xml.clone()],
                additional_outputs: vec![],
            });
            if extension == "cpp" {
                plan.sources.push(output);
            }
        }
    }
}
