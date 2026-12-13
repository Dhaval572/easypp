//! Compiler dependency probes for macro-expanded includes and their cached results.

use super::{component_compile_flags, includes::Scan};
use crate::builder;
use easypp_core::{depfile, generated, options::Options, parallel, process, source::Lang, ui};
use easypp_deps::system::System;
use serde::{Deserialize, Serialize};
use std::cell::{OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

pub(super) struct IncludeProbe<'a> {
    opts: &'a Options,
    system: &'a System,
    system_includes: &'a [PathBuf],
    generated_libraries: Option<&'a Path>,
    cache: Option<OnceCell<RefCell<ProbeCache>>>,
}

impl<'a> IncludeProbe<'a> {
    pub(super) fn new(
        opts: &'a Options,
        system: &'a System,
        system_includes: &'a [PathBuf],
        generated_libraries: Option<&'a Path>,
        cache_enabled: bool,
    ) -> Self {
        Self {
            opts,
            system,
            system_includes,
            generated_libraries,
            cache: cache_enabled.then(OnceCell::new),
        }
    }

    pub(super) fn headers<'s>(
        &self,
        scans: impl Iterator<Item = (Option<&'s str>, &'s Scan, &'s [String])>,
    ) -> Vec<HashSet<PathBuf>> {
        let scans: Vec<_> = scans.collect();
        let mut headers = vec![HashSet::new(); scans.len()];
        if scans
            .iter()
            .all(|(_, scan, _)| scan.macro_sources.is_empty())
        {
            return headers;
        }
        let mut cache = self.cache.as_ref().map(|cache| {
            cache
                .get_or_init(|| RefCell::new(ProbeCache::load(self.opts, self.system)))
                .borrow_mut()
        });
        let mut inputs = HashMap::new();
        let mut jobs = Vec::new();
        for (index, (library, scan, extra_flags)) in scans.into_iter().enumerate() {
            if scan.macro_sources.is_empty() {
                continue;
            }
            let dependencies = scan
                .external
                .iter()
                .filter_map(|header| self.system.resolve(header))
                .collect();
            let mut flags: Vec<_> = scan
                .generated
                .as_deref()
                .into_iter()
                .chain(self.generated_libraries)
                .map(|dir| format!("-I{}", dir.display()))
                .collect();
            flags.extend(component_compile_flags(
                self.system,
                self.opts,
                &dependencies,
                library,
            ));
            flags.extend_from_slice(extra_flags);
            for src in scan
                .macro_sources
                .iter()
                .map(PathBuf::as_path)
                .filter(|src| matches!(Lang::of(src), Some(Lang::C | Lang::Cpp)))
            {
                let args = builder::source_flags(self.opts, src, self.system_includes, &flags);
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
        headers
    }

    pub(super) fn codegen_include(&self, key: &str) -> String {
        format!("-I{}", builder::gen_dir(self.opts, key).display())
    }

    pub(super) fn library_includes(&self, library: &super::Library) -> Vec<String> {
        library.codegen.public_include_flags(&builder::gen_dir(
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
        let entries = generated::open_regular(&file)
            .ok()
            .and_then(|file| serde_json::from_reader(BufReader::new(file)).ok())
            .unwrap_or_default();

        let mut context = DefaultHasher::new();
        // Changes to the search path or to its project directory entries can
        // change which file an include finds without modifying the old header.
        system.snapshot().fingerprint().hash(&mut context);
        let mut environment: Vec<_> = std::env::vars_os().collect();
        environment.sort_unstable();
        environment.hash(&mut context);
        project_directories(&mut context);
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
        let prefixes = ["-I", "-iquote", "-isystem", "-idirafter", "-F"];
        let mut arguments = args.iter().map(String::as_str);
        while let Some(argument) = arguments.next() {
            if let Some(path) = prefixes
                .iter()
                .find_map(|prefix| argument.strip_prefix(prefix))
            {
                let path = if path.is_empty() {
                    arguments.next().unwrap_or(".")
                } else {
                    path
                };
                self.directories
                    .entry(PathBuf::from(path))
                    .or_insert_with(|| process::file_stamp(Some(Path::new(path))))
                    .hash(&mut key);
            }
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

fn project_directories(key: &mut DefaultHasher) {
    let mut pending = vec![PathBuf::from("src")];
    let mut seen = HashSet::new();
    while let Some(path) = pending.pop() {
        let Ok(resolved) = path.canonicalize() else {
            continue;
        };
        resolved.hash(key);
        if !seen.insert(resolved) {
            continue;
        }
        process::file_stamp(Some(&path)).hash(key);
        let mut subdirs: Vec<_> = fs::read_dir(path)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| {
                entry
                    .file_type()
                    .is_ok_and(|kind| kind.is_dir() || (kind.is_symlink() && entry.path().is_dir()))
            })
            .map(|entry| entry.path())
            .collect();
        subdirs.sort_unstable();
        pending.extend(subdirs);
    }
}
