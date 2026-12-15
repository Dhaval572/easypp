//! Lightweight include discovery with compiler expansion for macro includes.

use super::{HeaderCheck, Library, include_probe::IncludeProbe};
use crate::{cache::IncludeIndex, modules::Modules};
use easypp_core::{
    layout::LIBS_DIR,
    source::{DEFINES_MAIN, MACRO_INCLUDE, MOC_MARKER, include_target, include_tokens},
    ui,
};
use easypp_deps::system::{SysDep, System};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Maps `#include` directives to the internal library that provides the header.
pub(super) struct Resolver {
    generated_root: Option<PathBuf>,
    canonical_generated_root: Option<PathBuf>,
    /// Library name to its relative and canonical directories.
    libs: BTreeMap<String, (PathBuf, PathBuf)>,
    thirdparty: Vec<PathBuf>,
    configured_includes: Vec<PathBuf>,
    index: RefCell<IncludeIndex>,
}

impl Resolver {
    pub(super) fn new(
        libs: &BTreeMap<String, Library>,
        thirdparty: &[PathBuf],
        index: IncludeIndex,
        generated_root: Option<&Path>,
        configured_includes: Vec<PathBuf>,
    ) -> Self {
        Resolver {
            generated_root: generated_root.map(Path::to_path_buf),
            canonical_generated_root: generated_root.and_then(|path| path.canonicalize().ok()),
            libs: libs
                .values()
                .map(|l| {
                    let canonical = fs::canonicalize(&l.dir).unwrap_or_else(|_| l.dir.clone());
                    (l.name.clone(), (l.dir.clone(), canonical))
                })
                .collect(),
            thirdparty: thirdparty.to_vec(),
            configured_includes,
            index: RefCell::new(index),
        }
    }

    /// Finds the header the same way the compiler will: next to the including
    /// file, then under src/libs (so `"mylib/header.hpp"`), then in
    /// src/thirdparty. Anything else is left to the system.
    fn resolve(
        &self,
        from: &Path,
        include: &str,
        search_here: bool,
        generated: Option<&Path>,
    ) -> Option<PathBuf> {
        let here = search_here
            .then(|| from.parent())
            .flatten()
            .map(|p| p.join(include));
        let project_paths = here
            .into_iter()
            .chain(std::iter::once(Path::new(LIBS_DIR).join(include)))
            .chain(generated.map(|dir| dir.join(include)))
            .chain(self.generated_root.as_ref().map(|dir| dir.join(include)));
        for candidate in project_paths {
            if candidate.is_file() {
                return fs::canonicalize(&candidate).ok();
            }
        }
        // A caller can add a public include root inside a library via CPPFLAGS.
        // Leave external headers to normal system dependency discovery.
        for dir in &self.configured_includes {
            let candidate = dir.join(include);
            if candidate.is_file() {
                let canonical = fs::canonicalize(&candidate).ok()?;
                return self.owner(&canonical).is_some().then_some(canonical);
            }
        }
        self.thirdparty
            .iter()
            .map(|dir| dir.join(include))
            .find(|candidate| candidate.is_file())
            .and_then(|candidate| fs::canonicalize(candidate).ok())
    }

    pub(super) fn into_index(self) -> IncludeIndex {
        self.index.into_inner()
    }

    /// Check reachable library headers for macro includes without expanding
    /// the conventional library edges that the regular scan collects.
    fn has_macro_include(&self, mut headers: Vec<PathBuf>, visited: &mut HashSet<PathBuf>) -> bool {
        while let Some(header) = headers.pop() {
            for token in self.file_includes(&header) {
                if token == MACRO_INCLUDE {
                    return true;
                }
                if token.starts_with('#') {
                    continue;
                }
                let (include, search_here) = include_target(&token);
                if let Some(next) = self.resolve(&header, include, search_here, None)
                    && visited.insert(next.clone())
                {
                    headers.push(next);
                }
            }
        }
        false
    }

    /// True if `file` defines `main()`.
    pub(super) fn defines_main(&self, file: &Path) -> bool {
        let canonical = fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf());
        self.file_includes(&canonical)
            .iter()
            .any(|i| i == DEFINES_MAIN)
    }

    fn file_includes(&self, canonical: &Path) -> Vec<String> {
        self.index.borrow_mut().includes(canonical, include_tokens)
    }

    /// The library that has `include` as a file, when it was written without
    /// the library's folder.
    fn library_with_file(&self, include: &str) -> Option<&str> {
        self.libs
            .iter()
            .find(|(_, (dir, _))| dir.join(include).is_file())
            .map(|(name, _)| name.as_str())
    }

    /// A path relative to the project root, for messages.
    fn display(&self, canonical: &Path) -> String {
        let root = std::env::current_dir().unwrap_or_default();
        canonical
            .strip_prefix(&root)
            .unwrap_or(canonical)
            .display()
            .to_string()
    }

    fn owner(&self, canonical: &Path) -> Option<&str> {
        let generated_library = self
            .canonical_generated_root
            .as_ref()
            .and_then(|root| canonical.strip_prefix(root).ok())
            .and_then(|path| path.iter().next());
        self.libs
            .iter()
            .find(|(name, (_, dir))| {
                canonical.starts_with(dir)
                    || generated_library.is_some_and(|part| part == name.as_str())
            })
            .map(|(name, _)| name.as_str())
    }

    pub(super) fn header_libraries(
        &self,
        system: &System,
        headers: BTreeSet<String>,
        component: &str,
    ) -> Result<BTreeMap<String, Option<SysDep>>, String> {
        let mut libraries = BTreeMap::new();
        for header in headers {
            system.check_header_provider(&header)?;
            let dependency = system.resolve(&header);
            if let Some(installed) = &dependency
                && let Some((name, (dir, _))) = system
                    .inferred_library_names(&header, installed)
                    .iter()
                    .find_map(|name| self.libs.get_key_value(name))
            {
                return Err(format!(
                    "{component} needs <{header}>, but provider {} links an installed library with the same name as '{name}'. Use a header from {} or generate it as part of this build.",
                    installed.label(),
                    dir.display()
                ));
            }
            if dependency.is_some() || system.is_system_header(&header) {
                libraries.insert(header, dependency);
            }
        }
        Ok(libraries)
    }

    /// Returns the internal libraries `files` include from, and the includes
    /// not found in the project (left for the system). Follows includes
    /// through non-library headers, e.g. one next to an executable, or a
    /// third-party header.
    pub(super) fn scan(
        &self,
        files: &[PathBuf],
        own_lib: Option<&str>,
        modules: &Modules,
        check_header: Option<(&System, HeaderCheck<'_>)>,
        probe_sources: Option<&[PathBuf]>,
        generated: Option<&Path>,
    ) -> Scan {
        let mut found = BTreeSet::new();
        let mut external = BTreeSet::new();
        let mut visited: HashSet<PathBuf> = HashSet::new();
        let mut work: Vec<PathBuf> = files
            .iter()
            .map(|f| fs::canonicalize(f).unwrap_or_else(|_| f.clone()))
            .collect();
        visited.extend(work.iter().cloned());
        // The component's own files, to report which of them need moc.
        let own: HashMap<PathBuf, &PathBuf> = work.iter().cloned().zip(files).collect();
        let mut moc = Vec::new();
        let mut defines_main = false;
        let mut macro_include = false;
        let mut library_headers = Vec::new();

        while let Some(file) = work.pop() {
            let file_includes = self.file_includes(&file);
            let headers = own
                .get(&file)
                .into_iter()
                .flat_map(|source| modules.headers(source))
                .map(|header| (header.name.as_str(), header.quoted));
            for (include, search_here) in file_includes
                .iter()
                .map(|token| include_target(token))
                .chain(headers)
            {
                if include == MOC_MARKER {
                    if let Some(original) = own.get(&file) {
                        moc.push((*original).clone());
                    }
                    continue;
                }
                if include == DEFINES_MAIN {
                    defines_main = defines_main || own.contains_key(&file);
                    continue;
                }
                if include == MACRO_INCLUDE {
                    macro_include = true;
                    continue;
                }
                let Some(header) = self.resolve(&file, include, search_here, generated) else {
                    if let Some(lib) = self.library_with_file(include) {
                        ui::warn(&format!(
                            "{} includes \"{include}\", which is in library '{lib}': \
                             write #include \"{lib}/{include}\"",
                            self.display(&file)
                        ));
                    }
                    if let Some((system, check)) = check_header {
                        check(system, include, own.get(&file).copied().unwrap_or(&file));
                    }
                    external.insert(include.to_string());
                    continue;
                };
                match self.owner(&header) {
                    Some(lib) => {
                        if Some(lib) != own_lib {
                            found.insert(lib.to_string());
                        }
                        if probe_sources.is_some() && visited.insert(header.clone()) {
                            library_headers.push(header);
                        }
                    }
                    None => {
                        if visited.insert(header.clone()) {
                            work.push(header);
                        }
                    }
                }
            }
        }
        let macro_sources = if let Some(sources) = probe_sources
            && (macro_include || self.has_macro_include(library_headers, &mut visited))
        {
            sources
                .iter()
                .filter(|src| {
                    let canonical = fs::canonicalize(src).unwrap_or_else(|_| src.to_path_buf());
                    self.has_macro_include(vec![canonical.clone()], &mut HashSet::from([canonical]))
                })
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        moc.sort();
        Scan {
            libs: found,
            external,
            moc,
            defines_main,
            macro_sources,
            generated: generated.map(Path::to_path_buf),
        }
    }

    /// Probe all components in this discovery phase with one worker queue.
    pub(super) fn expand_macros<'a>(
        &self,
        probe: &IncludeProbe<'_>,
        components: impl Iterator<Item = (Option<&'a str>, &'a mut Scan, Vec<String>)>,
    ) {
        let components: Vec<_> = components.collect();
        let headers = probe.headers(
            components
                .iter()
                .map(|(library, scan, flags)| (*library, &**scan, flags.as_slice())),
        );
        for ((own_lib, scan, _), paths) in components.into_iter().zip(headers) {
            for path in paths {
                if let Some(lib) = self.owner(&path)
                    && Some(lib) != own_lib
                {
                    scan.libs.insert(lib.to_owned());
                }
            }
        }
    }
}

/// What scanning a component's files found.
pub(super) struct Scan {
    /// Internal libraries it includes from.
    pub(super) libs: BTreeSet<String>,
    /// Includes not found in the project, for the system to resolve.
    pub(super) external: BTreeSet<String>,
    /// Its own files that need moc.
    pub(super) moc: Vec<PathBuf>,
    /// One of its own files defines main().
    pub(super) defines_main: bool,
    pub(super) macro_sources: Vec<PathBuf>,
    pub(super) generated: Option<PathBuf>,
}
