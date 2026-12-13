//! Optional project metadata. The source layout still defines all targets.

use crate::{generated, layout};
use serde::Deserialize;
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};

pub const FILE: &str = "easypp.conf";

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Configuration {
    pub version: Option<String>,
    #[serde(default)]
    pub soap: Vec<SoapBinding>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum SoapBackend {
    Kdsoap,
    Gsoap,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SoapBinding {
    pub component: Option<PathBuf>,
    pub wsdl: PathBuf,
    pub backend: SoapBackend,
    pub header: Option<String>,
}

pub fn read(root: &Path) -> Result<Configuration, String> {
    let path = root.join(FILE);
    let mut file = match generated::open_regular(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Configuration::default()),
        Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
    };
    let mut text = String::new();
    file.read_to_string(&mut text)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let configuration: Configuration =
        toml::from_str(&text).map_err(|error| format!("invalid {}: {error}", path.display()))?;
    if let Some(version) = &configuration.version
        && (version.split('.').count() > 4
            || !version.split('.').all(|part| {
                !part.is_empty()
                    && part.bytes().all(|c| c.is_ascii_digit())
                    && part.parse::<u32>().is_ok()
            }))
    {
        return Err(format!(
            "{}: version must contain one to four numeric components, for example \"1.2.3\"",
            path.display()
        ));
    }
    for binding in &configuration.soap {
        let relative = |p: &Path| {
            !p.as_os_str().is_empty()
                && p.components()
                    .all(|part| matches!(part, Component::Normal(_)))
        };
        if !relative(&binding.wsdl) || binding.wsdl.extension().is_none_or(|ext| ext != "wsdl") {
            return Err(format!(
                "{}: SOAP wsdl must be a project-relative .wsdl path: {}",
                path.display(),
                binding.wsdl.display()
            ));
        }
        if !root.join(&binding.wsdl).is_file() {
            return Err(format!(
                "{}: SOAP WSDL does not exist: {}",
                path.display(),
                binding.wsdl.display()
            ));
        }
        let is_entry = |entry: &Path| {
            entry.parent().is_some_and(|parent| {
                [
                    layout::LIBS_DIR,
                    layout::THIRDPARTY_DIR,
                    layout::BIN_DIR,
                    layout::TESTS_DIR,
                ]
                .iter()
                .any(|dir| parent == Path::new(dir))
            })
        };
        if binding.component.is_none() && !binding.wsdl.ancestors().skip(1).any(is_entry) {
            return Err(format!(
                "{}: set component for the SOAP WSDL at {}",
                path.display(),
                binding.wsdl.display()
            ));
        }
        if binding.component.as_deref().is_some_and(|p| !relative(p)) {
            return Err(format!(
                "{}: SOAP component must be a project-relative path",
                path.display()
            ));
        }
        if let Some(component) = &binding.component
            && (!is_entry(component) || !root.join(component).exists())
        {
            return Err(format!(
                "{}: SOAP component must name a project target: {}",
                path.display(),
                component.display()
            ));
        }
        if binding.header.as_deref().is_some_and(|h| !header_name(h)) {
            return Err(format!(
                "{}: SOAP header must be a .h filename using letters, digits, dots, underscores or hyphens",
                path.display()
            ));
        }
    }
    Ok(configuration)
}

pub fn header_name(header: &str) -> bool {
    header.strip_suffix(".h").is_some_and(|stem| {
        !stem.is_empty()
            && stem
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    })
}
