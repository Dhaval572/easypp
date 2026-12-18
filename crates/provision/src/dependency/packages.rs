//! Translate simple package lists into the existing manifest-based workflows.
use super::{Kind, MANIFESTS, name};
use easypp_core::{options::Options, project_config::Configuration};
use std::collections::BTreeMap;
use std::path::Path;

pub(super) fn select(
    config: &Configuration,
    opts: &Options,
) -> Result<Option<(Kind, Vec<String>)>, String> {
    let packages = match &opts.cross {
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
