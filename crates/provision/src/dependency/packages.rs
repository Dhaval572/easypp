//! Translate simple package lists into the existing manifest-based workflows.
use super::{Kind, MANIFESTS, name};
use easypp_core::{options::Options, project_config::Configuration};
use std::collections::BTreeMap;
use std::path::Path;

pub(super) fn select(
    config: &Configuration,
    target: Option<&easypp_core::cross::Target>,
) -> Result<Option<(Kind, Vec<String>)>, String> {
    let packages = match target {
        Some(target) => {
            let Some(group) = config.target.get(&target.triple) else {
                return Ok(None);
            };
            &group.packages
        }
        None => &config.packages,
    };
    let Some((&kind, specs)) = packages.first_key_value() else {
        return Ok(None);
    };
    if packages.len() != 1 || kind == Kind::None || specs.is_empty() {
        return Err(
            "easypp.conf: declare one package provider with a nonempty list per target".into(),
        );
    }
    if kind == Kind::Mxe && !target.is_some_and(|t| t.mxe.is_some()) {
        return Err("MXE requires a target such as --target x86_64-w64-mingw32.static".into());
    }
    let mut unique = BTreeMap::new();
    for spec in specs {
        let key = package_name(kind, spec)?;
        if let Some(previous) = unique.insert(key, spec)
            && previous != spec
        {
            return Err(format!(
                "conflicting {} packages: {previous} and {spec}",
                name(kind)
            ));
        }
    }
    Ok(Some((kind, unique.into_values().cloned().collect())))
}

pub(super) fn package_name(kind: Kind, spec: &str) -> Result<&str, String> {
    let invalid = || format!("invalid {} package specification {spec:?}", name(kind));
    if spec.chars().any(char::is_control) || spec.trim() != spec {
        return Err(invalid());
    }
    let key = match kind {
        Kind::Conan => {
            let (key, version) = spec.split_once('/').ok_or_else(invalid)?;
            if version.is_empty() {
                return Err(invalid());
            }
            key
        }
        Kind::Spack => spec.split(['@', '+', '~', '%', ' ', '^']).next().unwrap(),
        _ => spec,
    };
    if !key.starts_with(|c: char| c.is_ascii_alphanumeric())
        || !key
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.+".contains(&c))
    {
        return Err(invalid());
    }
    Ok(key)
}

pub(super) fn manifest(kind: Kind, specs: &[String]) -> (&'static str, String) {
    let contents = match kind {
        Kind::Conan => format!("[requires]\n{}\n", specs.join("\n")),
        Kind::Vcpkg => serde_json::json!({"dependencies": specs}).to_string(),
        // JSON arrays are valid YAML flow sequences, including quoted specs.
        Kind::Spack => format!(
            "spack:\n  specs: {}\n  view: true\n",
            serde_json::json!(specs)
        ),
        _ => unreachable!(),
    };
    (
        MANIFESTS.iter().find(|(k, _)| *k == kind).unwrap().1,
        contents,
    )
}

pub(super) fn check_manifest(
    root: &Path,
    config: &Configuration,
    kind: Kind,
) -> Result<(), String> {
    if config
        .dependency_manager
        .is_some_and(|selected| selected != kind)
    {
        return Err("dependency_manager conflicts with [packages] in easypp.conf".into());
    }
    for (provider, file) in MANIFESTS {
        if root.join(file).is_file() && (provider == kind || config.dependency_manager.is_none()) {
            return Err(format!(
                "use either {file} or [packages] in easypp.conf for this build"
            ));
        }
    }
    Ok(())
}

/// Only publish a requested edit after the provider has installed it.
pub(super) struct Edit {
    path: std::path::PathBuf,
    before: Option<String>,
    after: String,
}

pub(super) fn contents(path: &Path) -> Result<Option<String>, String> {
    match easypp_core::generated::read_text(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

impl Edit {
    pub(super) fn prepare(
        root: &Path,
        opts: &Options,
        config: &mut Configuration,
        kind: Kind,
        specs: &[String],
    ) -> Result<Self, String> {
        use toml_edit::{Array, DocumentMut, Item, Table, value};
        let path = root.join(easypp_core::project_config::FILE);
        let before = contents(&path)?;
        let mut document = before
            .as_deref()
            .unwrap_or("")
            .parse::<DocumentMut>()
            .map_err(|e| format!("invalid easypp.conf: {e}"))?;
        let mut table = document.as_table_mut();
        let mut scope = Vec::new();
        let packages = match (&opts.cross, kind) {
            (Some(t), Kind::Mxe) if t.mxe.is_some() => {
                scope.extend(["target", t.triple.as_str()]);
                &mut config.target.entry(t.triple.clone()).or_default().packages
            }
            (_, Kind::Mxe) => {
                return Err(
                    "--mxe requires --target x86_64-w64-mingw32.static or another MXE target"
                        .into(),
                );
            }
            (Some(_), _) => return Err("only --mxe supports cross-target packages".into()),
            (None, _) => match opts.named_environment() {
                Some(name) => {
                    scope.extend(["environment", name]);
                    config
                        .environment
                        .get_mut(name)
                        .ok_or_else(|| format!("unknown environment {name:?}"))?
                        .packages
                        .get_or_insert_default()
                }
                None => &mut config.packages,
            },
        };
        scope.push("packages");
        for key in scope {
            table = table
                .entry(key)
                .or_insert_with(|| {
                    let mut child = Table::new();
                    child.set_implicit(key != "packages");
                    Item::Table(child)
                })
                .as_table_mut()
                .ok_or_else(|| format!("use a table for {key} in easypp.conf"))?;
        }
        let array = table
            .entry(&name(kind).to_ascii_lowercase())
            .or_insert_with(|| value(Array::new()))
            .as_array_mut()
            .ok_or("expected an array of packages")?;
        let list = packages.entry(kind).or_default();
        if !array
            .iter()
            .map(|v| v.as_str())
            .eq(list.iter().map(|s| Some(s.as_str())))
        {
            return Err("easypp.conf changed while preparing deps add".into());
        }
        for spec in specs {
            let key = package_name(kind, spec)?;
            if let Some(i) = list
                .iter()
                .position(|old| package_name(kind, old) == Ok(key))
            {
                if list[i] != *spec {
                    array.replace(i, spec.as_str());
                    list[i] = spec.clone();
                }
            } else {
                array.push(spec.as_str());
                list.push(spec.clone());
            }
        }
        Ok(Self {
            path,
            before,
            after: document.to_string(),
        })
    }

    pub(super) fn publish(self) -> Result<(), String> {
        if self.before.as_ref() == Some(&self.after) {
            return Ok(());
        }
        if contents(&self.path)? != self.before {
            return Err("easypp.conf changed during installation. Retry deps add.".into());
        }
        easypp_core::generated::publish(&self.path, &self.after, self.before.is_some())
            .map_err(|e| format!("cannot update easypp.conf: {e}"))
    }
}
