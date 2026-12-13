//! Optional project metadata. The source layout still defines all targets.

use easypp_core::generated;
use serde::Deserialize;
use std::io::{ErrorKind, Read};
use std::path::Path;

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Configuration {
    pub version: Option<String>,
}

pub(crate) fn read(root: &Path) -> Result<Configuration, String> {
    let path = root.join("easypp.conf");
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
    Ok(configuration)
}
