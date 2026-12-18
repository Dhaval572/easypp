//! Qt 6 code generation: moc, uic and rcc, with nothing to configure.
//! Qt 5 is not supported: its packages are ignored when resolving headers.
//!
//! - A file with `Q_OBJECT`, `Q_GADGET` or `Q_NAMESPACE` goes through moc. A
//!   header `a.hpp` gives `moc_a.cpp`. If a source includes it, that source
//!   compiles it as part of its own translation unit.
//!   A source `a.cpp` gives `a.moc`, for the usual `#include "a.moc"` at its end.
//! - `form.ui` gives `ui_form.h` (uic).
//! - `res.qrc` gives `qrc_res.cpp` (rcc). Resources of a library are linked
//!   straight into each program that uses it: inside a static archive their
//!   self-registering object would be dropped by the linker.
//!
//! Generated files go to `build/<profile>/gen/<component>/`, which is on the
//! include path of that component and of everything that uses it.

use crate::codegen::{Context, Plan, Role, Stage, Step, Tool};
use crate::system::SysDep;
use easypp_core::{
    layout,
    source::{Lang, include_target, include_tokens, is_header},
    ui,
};
use quick_xml::escape::escape;
use quick_xml::{Reader, events::Event};
use std::collections::{BTreeSet, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::Duration;

/// Qt tests run without a display and report Qt's own warnings. Without a
/// platform, Qt aborts before the first test function; without stderr
/// logging, it sends the reason to the system journal. Variables the user
/// set win, so `QT_QPA_PLATFORM=xcb easypp test` shows the windows.
pub const TEST_ENVIRONMENT: [(&str, &str); 2] = [
    ("QT_QPA_PLATFORM", "offscreen"),
    ("QT_FORCE_STDERR_LOGGING", "1"),
];

pub const QML_MANIFEST: &str = "easypp_qml.qrc";
pub const QML_TYPEINFO: &str = "easypp.qmltypes";
pub const QML_METATYPES: &str = "easypp_metatypes.json";

pub mod dbus;
pub mod shaders;
pub mod translations;
pub mod wayland;

/// Find the SDK's metatype directory relative to the Qt installation's registrar.
pub fn sdk_metatypes_directory(registrar: &Path) -> Option<PathBuf> {
    let tools = registrar.parent()?;
    let prefix = tools.parent()?;
    [
        tools.join("metatypes"),
        prefix.join("metatypes"),
        prefix.join("lib/metatypes"),
    ]
    .into_iter()
    .find(|dir| dir.is_dir())
}

/// The Qt inputs of one library or program.
#[derive(Debug, Default, Clone)]
pub struct QtFiles {
    /// Headers and sources containing Q_OBJECT and friends, or requested by an explicit include.
    pub moc: Vec<PathBuf>,
    included_moc: HashSet<PathBuf>,
    pub ui: Vec<PathBuf>,
    pub qrc: Vec<PathBuf>,
    pub qml: Option<QmlResources>,
    sdk_metatypes: Vec<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct QmlResources {
    pub base: PathBuf,
    pub prefix: String,
    pub files: Vec<PathBuf>,
    pub module: Option<QmlModule>,
}

#[derive(Debug, Clone)]
pub struct QmlModule {
    pub uri: String,
    pub qmldir: PathBuf,
    pub version: (u8, u8),
}

impl QtFiles {
    pub fn qml_module(&self) -> Option<&QmlModule> {
        self.qml.as_ref()?.module.as_ref()
    }

    pub fn has_moc_headers(&self) -> bool {
        self.moc.iter().any(|path| Lang::of(path).is_none())
    }

    /// Read the metadata shipped by the Qt modules this component links to.
    pub fn set_sdk_metatypes(&mut self, directory: &Path, link_flags: &[String]) {
        self.sdk_metatypes = link_flags
            .iter()
            .filter_map(|flag| flag.strip_prefix("-lQt6"))
            .map(|module| directory.join(format!("qt6{}_metatypes.json", module.to_lowercase())))
            .filter(|file| file.is_file())
            .collect();
    }

    pub fn from_files(
        base: &Path,
        files: &[PathBuf],
        mut moc: Vec<PathBuf>,
        unresolved: &BTreeSet<String>,
    ) -> Result<Self, String> {
        let with_ext = |ext: &str| -> Vec<PathBuf> {
            files
                .iter()
                .filter(|f| f.extension().is_some_and(|e| e == ext))
                .cloned()
                .collect()
        };
        let qrc = with_ext("qrc");
        let module = qml_module(base)?;
        if module.is_some() {
            for source in moc.iter().filter(|path| Lang::of(path).is_some()) {
                let text =
                    fs::read_to_string(source).map_err(|e| format!("{}: {e}", source.display()))?;
                if text.lines().map(str::trim_start).any(|line| {
                    let token = line
                        .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
                        .next();
                    matches!(token, Some("QML_ELEMENT" | "QML_NAMED_ELEMENT"))
                }) {
                    return Err(format!(
                        "{}: declare QML-registered C++ types in headers",
                        source.display()
                    ));
                }
            }
        }
        let qml = if module.is_some()
            || (!base.starts_with("src/thirdparty") && !with_ext("qml").is_empty())
        {
            let explicit: HashSet<_> = qrc
                .iter()
                .flat_map(|path| resource_files(path))
                .filter_map(|path| path.canonicalize().ok())
                .collect();
            let qml_base = module.as_ref().map_or(base, |m| m.qmldir.parent().unwrap());
            let files: Vec<_> = files
                .iter()
                .filter(|path| path.starts_with(qml_base))
                .filter(|path| {
                    (matches!(
                        path.extension().and_then(|e| e.to_str()),
                        Some("qml" | "js" | "mjs")
                    ) || path.file_name().is_some_and(|name| name == "qmldir"))
                        && (module.as_ref().is_some_and(|m| **path == m.qmldir)
                            || explicit.is_empty()
                            || !path
                                .canonicalize()
                                .is_ok_and(|path| explicit.contains(&path)))
                })
                .cloned()
                .collect();
            let qml_base = qml_base.to_path_buf();
            (!files.is_empty()).then(|| QmlResources {
                base: qml_base,
                prefix: if let Some(module) = &module {
                    format!("/qt/qml/{}", module.uri.replace('.', "/"))
                } else {
                    base.strip_prefix(layout::LIBS_DIR)
                        .map_or_else(|_| "/".into(), |lib| format!("/libs/{}", lib.display()))
                },
                files,
                module,
            })
        } else {
            None
        };
        let included_moc = included_moc_headers(files, unresolved)?;
        for header in &included_moc {
            if !moc.contains(header) {
                moc.push(header.clone());
            }
        }
        moc.sort_unstable();
        moc.dedup();
        Ok(QtFiles {
            moc,
            included_moc,
            ui: with_ext("ui").into_iter().filter(|p| is_qt_ui(p)).collect(),
            qrc,
            qml,
            sdk_metatypes: Vec::new(),
        })
    }

    pub fn is_empty(&self) -> bool {
        self.moc.is_empty() && self.ui.is_empty() && self.qrc.is_empty() && self.qml.is_none()
    }

    pub fn moc_headers(&self) -> impl Iterator<Item = &Path> {
        self.moc
            .iter()
            .filter(|path| Lang::of(path).is_none())
            .map(PathBuf::as_path)
    }

    pub fn qml_header_dirs(&self) -> std::collections::BTreeSet<&Path> {
        self.moc_headers().filter_map(Path::parent).collect()
    }
}

fn moc_header_stem(include: &str) -> Option<&str> {
    include.strip_prefix("moc_")?.strip_suffix(".cpp")
}

fn included_moc_headers(
    files: &[PathBuf],
    unresolved: &BTreeSet<String>,
) -> Result<HashSet<PathBuf>, String> {
    let mut included = HashSet::new();
    if !unresolved
        .iter()
        .any(|name| moc_header_stem(name).is_some())
    {
        return Ok(included);
    }
    let headers: Vec<_> = files.iter().filter(|input| is_header(input)).collect();
    let mut outputs = std::collections::HashMap::new();
    for source in files
        .iter()
        .filter(|path| Lang::of(path) == Some(Lang::Cpp))
    {
        let text = fs::read_to_string(source)
            .map_err(|error| format!("cannot read {}: {error}", source.display()))?;
        for token in include_tokens(&text) {
            let (include, _) = include_target(&token);
            let Some(stem) = moc_header_stem(include).filter(|_| unresolved.contains(include))
            else {
                continue;
            };
            let mut candidates = headers
                .iter()
                .copied()
                .filter(|header| header.file_stem().is_some_and(|name| name == stem));
            let Some(first) = candidates.next() else {
                continue;
            };
            let header = if let Some(second) = candidates.next() {
                std::iter::once(first)
                    .chain(std::iter::once(second))
                    .chain(candidates)
                    .find(|header| header.parent() == source.parent())
                    .ok_or_else(|| {
                        format!("{}: multiple moc headers match {include}", source.display())
                    })?
            } else {
                first
            };
            if let Some(previous) = outputs.insert(stem.to_owned(), header)
                && previous != header
            {
                return Err(format!(
                    "{} and {} both need the generated {include}",
                    previous.display(),
                    header.display()
                ));
            }
            included.insert(header.clone());
        }
    }
    Ok(included)
}

fn qml_module(base: &Path) -> Result<Option<QmlModule>, String> {
    if ![layout::BIN_DIR, layout::LIBS_DIR, layout::TESTS_DIR]
        .iter()
        .any(|dir| base.starts_with(dir))
    {
        return Ok(None);
    }
    let qmldir = base.join("qml/qmldir");
    if !qmldir.is_file() {
        return Ok(None);
    }
    let contents = fs::read_to_string(&qmldir).map_err(|e| format!("{}: {e}", qmldir.display()))?;
    let mut directives = contents.lines().filter_map(|line| {
        let mut words = line.split('#').next()?.split_whitespace();
        (words.next()? == "module").then_some(words)
    });
    let Some(mut words) = directives.next() else {
        return Ok(None);
    };
    let uri = words.next().unwrap_or_default();
    let valid = uri.split('.').all(|part| {
        let mut bytes = part.bytes();
        bytes
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
            && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
    });
    if !valid || words.next().is_some() || directives.next().is_some() {
        return Err(format!(
            "{}: expected one valid QML module URI",
            qmldir.display()
        ));
    }
    let mut exports = contents.lines().filter_map(|line| {
        let mut words = line.split('#').next()?.split_whitespace();
        (words.next()? == "export").then_some(words)
    });
    let version = if let Some(mut words) = exports.next() {
        let version = words.next().and_then(|version| {
            let (major, minor) = version.split_once('.')?;
            let pair = (major.parse::<u8>().ok()?, minor.parse::<u8>().ok()?);
            (pair.0 < u8::MAX && pair.1 < u8::MAX).then_some(pair)
        });
        if words.next().is_some() || exports.next().is_some() || version.is_none() {
            return Err(format!(
                "{}: expected one QML export version such as 2.0",
                qmldir.display()
            ));
        }
        version.unwrap()
    } else {
        (1, 0)
    };
    Ok(Some(QmlModule {
        uri: uri.into(),
        qmldir,
        version,
    }))
}

fn is_qt_ui(path: &Path) -> bool {
    let Ok(mut reader) = Reader::from_file(path) else {
        return false;
    };
    let mut buffer = Vec::new();
    loop {
        match reader.read_event_into(&mut buffer) {
            Ok(Event::Start(root) | Event::Empty(root)) => return root.name().as_ref() == "ui",
            Ok(Event::Eof) | Err(_) => return false,
            _ => buffer.clear(),
        }
    }
}

/// Only Qt 6 is supported.
pub fn is_qt(dep: &SysDep) -> bool {
    matches!(dep, SysDep::Pkg(name) if name.starts_with("Qt6") || crate::kde::is_native(name))
}

pub(crate) fn private_module(name: &str) -> Option<&str> {
    name.strip_prefix("Qt6::")?.strip_suffix("Private")
}

/// Qt 5 packages are ignored entirely when resolving headers.
pub fn is_unsupported_package(name: &str) -> bool {
    name.starts_with("Qt5")
}

/// Forward Qt diagnostics as they arrive and explain unresolved runtime imports
/// if the application exits unsuccessfully.
pub fn run_qml(command: &mut Command) -> io::Result<ExitStatus> {
    if std::env::var_os("QT_FORCE_STDERR_LOGGING").is_none() {
        command.env("QT_FORCE_STDERR_LOGGING", "1");
    }
    let mut child = command.stderr(Stdio::piped()).spawn()?;
    let mut stderr = child.stderr.take().expect("piped stderr");
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let mut missing = std::collections::BTreeSet::new();
        let mut line = Vec::new();
        let mut buf = [0; 4096];
        loop {
            let n = match stderr.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            };
            let _ = io::stderr().write_all(&buf[..n]);
            for segment in buf[..n].split_inclusive(|byte| *byte == b'\n') {
                if line.len() < 8192 {
                    line.extend_from_slice(segment);
                }
                if segment.ends_with(b"\n") {
                    if let Some(uri) = missing_import(&String::from_utf8_lossy(&line)) {
                        missing.insert(uri.to_owned());
                    }
                    line.clear();
                }
            }
        }
        if let Some(uri) = missing_import(&String::from_utf8_lossy(&line)) {
            missing.insert(uri.to_owned());
        }
        let _ = send.send(missing);
    });
    let status = child.wait()?;
    // A subprocess can inherit stderr and keep the pipe open after Qt exits.
    if let Ok(missing) = receive.recv_timeout(Duration::from_millis(100))
        && !status.success()
    {
        for uri in missing {
            ui::warn(&format!(
                "QML module '{uri}' was unavailable at runtime. Install the Qt 6 QML package that provides it, or add its import root to QML_IMPORT_PATH."
            ));
        }
    }
    Ok(status)
}

fn missing_import(line: &str) -> Option<&str> {
    let (_, tail) = line.split_once("module \"")?;
    let (uri, tail) = tail.split_once('"')?;
    let tail = match tail.strip_prefix(" version ") {
        Some(version) => version.trim_start_matches(|ch: char| ch.is_ascii_digit() || ch == '.'),
        None => tail,
    };
    (!uri.is_empty()
        && tail.starts_with(" is not installed")
        && uri
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_')))
    .then_some(uri)
}

/// moc for one header or source, with the component's flags.
pub(crate) fn moc_step(ctx: &Context, input: &Path, output: PathBuf) -> Step {
    let depfile = output.with_added_extension("d");
    Step::new("moc", ctx.tools.path(Tool::Moc), input, &output)
        .stage(Stage::Generate)
        .depends_on(ctx.moc_predefines)
        .args(ctx.moc_flags)
        .arg("--include")
        .arg(ctx.moc_predefines)
        .arg("--output-dep-file")
        .arg("--dep-file-path")
        .arg(&depfile)
        .arg(input)
        .arg("-o")
        .arg(&output)
        .writes_depfile(depfile)
}

fn rcc_step(
    tool: &Path,
    label: &'static str,
    name: String,
    input: &Path,
    output: &Path,
    dependencies: Vec<PathBuf>,
) -> Step {
    Step::new(label, tool, input, output)
        .stage(Stage::Generate)
        .role(Role::Resource)
        .dependencies(std::iter::once(input.to_path_buf()).chain(dependencies))
        .arg("--name")
        .arg(name)
        .arg(input)
        .arg("-o")
        .arg(output)
}

/// Keep each generated resource entry and its rebuild dependency together.
struct Manifest {
    path: PathBuf,
    xml: String,
    inputs: Vec<PathBuf>,
}

impl Manifest {
    fn new(path: PathBuf, prefix: &str) -> Self {
        Self {
            path,
            xml: format!("<RCC><qresource prefix=\"{}\">\n", escape(prefix)),
            inputs: Vec::new(),
        }
    }

    fn add(&mut self, alias: &str, relative: &str, source: PathBuf) {
        let _ = writeln!(
            self.xml,
            "  <file alias=\"{}\">{}</file>",
            escape(alias),
            escape(relative)
        );
        self.inputs.push(source);
    }

    fn compile(
        mut self,
        plan: &mut Plan,
        rcc: &Path,
        label: &'static str,
        name: String,
        output: &Path,
    ) {
        self.xml.push_str("</qresource></RCC>\n");
        let step = rcc_step(rcc, label, name, &self.path, output, self.inputs);
        plan.write(self.path, self.xml, Role::Other);
        plan.push(step.stage(Stage::Bundle));
    }
}

/// Plans uic, moc, rcc, QML registration and translation bundles.
pub(crate) fn plan(
    plan: &mut Plan,
    files: &QtFiles,
    translations: &[translations::Input],
    ctx: &Context,
) {
    let gen_dir = ctx.gen_dir;
    let mut names = HashSet::new();
    // moc_a.cpp, or moc_a_2.cpp when two inputs share a stem.
    let mut unique = |stem: String, ext: &str| {
        let mut name = format!("{stem}{ext}");
        let mut n = 2;
        while !names.insert(name.clone()) {
            name = format!("{stem}_{n}{ext}");
            n += 1;
        }
        gen_dir.join(name)
    };
    let stem = |p: &Path| p.file_stem().unwrap().to_string_lossy().into_owned();

    for ui in &files.ui {
        let output = unique(format!("ui_{}", stem(ui)), ".h");
        plan.push(
            Step::new("uic", ctx.tools.path(Tool::Uic), ui, &output)
                .arg(ui)
                .arg("-o")
                .arg(&output),
        );
    }

    let module = files.qml_module();
    let mut metatypes = Vec::new();
    // Reserve the exact output name named in the source before giving out
    // unique names to standalone moc translation units.
    let inputs = files
        .moc
        .iter()
        .filter(|path| files.included_moc.contains(*path))
        .chain(
            files
                .moc
                .iter()
                .filter(|path| !files.included_moc.contains(*path)),
        );
    for input in inputs {
        let is_source = Lang::of(input).is_some();
        let output = if is_source {
            gen_dir.join(format!("{}.moc", stem(input)))
        } else {
            unique(format!("moc_{}", stem(input)), ".cpp")
        };
        let mut step = moc_step(ctx, input, output);
        if !is_source && !files.included_moc.contains(input) {
            step = step.role(Role::Source);
        }
        if (module.is_some() || ctx.collect_qml_metatypes) && !is_source {
            let json = step.output.with_extension("cpp.json");
            metatypes.push(json.clone());
            step = step.arg("--output-json").also_writes(json);
        }
        plan.push(step);
    }
    if ctx.collect_qml_metatypes
        && let Some(input) = metatypes.first()
    {
        let output = gen_dir.join(QML_METATYPES);
        plan.push(
            Step::new(
                "moc --collect-json",
                ctx.tools.path(Tool::Moc),
                input,
                &output,
            )
            .stage(Stage::Collect)
            .arg("--collect-json")
            .arg("-o")
            .arg(&output)
            .args(&metatypes)
            .dependencies(metatypes.iter().cloned()),
        );
    }

    let mut resource_names = HashSet::new();
    for qrc in &files.qrc {
        let name = stem(qrc);
        let output = unique(format!("qrc_{name}"), ".cpp");
        // rcc sanitizes its name into a C++ identifier. Distinct filenames
        // can still produce the same registration symbols.
        let mut identifier = name.replace(|c: char| !c.is_ascii_alphanumeric() && c != '_', "_");
        let name = if resource_names.insert(identifier.clone()) {
            name
        } else {
            identifier = format!("easypp_qrc_{}", component_identifier(&output));
            while !resource_names.insert(identifier.clone()) {
                identifier.push('_');
            }
            identifier
        };
        plan.push(rcc_step(
            ctx.tools.path(Tool::Rcc),
            "rcc",
            name,
            qrc,
            &output,
            resource_files(qrc),
        ));
    }
    if let Some(qml) = &files.qml {
        let mut manifest = Manifest::new(gen_dir.join(QML_MANIFEST), &qml.prefix);
        let output = unique("qrc_easypp_qml".into(), ".cpp");
        let name = format!("easypp_qml_{}", component_identifier(gen_dir));
        let back_to_root = "../".repeat(gen_dir.components().count());
        if let Some(module) = module {
            let registration = gen_dir.join("easypp_qml_registration.cpp");
            let typeinfo = gen_dir.join(QML_TYPEINFO);
            let (major, minor) = module.version;
            // The initializer must run even when the program does not use a
            // symbol from this object, as with a resource in a static archive.
            let mut step = Step::new(
                "qmltyperegistrar",
                ctx.tools.path(Tool::QmlTypeRegistrar),
                &module.qmldir,
                &registration,
            )
            .stage(Stage::Register)
            .role(Role::Resource)
            .also_writes(&typeinfo)
            .args(["--import-name", &module.uri])
            .args([
                "--major-version",
                &major.to_string(),
                "--minor-version",
                &minor.to_string(),
            ])
            .arg("--generate-qmltypes")
            .arg(&typeinfo)
            .arg("-o")
            .arg(&registration)
            .args(&metatypes);
            let foreign = files.sdk_metatypes.iter().chain(ctx.foreign_qml_metatypes);
            if foreign.clone().next().is_some() {
                let paths: Vec<_> = foreign.clone().map(|path| path.to_string_lossy()).collect();
                step = step.arg("--foreign-types").arg(paths.join(","));
            }
            plan.push(
                step.dependencies(
                    std::iter::once(module.qmldir.clone())
                        .chain(metatypes)
                        .chain(foreign.cloned()),
                ),
            );
            manifest.add(QML_TYPEINFO, QML_TYPEINFO, typeinfo);
        }
        for file in &qml.files {
            let alias = file
                .strip_prefix(&qml.base)
                .expect("QML file under component");
            let source = format!("{back_to_root}{}", file.display());
            manifest.add(&alias.to_string_lossy(), &source, file.clone());
        }
        manifest.compile(plan, ctx.tools.path(Tool::Rcc), "rcc (QML)", name, &output);
    }
    if !translations.is_empty() {
        let output = unique("qrc_easypp_translations".into(), ".cpp");
        let name = format!("easypp_translations_{}", component_identifier(gen_dir));
        translations::plan(
            plan,
            translations,
            &output,
            name,
            |tool| ctx.tools.path(tool),
            Path::to_path_buf,
        );
    }
}

pub fn component_identifier(gen_dir: &Path) -> String {
    gen_dir
        .to_string_lossy()
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// moc understands -I and -D but not -isystem.
pub fn moc_flags(compile_flags: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut it = compile_flags.iter();
    while let Some(flag) = it.next() {
        if flag == "-isystem" {
            if let Some(dir) = it.next() {
                out.push(format!("-I{dir}"));
            }
        } else if flag.starts_with("-I") || flag.starts_with("-D") {
            out.push(flag.clone());
        }
    }
    out
}

/// Files listed in Qt resource manifests.
fn resource_files(qrc: &Path) -> Vec<PathBuf> {
    let Ok(text) = fs::read_to_string(qrc) else {
        return Vec::new();
    };
    let base = qrc.parent().unwrap_or(Path::new("."));
    let mut out = Vec::new();
    let mut rest = text.as_str();
    while let Some(start) = rest.find("<file") {
        rest = &rest[start..];
        let Some(open_end) = rest.find('>') else {
            break;
        };
        let Some(close) = rest.find("</file>") else {
            break;
        };
        if open_end < close
            && let Ok(path) = quick_xml::escape::unescape(rest[open_end + 1..close].trim())
        {
            out.push(base.join(path.as_ref()));
        }
        rest = &rest[close + "</file>".len()..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_missing_qml_import_diagnostics() {
        assert_eq!(
            missing_import("qrc:/Main.qml:2:1: module \"QtQuick.Controls\" is not installed"),
            Some("QtQuick.Controls")
        );
        assert_eq!(
            missing_import("module \"QtQuick\" version 999.0 is not installed"),
            Some("QtQuick")
        );
        assert_eq!(
            missing_import("module \"QtQuick\" has no type called Window"),
            None
        );
    }

    #[test]
    fn plans_generated_files() {
        let tools = crate::codegen::Tools::from_paths([
            (Tool::Moc, "/qt/moc".into()),
            (Tool::Uic, "/qt/uic".into()),
            (Tool::Rcc, "/qt/rcc".into()),
        ]);
        let files = QtFiles {
            moc: vec![
                "a/window.hpp".into(),
                "b/window.hpp".into(),
                "a/main.cpp".into(),
            ],
            included_moc: HashSet::new(),
            ui: vec!["a/window.ui".into()],
            qrc: vec![],
            qml: None,
            sdk_metatypes: Vec::new(),
        };
        let ctx = Context {
            release: true,
            tools: &tools,
            gen_dir: Path::new("gen"),
            moc_flags: &["-DX".into()],
            collect_qml_metatypes: false,
            foreign_qml_metatypes: &[],
            moc_predefines: Path::new("gen/moc_predefs.h"),
        };
        let mut generated = Plan::default();
        plan(&mut generated, &files, &[], &ctx);
        let ui: Vec<_> = generated.stage(Stage::Prepare).collect();
        assert_eq!(ui[0].output, PathBuf::from("gen/ui_window.h"));
        let moc: Vec<_> = generated.stage(Stage::Generate).collect();
        let outputs: Vec<_> = moc.iter().map(|s| s.output.clone()).collect();
        assert_eq!(
            outputs,
            vec![
                PathBuf::from("gen/moc_window.cpp"),
                PathBuf::from("gen/moc_window_2.cpp"),
                PathBuf::from("gen/main.moc")
            ]
        );
        assert_eq!(generated.sources().count(), 2); // main.moc is #included, not compiled
        assert_eq!(
            moc[0].cmd,
            vec![
                "/qt/moc",
                "-DX",
                "--include",
                "gen/moc_predefs.h",
                "--output-dep-file",
                "--dep-file-path",
                "gen/moc_window.cpp.d",
                "a/window.hpp",
                "-o",
                "gen/moc_window.cpp"
            ]
        );
        assert_eq!(
            moc[0].inputs,
            [Path::new("a/window.hpp"), Path::new("gen/moc_predefs.h")]
        );
    }

    #[test]
    fn converts_flags_for_moc() {
        let flags: Vec<String> = ["-isystem", "/q", "-DA=1", "-fPIC", "-Isrc/libs"]
            .map(String::from)
            .into();
        assert_eq!(moc_flags(&flags), vec!["-I/q", "-DA=1", "-Isrc/libs"]);
    }
}
