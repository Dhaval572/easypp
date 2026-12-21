//! Optional project metadata. The source layout still defines all targets.

use crate::{generated, layout};
use glob::{MatchOptions, Pattern};
use serde::{
    Deserialize, Deserializer,
    de::{DeserializeOwned, Error as _},
};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};

mod sources;
pub use sources::{Sources, read_with_libraries};

pub const FILE: &str = "easypp.conf";

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Configuration {
    pub version: Option<String>,
    pub dependency_manager: Option<DependencyManagerKind>,
    #[serde(default)]
    pub environment: BTreeMap<String, Environment>,
    #[serde(default)]
    pub packages: Packages,
    #[serde(default)]
    pub target: BTreeMap<String, TargetPackages>,
    #[serde(default)]
    pub dependencies: BTreeMap<String, SourceDependency>,
    #[serde(default)]
    pub soap: Vec<SoapBinding>,
    #[serde(default)]
    pub exclude: Vec<SourcePattern>,
    #[serde(default)]
    pub compile: Vec<CompileRule>,
}

#[derive(Clone, Debug, Deserialize, serde::Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SourceDependency {
    pub git: Option<String>,
    pub tag: Option<String>,
    #[serde(default, deserialize_with = "commit_pin")]
    pub rev: Option<String>,
    pub path: Option<PathBuf>,
    #[serde(default)]
    pub files: BTreeSet<String>,
}

// Use the same identity for declarations, cached records and transitive pins.
fn commit_pin<'de, D: Deserializer<'de>>(input: D) -> Result<Option<String>, D::Error> {
    let mut pin = Option::<String>::deserialize(input)?;
    if let Some(id) = &mut pin {
        id.make_ascii_lowercase();
    }
    Ok(pin)
}

pub const MANAGED_SOURCES: &str = "src/thirdparty/.easypp";

impl Configuration {
    /// Only declared packages participate, even if an old checkout is cached.
    pub fn vendors(&self, root: &Path) -> Vec<PathBuf> {
        let mut dirs = layout::sorted_entries(&root.join(layout::THIRDPARTY_DIR));
        dirs.extend(
            self.dependencies
                .keys()
                .map(|name| root.join(MANAGED_SOURCES).join(name)),
        );
        dirs.retain(|dir| dir.is_dir());
        dirs
    }
}

pub fn is_commit_id(id: &str) -> bool {
    id.len() == 40 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn is_source_name(name: &str) -> bool {
    name.as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        && !name.ends_with('.')
}

fn validate_source(name: &str, source: &SourceDependency) -> Result<(), &'static str> {
    if !is_source_name(name) {
        return Err("expected a single library name");
    }
    if source
        .files
        .iter()
        .any(|file| file.is_empty() || file.starts_with('.') || file.contains(['/', '\\', ':']))
    {
        return Err("files must name visible top-level files or directories");
    }
    if source
        .path
        .as_ref()
        .is_some_and(|p| p.as_os_str().is_empty())
    {
        return Err("path cannot be empty");
    }
    if let Some(url) = &source.git {
        if !(url.starts_with("https://")
            || url.starts_with("file://")
            || Path::new(url).is_absolute()
            || url.starts_with("./")
            || url.starts_with("../"))
            || url.contains(['\n', '\r', '\0'])
            || url.strip_prefix("https://").is_some_and(|s| {
                s.split('/')
                    .next()
                    .is_none_or(|host| host.is_empty() || host.contains('@'))
            })
        {
            return Err("use a credential-free HTTPS Git URL or a local Git repository path");
        }
        if source.tag.is_none() && source.rev.is_none() {
            return Err("git requires a tag or a full commit ID in rev");
        }
        if let Some(tag) = &source.tag
            && (tag.is_empty()
                || tag.starts_with('-')
                || tag.contains("..")
                || !tag
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"./_+-".contains(&b)))
        {
            return Err("invalid Git tag");
        }
        if let Some(rev) = &source.rev
            && !is_commit_id(rev)
        {
            return Err("rev must be a full Git commit ID");
        }
    } else if source.path.is_none() || source.rev.is_some() || source.tag.is_some() {
        return Err("use path for a local dependency or git with tag or rev");
    }
    Ok(())
}

#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum TestRunner {
    Native,
    Reframe,
}

/// A missing package list inherits the native defaults. An explicit table replaces them.
#[derive(Default, Deserialize)]
pub struct Environment {
    pub packages: Option<Packages>,
    pub test_runner: Option<TestRunner>,
    // The Linux HPC crate owns the detailed schemas and validation of these tables.
    #[serde(flatten)]
    pub settings: toml::Table,
}

pub const ENVIRONMENT: &str = "EASYPP_ENVIRONMENT";

/// None preserves automatic discovery in projects without profiles.
/// "local" explicitly selects project defaults without cluster discovery.
pub fn select_environment(
    root: &Path,
    requested: Option<&str>,
    slurm: bool,
) -> Result<Option<String>, String> {
    let profiles = read(root)?.environment;
    let variable = std::env::var(ENVIRONMENT).ok();
    let requested = requested.or(variable.as_deref());
    let cluster = slurm
        || cfg!(target_os = "linux")
            && (std::env::var_os("SLURM_JOB_ID").is_some_and(|s| !s.is_empty())
                || std::env::var_os("LMOD_CMD").is_some_and(|s| Path::new(&s).is_absolute()));
    let name = match requested {
        Some(name) => name,
        None if profiles.is_empty() => return Ok(None),
        None if cluster && profiles.contains_key("hpc") => "hpc",
        None => "local",
    };
    if name != "local" && !profiles.contains_key(name) {
        return Err(format!("unknown environment {name:?} in easypp.conf"));
    }
    Ok(Some(name.to_owned()))
}

impl Configuration {
    fn apply_environment(&mut self, name: Option<&str>) -> Result<(), String> {
        if let Some(name) = name {
            let profile = self
                .environment
                .get_mut(name)
                .ok_or_else(|| format!("unknown environment {name:?} in easypp.conf"))?;
            if let Some(packages) = &mut profile.packages {
                self.packages = std::mem::take(packages);
                self.dependency_manager = None;
            }
        }
        Ok(())
    }
}

pub type Packages = BTreeMap<DependencyManagerKind, Vec<String>>;

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetPackages {
    pub packages: Packages,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Ord, PartialOrd)]
#[serde(rename_all = "lowercase")]
pub enum DependencyManagerKind {
    #[default]
    None,
    Conan,
    Vcpkg,
    Spack,
    Mxe,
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

fn validate_sources(
    path: &Path,
    dependencies: &BTreeMap<String, SourceDependency>,
) -> Result<(), String> {
    for (name, source) in dependencies {
        validate_source(name, source)
            .map_err(|e| format!("{}: dependencies.{name}: {e}", path.display()))?;
    }
    Ok(())
}

/// Formatting needs valid selection rules even when build inputs such as
/// SOAP definitions are not available in the checkout.
pub fn read_exclusions(root: &Path) -> Result<Vec<SourcePattern>, String> {
    Ok(read_file::<Configuration>(&root.join(FILE))?.exclude)
}

pub fn read(root: &Path) -> Result<Configuration, String> {
    let path = root.join(FILE);
    let configuration: Configuration = read_file(&path)?;
    validate_sources(&path, &configuration.dependencies)?;
    for (name, profile) in &configuration.environment {
        if !is_source_name(name) || name == "local" {
            return Err(format!(
                "{}: invalid or reserved environment name {name:?}",
                path.display()
            ));
        }
        for (key, value) in &profile.settings {
            if !matches!(key.as_str(), "lmod" | "easybuild" | "slurm") || !value.is_table() {
                return Err(format!(
                    "{}: invalid environment.{name}.{key} section",
                    path.display()
                ));
            }
        }
    }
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
