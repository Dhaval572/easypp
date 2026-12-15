//! Compiler dependency probes for macro-expanded includes and their cached results.

use super::{
    Generated,
    includes::{Resolver, Scan},
    shared_export_symbol,
};
use crate::builder;
use easypp_core::project_config::{self, CompileRule};
use easypp_core::{depfile, generated, options::Options, parallel, process, source::Lang, ui};
use easypp_deps::system::{SysDep, System};
use serde::{Deserialize, Serialize};
use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

pub(super) struct IncludeProbe<'a> {
    opts: &'a Options,
    system: &'a System,
    system_includes: &'a [PathBuf],
    generated: &'a Generated,
    compile: &'a [CompileRule],
    cache: Option<OnceCell<RefCell<ProbeCache>>>,
}

impl<'a> IncludeProbe<'a> {
    pub(super) fn new(
        opts: &'a Options,
        system: &'a System,
        system_includes: &'a [PathBuf],
        generated: &'a Generated,
        compile: &'a [CompileRule],
        cache_enabled: bool,
    ) -> Self {
        Self {
            opts,
            system,
            system_includes,
            generated,
            compile,
            cache: cache_enabled.then(OnceCell::new),
        }
    }

    /// Keep discovery and compilation on the same include paths and shared-library defines.
    pub(super) fn compile_flags(
        &self,
        entry: &Path,
        deps: &BTreeSet<SysDep>,
        library: Option<&str>,
    ) -> Vec<String> {
        let mut flags: Vec<_> = self.generated.include_flags(entry).collect();
        flags.extend(self.system.compile_flags(deps));
        if self.opts.shared
            && let Some(name) = library
        {
            flags.push(format!("-D{}", shared_export_symbol(name)));
        }
        flags
    }

    pub(super) fn source_flags(&self, src: &Path, flags: &[String]) -> Vec<String> {
        let mut args = builder::source_flags(self.opts, src, self.system_includes, flags);
        args.extend(project_config::compile_options(self.compile, src).cloned());
        args
    }

    /// One worker queue for all components that need compiler expansion.
    pub(super) fn expand_macros<'s>(
        &self,
        resolver: &Resolver,
        scans: impl Iterator<Item = (&'s Path, Option<&'s str>, &'s mut Scan, Vec<String>)>,
    ) {
        let scans: Vec<_> = scans
            .filter(|(_, _, scan, _)| !scan.macro_sources.is_empty())
            .collect();
        if scans.is_empty() {
            return;
        }
        let mut headers = vec![HashSet::new(); scans.len()];
        let mut cache = self.cache.as_ref().map(|cache| {
            cache
                .get_or_init(|| RefCell::new(ProbeCache::load(self.opts, self.system)))
                .borrow_mut()
        });
        let mut inputs = HashMap::new();
        let mut jobs = Vec::new();
        for (index, (entry, library, scan, extra_flags)) in scans.iter().enumerate() {
            let dependencies = scan
                .external
                .iter()
                .filter_map(|header| self.system.resolve(header))
                .collect();
            let mut flags = self.compile_flags(entry, &dependencies, *library);
            flags.extend_from_slice(extra_flags);
            for src in scan
                .macro_sources
                .iter()
                .map(PathBuf::as_path)
                .filter(|src| matches!(Lang::of(src), Some(Lang::C | Lang::Cpp)))
            {
                let args = self.source_flags(src, &flags);
                let key = cache.as_mut().map(|cache| cache.key(&args));
                if let Some(entry) = cache.as_ref().and_then(|cache| cache.entries.get(src))
                    && Some(entry.key) == key
                    && entry.inputs.iter().all(|input| {
                        let actual = inputs
                            .entry(input.path.clone())
                            .or_insert_with(|| Input::read(&input.path));
                        actual.as_ref() == Some(input)
                    })
                {
                    headers[index].extend(entry.inputs.iter().map(|input| input.resolved.clone()));
                } else {
                    jobs.push((index, src, args, key));
                }
            }
        }

        let opts = self.opts;
        let results = Mutex::new(Vec::new());
        parallel::for_each(jobs.into_iter(), opts.jobs, |(index, src, args, key)| {
            let start = SystemTime::now();
            let paths = dependencies_for_source(opts, src, &args);
            results
                .lock()
                .unwrap()
                .push((index, src, key, start, paths));
        });

        inputs.clear();
        for (index, src, key, start, paths) in results.into_inner().unwrap() {
            let mut observed = Vec::with_capacity(paths.len());
            let mut complete = paths.iter().any(|path| path == src);
            for path in paths {
                // -MG reports the spelling of missing includes. These entries
                // can be used after generation, so don't cache this answer.
                let input = inputs
                    .entry(path)
                    .or_insert_with_key(|path| Input::read(path));
                if let Some(input) = input {
                    headers[index].insert(input.resolved.clone());
                    complete &= input.modified <= start;
                    observed.push(input.clone());
                } else {
                    complete = false;
                }
            }
            if let Some(cache) = cache.as_mut() {
                if complete && let Some(key) = key {
                    cache.entries.insert(
                        src.to_path_buf(),
                        Entry {
                            key,
                            inputs: observed,
                        },
                    );
                    cache.dirty = true;
                } else if cache.entries.remove(src).is_some() {
                    cache.dirty = true;
                }
            }
        }
        for ((_, own, scan, _), paths) in scans.into_iter().zip(headers) {
            scan.libs.extend(
                paths
                    .iter()
                    .filter_map(|path| resolver.owner(path))
                    .filter(|&name| Some(name) != own)
                    .map(str::to_owned),
            );
        }
    }

    pub(super) fn codegen_include(&self, key: &str) -> String {
        format!("-I{}", builder::gen_dir(self.opts, key).display())
    }

    pub(super) fn library_includes(&self, library: &super::Library) -> Vec<String> {
        library
            .build
            .codegen
            .public_include_flags(&builder::gen_dir(
                self.opts,
                &builder::lib_key(&library.name),
            ))
    }

    pub(super) fn save(&self) {
        if let Some(cache) = self.cache.as_ref().and_then(OnceCell::get)
            && let Err(error) = cache.borrow_mut().save()
        {
            ui::warn(&format!("could not save macro include probes: {error}"));
        }
    }
}

fn dependencies_for_source(opts: &Options, src: &Path, args: &[String]) -> Vec<PathBuf> {
    let output = opts
        .build_command(&args[0])
        .args(&args[1..])
        .args(["-M", "-MG", "-MT", "easypp", "-MF", "-"])
        .arg(src)
        .output();
    let Ok(output) = output else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    depfile::paths(&String::from_utf8_lossy(&output.stdout))
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
struct Input {
    path: PathBuf,
    resolved: PathBuf,
    modified: SystemTime,
    size: u64,
}

impl Input {
    fn read(path: &Path) -> Option<Self> {
        let resolved = path.canonicalize().ok()?;
        let metadata = resolved.metadata().ok()?;
        if !metadata.is_file() {
            return None;
        }
        Some(Self {
            path: path.to_path_buf(),
            resolved,
            modified: metadata.modified().ok()?,
            size: metadata.len(),
        })
    }
}

#[derive(Deserialize, Serialize)]
struct Entry {
    key: u64,
    inputs: Vec<Input>,
}

struct ProbeCache {
    file: PathBuf,
    context: u64,
    toolchains: HashMap<String, String>,
    directories: HashMap<PathBuf, String>,
    entries: HashMap<PathBuf, Entry>,
    dirty: bool,
}

impl ProbeCache {
    fn load(opts: &Options, system: &System) -> Self {
        let file = opts.dir().join("macro-includes.json");
        let entries = crate::cache::read_json(&file).unwrap_or_default();

        let mut context = DefaultHasher::new();
        // Changes to the search path or to its project directory entries can
        // change which file an include finds without modifying the old header.
        crate::cache::hash_scan_context(system.snapshot(), &mut context);
        easypp_core::layout::hash_directory_tree(Path::new("src"), &mut context);
        Self {
            file,
            context: context.finish(),
            toolchains: HashMap::new(),
            directories: HashMap::new(),
            entries,
            dirty: false,
        }
    }

    fn key(&mut self, args: &[String]) -> u64 {
        let mut key = DefaultHasher::new();
        self.context.hash(&mut key);
        args.hash(&mut key);
        self.toolchains
            .entry(args[0].clone())
            .or_insert_with(|| process::program_identity(&args[0]))
            .hash(&mut key);
        for path in crate::cache::include_dirs(args) {
            self.directories
                .entry(path.to_owned())
                .or_insert_with(|| process::file_stamp(Some(path)))
                .hash(&mut key);
        }
        key.finish()
    }

    fn save(&mut self) -> Result<(), String> {
        if self.dirty {
            self.entries.retain(|source, _| source.is_file());
            let content =
                serde_json::to_string(&self.entries).map_err(|error| error.to_string())?;
            generated::write_if_changed(&self.file, &content).map_err(|error| error.to_string())?;
            self.dirty = false;
        }
        Ok(())
    }
}
