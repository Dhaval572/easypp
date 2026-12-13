//! Qt D-Bus generation from introspection XML owned by a component.

use crate::codegen::{Context, Plan, Role, Step, Tool};
use easypp_core::source::{Lang, include_target, include_tokens, is_header};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct Input {
    xml: PathBuf,
    output: String,
    adaptor: Option<Adaptor>,
    types: Option<PathBuf>,
}

#[derive(Clone, Debug)]
struct Adaptor {
    class: String,
    header: PathBuf,
}

pub(crate) fn discover(base: &Path, files: &[PathBuf]) -> Result<Vec<Input>, String> {
    let dbus = base.join("dbus");
    let types = dbus.join("types.h");
    let types = files.contains(&types).then_some(types);
    let mut schemas = BTreeMap::<_, Vec<_>>::new();
    for file in files
        .iter()
        .filter(|file| file.extension().is_some_and(|ext| ext == "xml"))
    {
        let Ok(relative) = file.strip_prefix(&dbus) else {
            continue;
        };
        if relative.components().count() > 2 {
            continue;
        }
        if let Some(stem) = file.file_stem().and_then(|stem| stem.to_str()) {
            schemas.entry(stem).or_default().push(file);
        }
    }
    if schemas.is_empty() {
        return Ok(Vec::new());
    }

    let mut inputs = BTreeMap::new();
    for source in files
        .iter()
        .filter(|source| Lang::of(source) == Some(Lang::Cpp) || is_header(source))
    {
        let text =
            fs::read_to_string(source).map_err(|error| format!("{}: {error}", source.display()))?;
        for token in include_tokens(&text) {
            let (include, _) = include_target(&token);
            let Some(name) = include
                .strip_prefix("dbus/")
                .and_then(|name| name.strip_suffix(".h"))
            else {
                continue;
            };
            let (stem, needs_adaptor) = match name.strip_suffix("_adaptor") {
                Some(stem) => (stem, true),
                None => match name.strip_suffix("_proxy") {
                    Some(stem) => (stem, false),
                    None => continue,
                },
            };
            let Some(xmls) = schemas.get(stem) else {
                continue;
            };
            let [xml] = xmls.as_slice() else {
                return Err(format!(
                    "{}: multiple D-Bus XML files match {include}",
                    source.display()
                ));
            };
            if inputs.contains_key(name) {
                continue;
            }
            let adaptor = if needs_adaptor {
                let class = xml
                    .parent()
                    .filter(|dir| *dir != dbus)
                    .and_then(Path::file_name)
                    .and_then(|name| name.to_str())
                    .filter(|name| cpp_identifier(name))
                    .ok_or_else(|| {
                        format!(
                            "{}: put adaptor XML under dbus/<ParentClass>/",
                            xml.display()
                        )
                    })?;
                let headers: Vec<_> = files
                    .iter()
                    .filter(|path| {
                        is_header(path)
                            && path.parent() == Some(base)
                            && path
                                .file_stem()
                                .and_then(|name| name.to_str())
                                .is_some_and(|name| name.eq_ignore_ascii_case(class))
                    })
                    .collect();
                let [header] = headers.as_slice() else {
                    return Err(format!(
                        "{}: expected one header for D-Bus adaptor parent {class} next to the dbus directory",
                        xml.display()
                    ));
                };
                Some(Adaptor {
                    class: class.into(),
                    header: (*header).clone(),
                })
            } else {
                None
            };
            inputs.insert(
                name.to_owned(),
                Input {
                    xml: (*xml).clone(),
                    output: name.into(),
                    adaptor,
                    types: types.clone(),
                },
            );
        }
    }
    Ok(inputs.into_values().collect())
}

fn cpp_identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == b'_')
        && bytes.all(|ch| ch.is_ascii_alphanumeric() || ch == b'_')
}

impl Input {
    pub fn inputs(&self) -> impl Iterator<Item = &Path> {
        std::iter::once(self.xml.as_path()).chain(self.includes())
    }

    fn includes(&self) -> impl Iterator<Item = &Path> {
        self.types
            .iter()
            .chain(self.adaptor.iter().map(|adaptor| &adaptor.header))
            .map(PathBuf::as_path)
    }

    /// The bindings, and moc for the QObject class in their header, which the
    /// generated source includes itself.
    pub(crate) fn plan(&self, plan: &mut Plan, ctx: &Context) {
        let dir = ctx.gen_dir.join("dbus");
        let from_generated = "../".repeat(dir.components().count());
        let step = self.bindings(
            &dir,
            ctx.tools.path(Tool::QDBusXml2Cpp),
            Path::to_path_buf,
            |include| format!("{from_generated}{}", include.display()),
        );
        plan.push(step);
        let moc = dir.join(format!("moc_{}.cpp", self.output));
        plan.push(super::moc_step(ctx, &self.header(&dir), moc));
    }

    fn header(&self, dir: &Path) -> PathBuf {
        dir.join(format!("{}.h", self.output))
    }

    pub fn bindings(
        &self,
        dir: &Path,
        tool: &Path,
        path: impl Fn(&Path) -> PathBuf,
        include_path: impl Fn(&Path) -> String,
    ) -> Step {
        let base = dir.join(&self.output);
        let xml = path(&self.xml);
        let mut step = Step::new(
            "qdbusxml2cpp",
            tool,
            &xml,
            dir.join(format!("{}.cpp", self.output)),
        )
        .role(Role::Source)
        .also_writes(self.header(dir))
        .arg("-m");
        step = match &self.adaptor {
            Some(adaptor) => step.arg("-a").arg(&base).arg("-l").arg(&adaptor.class),
            None => step.arg("-p").arg(&base),
        };
        for header in self.includes() {
            step = step
                .arg("-i")
                .arg(include_path(header))
                .depends_on(path(header));
        }
        step.arg(xml)
    }
}
