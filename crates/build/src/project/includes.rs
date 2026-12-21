//! Lightweight include discovery with compiler expansion for macro includes.

use super::{BuildInputs, Discovery, Origin, Visibility, private_header};
use crate::modules::Modules;
use easypp_core::{
    layout::{LIBS_DIR, THIRDPARTY_DIR},
    project_config,
    source::{
        DEFINES_MAIN, Lang, MACRO_INCLUDE, MOC_MARKER, has_header_extension, include_target,
        include_tokens,
    },
    ui,
};
use easypp_deps::system::SysDep;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

pub(super) fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_owned())
}

impl Discovery<'_> {
    /// Finds the header the same way the compiler will: next to the including
    /// file, then under src/libs (so `"mylib/header.hpp"`), then in
    /// src/thirdparty. Anything else is left to the system.
    fn resolve_include(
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
        self.system_includes
            .iter()
            .map(|dir| dir.join(include))
            .find(|candidate| candidate.is_file())
            .and_then(|candidate| fs::canonicalize(candidate).ok())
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
                if let Some(next) = self.resolve_include(&header, include, search_here, None)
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
        self.file_includes(&canonical(file))
            .iter()
            .any(|i| i == DEFINES_MAIN)
    }

    /// How the component's own files include Unity's header, if they do.
    pub(super) fn unity_include(&self, entry: &Path) -> Option<String> {
        self.inventory[entry].iter().find_map(|file| {
            self.file_includes(&canonical(file))
                .iter()
                .filter(|token| !token.starts_with('#'))
                .map(|token| include_target(token).0)
                .find(|include| {
                    Path::new(include)
                        .file_name()
                        .is_some_and(|name| name == crate::unity::HEADER)
                })
                .map(str::to_owned)
        })
    }

    fn file_includes(&self, canonical: &Path) -> Vec<String> {
        self.index.borrow_mut().includes(canonical, include_tokens)
    }

    /// The library that has `include` as a file, when it was written without
    /// the library's folder.
    fn library_with_file(&self, include: &str) -> Option<&str> {
        self.library_dirs
            .iter()
            .find(|(_, (dir, _))| dir.join(include).is_file())
            .map(|(name, _)| name.as_str())
    }

    /// A path relative to the project root, for messages.
    pub(super) fn display(&self, canonical: &Path) -> String {
        canonical
            .strip_prefix(&self.canonical_root)
            .unwrap_or(canonical)
            .display()
            .to_string()
    }

    // An excluded library may have no entry in library_dirs. Check the
    // project-relative path even when no component owns this include.
    pub(super) fn excluded_header(&self, header: &Path) -> bool {
        !self.config.exclude.is_empty()
            && header.strip_prefix(&self.canonical_root).is_ok_and(|path| {
                (path.starts_with(LIBS_DIR) || path.starts_with(THIRDPARTY_DIR))
                    && project_config::excluded(&self.config.exclude, path)
            })
    }

    pub(super) fn unavailable_header(&self, header: &Path, owner: Option<&str>) -> bool {
        self.excluded_header(header)
            || owner.is_some_and(|name| {
                let (dir, root) = &self.library_dirs[name];
                dir.starts_with(LIBS_DIR) && header.strip_prefix(root).is_ok_and(private_header)
            })
    }

    pub(super) fn owner(&self, canonical: &Path) -> Option<&str> {
        let generated_library = self
            .canonical_generated_root
            .as_ref()
            .and_then(|root| canonical.strip_prefix(root).ok())
            .and_then(|path| path.iter().next());
        self.library_dirs
            .iter()
            .find(|(name, (_, dir))| {
                canonical.starts_with(dir)
                    || generated_library.is_some_and(|part| part == name.as_str())
            })
            .map(|(name, _)| name.as_str())
    }

    pub(super) fn header_libraries(
        &self,
        headers: BTreeSet<String>,
        component: &str,
    ) -> Result<BTreeMap<String, Option<SysDep>>, String> {
        let mut libraries = BTreeMap::new();
        for header in headers {
            self.system.check_header_provider(&header)?;
            let dependency = self.system.resolve(&header);
            if let Some(installed) = &dependency
                && let Some((name, (dir, _))) = self
                    .system
                    .inferred_library_names(&header, installed)
                    .iter()
                    .find_map(|name| self.library_dirs.get_key_value(name))
            {
                return Err(format!(
                    "{component} needs <{header}>, but provider {} links an installed library with the same name as '{name}'. Use a header from {} or generate it as part of this build.",
                    installed.label(),
                    dir.display()
                ));
            }
            if dependency.is_some() || self.system.is_system_header(&header) {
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
        entry: &Path,
        modules: &Modules,
        own_lib: Option<&str>,
        build: Option<&BuildInputs>,
    ) -> Scan {
        let check_header = build.and(self.check_header);
        let files = &self.inventory[entry];
        let generated = self.generated.include_dir(entry);
        let mut scan = Scan::default();
        let mut visited: HashSet<PathBuf> = HashSet::new();
        let mut work: Vec<PathBuf> = files.iter().map(|f| canonical(f)).collect();
        visited.extend(work.iter().cloned());
        // The component's own files, to report which of them need moc.
        let own: HashMap<PathBuf, &PathBuf> = work.iter().cloned().zip(files).collect();
        let mut macro_include = false;
        let mut library_headers = Vec::new();

        while let Some(file) = work.pop() {
            let source = own.get(&file).map_or(file.as_path(), |p| p.as_path());
            if source
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
            {
                continue;
            }
            let public = modules.provides(source)
                || (has_header_extension(source)
                    && !source.strip_prefix(entry).is_ok_and(private_header)
                    // A header reached only through an excluded directory
                    // is not itself an entry point for consumers.
                    && (own.contains_key(&file) || !self.excluded_header(&file)));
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
                        scan.moc.push((*original).clone());
                    }
                    continue;
                }
                if include == DEFINES_MAIN {
                    scan.defines_main |= own.contains_key(&file);
                    continue;
                }
                if include == MACRO_INCLUDE {
                    macro_include = true;
                    if public && entry.starts_with(LIBS_DIR) && build.is_some() {
                        scan.consumer_headers.entry(source.into()).or_default();
                    }
                    continue;
                }
                let Some(header) = self.resolve_include(&file, include, search_here, generated)
                else {
                    if let Some(lib) = self.library_with_file(include) {
                        ui::warn(&format!(
                            "{} includes \"{include}\", which is in library '{lib}': \
                             write #include \"{lib}/{include}\"",
                            self.display(&file)
                        ));
                    }
                    if let Some(check) = check_header {
                        let source = own.get(&file).copied().unwrap_or(&file);
                        check(self.system, include, source);
                    }
                    if own_lib.is_some()
                        && build.is_some()
                        && let Some(dep) = self.system.resolve(include)
                    {
                        record(&mut scan.visibility.system, dep, source, public);
                    }
                    scan.external.insert(include.to_string());
                    continue;
                };
                let owner = self.owner(&header);
                if public
                    && own_lib.is_some()
                    && build.is_some()
                    && self.unavailable_header(&header, owner)
                {
                    scan.consumer_headers
                        .insert(source.into(), Some(header.clone()));
                }
                match owner {
                    Some(lib) => {
                        if Some(lib) != own_lib {
                            scan.libs.insert(lib.to_string());
                            if own_lib.is_some() && build.is_some() {
                                record(
                                    &mut scan.visibility.libraries,
                                    lib.to_owned(),
                                    source,
                                    public,
                                );
                            }
                        }
                        if public && own_lib.is_some() && build.is_some() {
                            // Including an implementation file makes its dependencies visible too.
                            if Lang::of(&header).is_some() {
                                scan.visibility.conservative = true;
                            }
                        }
                        if build.is_some() && visited.insert(header.clone()) {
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
        if let Some(build) = build
            && (macro_include || self.has_macro_include(library_headers, &mut visited))
        {
            for src in &build.sources {
                if matches!(Lang::of(src), Some(Lang::C | Lang::Cpp)) {
                    let path = canonical(src);
                    if self.has_macro_include(vec![path.clone()], &mut HashSet::from([path])) {
                        scan.macro_sources.push(src.clone());
                    }
                }
            }
        }
        scan.moc.sort();
        scan
    }
}

pub(super) fn record<K: Ord>(map: &mut BTreeMap<K, Origin>, key: K, source: &Path, public: bool) {
    let origin = map.entry(key).or_insert_with(|| Origin {
        file: source.into(),
        public,
    });
    if public && !origin.public {
        origin.public = true;
        origin.file = source.into();
    }
}

/// What scanning a component's files found.
#[derive(Default)]
pub(super) struct Scan {
    pub(super) visibility: Visibility,
    /// Public headers needing a consumer probe and any literal non-installed include.
    pub(super) consumer_headers: BTreeMap<PathBuf, Option<PathBuf>>,
    /// Internal libraries it includes from.
    pub(super) libs: BTreeSet<String>,
    /// Includes not found in the project, for the system to resolve.
    pub(super) external: BTreeSet<String>,
    /// Its own files that need moc.
    pub(super) moc: Vec<PathBuf>,
    /// One of its own files defines main().
    pub(super) defines_main: bool,
    pub(super) macro_sources: Vec<PathBuf>,
}
