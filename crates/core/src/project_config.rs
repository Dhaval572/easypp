//! Optional project metadata. The source layout still defines all targets.

use crate::{generated, layout};
use glob::{MatchOptions, Pattern};
use serde::{
    Deserialize, Deserializer,
    de::{DeserializeOwned, Error as _},
};
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};

pub const FILE: &str = "easypp.conf";

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Configuration {
    pub version: Option<String>,
    pub dependency_manager: Option<DependencyManagerKind>,
    #[serde(default)]
    pub soap: Vec<SoapBinding>,
    #[serde(default)]
    pub exclude: Vec<SourcePattern>,
    #[serde(default)]
    pub compile: Vec<CompileRule>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum DependencyManagerKind {
    #[default]
    None,
    Conan,
    Vcpkg,
    Spack,
}

#[derive(Debug)]
pub struct SourcePattern(Pattern);

impl<'de> Deserialize<'de> for SourcePattern {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        if value.is_empty()
            || !Path::new(&value)
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
        {
            return Err(D::Error::custom(
                "expected a project-relative source pattern",
            ));
        }
        Pattern::new(&value).map(Self).map_err(D::Error::custom)
    }
}

impl SourcePattern {
    fn matches(&self, source: &Path) -> bool {
        source.ancestors().any(|path| {
            self.0.matches_path_with(
                path,
                MatchOptions {
                    require_literal_separator: true,
                    ..MatchOptions::new()
                },
            )
        })
    }
}

pub fn excluded(rules: &[SourcePattern], source: &Path) -> bool {
    rules.iter().any(|rule| rule.matches(source))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompileRule {
    pub path: SourcePattern,
    pub flags: Vec<String>,
    #[serde(skip)]
    scope: PathBuf,
}

pub fn compile_options<'a>(
    rules: &'a [CompileRule],
    source: &'a Path,
) -> impl Iterator<Item = &'a String> {
    rules
        .iter()
        .filter(move |rule| {
            source
                .strip_prefix(&rule.scope)
                .is_ok_and(|relative| rule.path.matches(relative))
        })
        .flat_map(|rule| &rule.flags)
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

fn read_file<T: Default + DeserializeOwned>(path: &Path) -> Result<T, String> {
    let mut file = match generated::open_regular(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(T::default()),
        Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
    };
    let mut text = String::new();
    file.read_to_string(&mut text)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    toml::from_str(&text).map_err(|error| format!("invalid {}: {error}", path.display()))
}

pub fn library_compile_rules(root: &Path, library: &Path) -> Result<Vec<CompileRule>, String> {
    #[derive(Default, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct LibraryConfiguration {
        #[serde(default)]
        compile: Vec<CompileRule>,
    }

    let mut configuration: LibraryConfiguration = read_file(&root.join(library).join(FILE))?;
    for rule in &mut configuration.compile {
        rule.scope = library.to_path_buf();
    }
    Ok(configuration.compile)
}

pub fn read(root: &Path) -> Result<Configuration, String> {
    let path = root.join(FILE);
    let configuration: Configuration = read_file(&path)?;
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
