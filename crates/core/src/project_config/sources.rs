//! Resolve only reachable manifests. The same walk drives installation,
//! discovery, batch snapshots and reports, including offline verification.
use super::{
    CompileRule, Configuration, FILE, MANAGED_SOURCES, SourceDependency, excluded, read, read_file,
    validate_sources,
};
use crate::layout;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

type Dependencies = BTreeMap<String, SourceDependency>;

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Library {
    #[serde(default)]
    packages: super::Packages,
    #[serde(default)]
    environment: BTreeMap<String, super::Environment>,
    #[serde(default)]
    target: BTreeMap<String, super::TargetPackages>,
    #[serde(default)]
    compile: Vec<CompileRule>,
    #[serde(default)]
    dependencies: Dependencies,
    #[serde(rename = "version")]
    _version: Option<String>,
}

pub struct Sources<'a> {
    root: &'a Path,
    config: Configuration,
    environment: Option<String>,
    libraries: Vec<(PathBuf, Dependencies)>,
}

pub fn read_with_libraries(root: &Path, userspace: bool) -> Result<Configuration, String> {
    let sources = Sources::collect(root, read(root)?, userspace, None)?;
    if userspace {
        sources.resolve(|_, _| Ok(None))
    } else {
        Ok(sources.config)
    }
}

impl<'a> Sources<'a> {
    pub fn new(root: &'a Path) -> Result<Self, String> {
        Self::collect(root, read(root)?, true, None)
    }

    pub fn for_environment(
        root: &'a Path,
        mut config: Configuration,
        environment: Option<&str>,
    ) -> Result<Self, String> {
        config.apply_environment(environment)?;
        Self::collect(root, config, true, environment)
    }

    fn collect(
        root: &'a Path,
        config: Configuration,
        userspace: bool,
        environment: Option<&str>,
    ) -> Result<Self, String> {
        let mut sources = Self {
            root,
            config,
            environment: environment.map(str::to_owned),
            libraries: Vec::new(),
        };
        for base in [layout::LIBS_DIR, layout::THIRDPARTY_DIR] {
            if !userspace && base == layout::THIRDPARTY_DIR {
                continue;
            }
            for dir in layout::sorted_entries(&root.join(base)) {
                let relative = dir.strip_prefix(root).unwrap();
                if dir.is_dir() && !excluded(&sources.config.exclude, relative) {
                    let dependencies = sources.library(relative, None)?;
                    if !dependencies.is_empty() {
                        sources.libraries.push((relative.to_owned(), dependencies));
                    }
                }
            }
        }
        Ok(sources)
    }

    fn library(&mut self, dir: &Path, staged: Option<PathBuf>) -> Result<Dependencies, String> {
        let path = staged.unwrap_or_else(|| self.root.join(dir)).join(FILE);
        let mut library: Library = read_file(&path)?;
        validate_sources(&path, &library.dependencies)?;
        // A library may adapt its requirements, never the application's scheduler or modules.
        if let Some(name) = &self.environment
            && let Some(profile) = library.environment.remove(name)
            && let Some(packages) = profile.packages
        {
            library.packages = packages;
        }
        for (kind, specs) in library.packages {
            self.config.packages.entry(kind).or_default().extend(specs);
        }
        for (target, group) in library.target {
            let packages = &mut self.config.target.entry(target).or_default().packages;
            for (kind, specs) in group.packages {
                packages.entry(kind).or_default().extend(specs);
            }
        }
        for rule in &mut library.compile {
            rule.scope = dir.to_owned();
        }
        self.config.compile.extend(library.compile);
        Ok(library.dependencies)
    }

    pub fn is_empty(&self) -> bool {
        self.config.dependencies.is_empty() && self.libraries.is_empty()
    }

    /// The callback may supply a staged manifest directory. Compile rules
    /// always use the final path, including during a pending update.
    pub fn resolve(
        mut self,
        mut prepare: impl FnMut(&str, &SourceDependency) -> Result<Option<PathBuf>, String>,
    ) -> Result<Configuration, String> {
        let direct = std::mem::take(&mut self.config.dependencies);
        let mut walk = Walk {
            direct: &direct,
            prepare: &mut prepare,
            chain: Vec::new(),
            origins: BTreeMap::new(),
        };
        for (name, source) in &direct {
            walk.visit(&mut self, name, source.clone(), None)?;
        }
        for (dir, dependencies) in std::mem::take(&mut self.libraries) {
            walk.chain.push(dir.display().to_string());
            for (name, mut source) in dependencies {
                source.rebase(&dir);
                walk.visit(&mut self, &name, source, None)?;
            }
            walk.chain.pop();
        }
        Ok(self.config)
    }
}

type Prepare<'a> = dyn FnMut(&str, &SourceDependency) -> Result<Option<PathBuf>, String> + 'a;

struct Walk<'a> {
    direct: &'a Dependencies,
    prepare: &'a mut Prepare<'a>,
    chain: Vec<String>,
    origins: BTreeMap<String, String>,
}

impl Walk<'_> {
    fn visit(
        &mut self,
        sources: &mut Sources<'_>,
        name: &str,
        mut source: SourceDependency,
        parent: Option<&SourceDependency>,
    ) -> Result<(), String> {
        let cycle = self.chain.iter().any(|parent| parent == name);
        self.chain.push(name.to_owned());
        let chain = self.chain.join(" -> ");
        if cycle {
            return Err(format!("source dependency cycle: {chain}"));
        }
        if self.chain.len() > 64 {
            return Err(format!("source dependency nesting too deep: {chain}"));
        }
        // An explicit root path is a development override throughout the graph.
        if let Some(local) = self.direct.get(name).filter(|s| s.path.is_some()) {
            source = local.clone();
        } else if let Some(parent) = parent {
            source
                .resolve_relative_to(parent)
                .map_err(|e| format!("{chain}: {e}"))?;
        }
        if let Some(previous) = sources.config.dependencies.get(name) {
            if previous != &source {
                return Err(format!(
                    "conflicting source dependency '{name}': {} and {chain}",
                    self.origins[name]
                ));
            }
        } else {
            let staged = (self.prepare)(name, &source).map_err(|e| format!("{chain}: {e}"))?;
            let dir = Path::new(MANAGED_SOURCES).join(name);
            let children = sources
                .library(&dir, staged)
                .map_err(|e| format!("{chain}: {e}"))?;
            for (child, spec) in children {
                self.visit(sources, &child, spec, Some(&source))?;
            }
            self.origins.insert(name.to_owned(), chain);
            sources.config.dependencies.insert(name.to_owned(), source);
        }
        self.chain.pop();
        Ok(())
    }
}

impl SourceDependency {
    fn resolve_relative_to(&mut self, parent: &Self) -> Result<(), &'static str> {
        if let Some(path) = &parent.path {
            self.rebase(path);
            return Ok(());
        }
        // A fetched manifest cannot opt the caller into copying host files.
        let repo = parent.git.as_deref().unwrap();
        if self.path.is_some() {
            return Err(
                "a Git dependency cannot select a local path. Set a path override in the project easypp.conf",
            );
        }
        if repo.starts_with("https://") {
            if !self.git.as_deref().unwrap().starts_with("https://") {
                return Err("remote Git dependencies may only request HTTPS repositories");
            }
        } else {
            self.rebase(Path::new(repo.strip_prefix("file://").unwrap_or(repo)));
        }
        Ok(())
    }

    fn rebase(&mut self, base: &Path) {
        if let Some(path) = &mut self.path {
            *path = joined(base, path);
        }
        if let Some(git) = &mut self.git
            && (git.starts_with("./") || git.starts_with("../"))
        {
            *git = joined(base, Path::new(git)).to_string_lossy().into_owned();
        }
    }
}

// Keep relative paths portable across batch snapshots, without consulting the
// submitting host's filesystem. Two siblings may refer to the same ../library.
fn joined(base: &Path, path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for part in base.join(path).components() {
        match part {
            Component::CurDir => (),
            Component::ParentDir if result.file_name().is_some() => {
                result.pop();
            }
            _ => result.push(part),
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn remote_manifests_share_https_pins_and_cannot_request_local_git() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let manifest = |name: &str, git: &str, tag: &str| {
            let dir = root.join(MANAGED_SOURCES).join(name);
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join(FILE),
                format!("[dependencies]\nshared={{git='{git}',tag='{tag}'}}"),
            )
            .unwrap();
        };
        fs::write(root.join(FILE), "[dependencies]\na={git='https://example.org/a',tag='v1'}\nb={git='https://example.org/b',tag='v1'}").unwrap();
        let shared = "https://example.org/shared";
        manifest("a", shared, "v1");
        manifest("b", shared, "v1");
        let mut prepared = Vec::new();
        Sources::new(root)
            .unwrap()
            .resolve(|name, _| {
                prepared.push(name.to_owned());
                Ok(None)
            })
            .unwrap();
        assert_eq!(prepared, ["a", "shared", "b"]);
        let error = || read_with_libraries(root, true).err().unwrap();
        manifest("b", shared, "v2");
        assert!(error().contains("a -> shared and b -> shared"));
        for local in ["file:///tmp/other", "../other"] {
            manifest("b", local, "v1");
            assert!(error().contains("only request HTTPS"));
        }
    }
}
