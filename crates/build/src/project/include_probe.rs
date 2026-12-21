//! Compiler dependency probes for macro-expanded includes and their cached results.

use super::{
    Discovery,
    includes::{Scan, record},
    shared_export_symbol,
};
use crate::builder;
use easypp_core::{depfile, generated, options::Options, parallel, process, ui};
use easypp_core::{project_config, source::Lang};
use easypp_deps::system::{SysDep, System};
use serde::{Deserialize, Serialize};
use std::cell::OnceCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

struct Probe {
    component: usize,
    consumer: bool,
    source: PathBuf,
    args: Vec<String>,
}

impl Discovery<'_> {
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
            if !cfg!(windows) && !flags.iter().any(|flag| flag == "-fPIC") {
                flags.push("-fPIC".into());
            }
            flags.push(format!("-D{}", shared_export_symbol(name)));
        }
        flags
    }

    pub(super) fn source_flags(&self, src: &Path, flags: &[String]) -> Vec<String> {
        let mut args = builder::source_flags(self.opts, src, self.system_includes, flags);
        args.extend(project_config::compile_options(&self.config.compile, src).cloned());
        args
    }

    /// One worker queue for all components that need compiler expansion.
    pub(super) fn expand_macros<'s>(
        &self,
        scans: impl Iterator<Item = (&'s Path, Option<&'s str>, &'s mut Scan, Vec<String>)>,
    ) -> Result<(), String> {
        let mut scans: Vec<_> = scans
            .filter(|(_, _, scan, _)| {
                !scan.macro_sources.is_empty() || !scan.consumer_headers.is_empty()
            })
            .collect();
        let mut requests = Vec::new();
        for (index, (entry, library, scan, extra_flags)) in scans.iter().enumerate() {
            let dependencies = scan
                .external
                .iter()
                .filter_map(|header| self.system.resolve(header))
                .collect();
            let mut flags = self.compile_flags(entry, &dependencies, *library);
            flags.extend_from_slice(extra_flags);
            for src in &scan.macro_sources {
                requests.push(Probe {
                    component: index,
                    consumer: false,
                    source: src.clone(),
                    args: self.source_flags(src, &flags),
                });
            }
            if scan.consumer_headers.is_empty() {
                continue;
            }
            // Preprocess as a client: no producer-only _EXPORTS symbol or
            // per-implementation flags. The header may be valid only in C.
            let public = scan
                .visibility
                .system
                .iter()
                .filter(|(_, origin)| origin.public)
                .map(|(dep, _)| dep.clone())
                .collect();
            let flags = self.compile_flags(entry, &public, None);
            let files = &self.inventory[*entry];
            let c_only = files.iter().any(|f| Lang::of(f) == Some(Lang::C))
                && !files.iter().any(|f| Lang::of(f) == Some(Lang::Cpp));
            for header in scan.consumer_headers.keys() {
                let (sample, language) =
                    if c_only && header.extension().is_some_and(|ext| ext == "h") {
                        ("client.c", "c-header")
                    } else {
                        ("client.cpp", "c++-header")
                    };
                let mut args = builder::source_flags(
                    self.opts,
                    Path::new(sample),
                    self.system_includes,
                    &flags,
                );
                args.extend(["-x".into(), language.into()]);
                requests.push(Probe {
                    component: index,
                    consumer: true,
                    source: header.clone(),
                    args,
                });
            }
        }
        let mut results = self.probe_files(&requests);
        let mut retries = Vec::new();
        let mut retry_indices = Vec::new();
        for (index, (request, paths)) in requests.iter().zip(&results).enumerate() {
            let (_, own, scan, _) = &mut scans[request.component];
            // -MG reports the spelling of missing includes. A macro can be
            // the first reference to an SDK. Retry once with its flags so its
            // definitions can select additional headers.
            let mut providers = BTreeSet::new();
            for header in paths
                .iter()
                .filter(|p| p.is_relative())
                .filter_map(|p| p.to_str())
            {
                if let Some(dep) = self.system.resolve(header) {
                    scan.external.insert(header.to_owned());
                    providers.insert(dep.clone());
                    if own.is_some() {
                        record(
                            &mut scan.visibility.system,
                            dep,
                            &request.source,
                            request.consumer,
                        );
                    }
                }
            }
            if !providers.is_empty() {
                let mut args = request.args.clone();
                args.extend(self.system.compile_flags(&providers));
                retries.push(Probe {
                    args,
                    source: request.source.clone(),
                    component: request.component,
                    consumer: request.consumer,
                });
                retry_indices.push(index);
            }
        }
        for (index, paths) in retry_indices.into_iter().zip(self.probe_files(&retries)) {
            results[index] = paths;
        }
        for (request, paths) in requests.into_iter().zip(results) {
            let (_, own, scan, _) = &mut scans[request.component];
            self.apply_probe(scan, *own, request, paths)?;
        }
        Ok(())
    }

    fn apply_probe(
        &self,
        scan: &mut Scan,
        own: Option<&str>,
        request: Probe,
        paths: HashSet<PathBuf>,
    ) -> Result<(), String> {
        let Probe {
            source: src,
            consumer,
            ..
        } = request;
        if consumer {
            let unavailable = if !paths.iter().any(|path| path.is_absolute()) {
                // A header requiring context from its includer may not
                // preprocess alone. Keep any literal diagnostic.
                scan.visibility.conservative = true;
                scan.consumer_headers[&src].as_ref()
            } else {
                paths
                    .iter()
                    .filter(|path| self.unavailable_header(path, self.owner(path)))
                    .min()
            };
            if let Some(header) = unavailable {
                if self.excluded_header(header) {
                    return Err(format!(
                        "{} includes excluded header {}. Adjust exclude in easypp.conf or include it only from the implementation.",
                        src.display(),
                        self.display(header)
                    ));
                }
                return Err(format!(
                    "{} includes private header {}. Move the header out of private/ or include it only from the implementation.",
                    src.display(),
                    self.display(header)
                ));
            }
            for header in &scan.external {
                if paths.iter().any(|path| path.ends_with(header))
                    && let Some(dep) = self.system.resolve(header)
                {
                    record(&mut scan.visibility.system, dep, &src, true);
                }
            }
        }
        for name in paths
            .iter()
            .filter_map(|path| self.owner(path))
            .filter(|&name| Some(name) != own)
        {
            scan.libs.insert(name.to_owned());
            if own.is_some() {
                record(
                    &mut scan.visibility.libraries,
                    name.to_owned(),
                    &src,
                    consumer,
                );
            }
        }
        Ok(())
    }

    fn probe_files(&self, requests: &[Probe]) -> Vec<HashSet<PathBuf>> {
        if requests.is_empty() {
            return Vec::new();
        }
        let mut headers = vec![HashSet::new(); requests.len()];
        let mut cache = self.cache.as_ref().map(|cache| {
            cache
                .get_or_init(|| std::cell::RefCell::new(ProbeCache::load(self.opts, self.system)))
                .borrow_mut()
        });
        let mut inputs = HashMap::new();
        let mut jobs = Vec::new();
        for (index, request) in requests.iter().enumerate() {
            let src = request.source.as_path();
            let args = &request.args;
            let key = cache.as_mut().map(|cache| cache.key(args));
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

        let opts = self.opts;
        let results = Mutex::new(Vec::new());
        parallel::for_each(jobs.into_iter(), opts.jobs, |(index, src, args, key)| {
            let start = SystemTime::now();
            let paths = dependencies_for_source(opts, src, args);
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
                    .entry(path.clone())
                    .or_insert_with_key(|path| Input::read(path));
                if let Some(input) = input {
                    headers[index].insert(input.resolved.clone());
                    complete &= input.modified <= start;
                    observed.push(input.clone());
                } else {
                    headers[index].insert(path);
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
    let mut paths = depfile::paths(&String::from_utf8_lossy(&output.stdout));
    if !output.status.success() {
        // A missing SDK can also trigger a downstream #error. Keep only
        // unresolved spellings for discovery, never cache a partial result.
        paths.retain(|path| path.is_relative() && !path.exists());
    }
    paths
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
            modified: process::input_time(&metadata).ok()?,
            size: metadata.len(),
        })
    }
}

#[derive(Deserialize, Serialize)]
struct Entry {
    key: u64,
    inputs: Vec<Input>,
}

pub(super) struct ProbeCache {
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
        let entries = generated::read_cache(&file).unwrap_or_default();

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
        easypp_core::toolchain::response_files(args).hash(&mut key);
        self.toolchains
            .entry(args[0].clone())
            .or_insert_with(|| process::program_identity(&args[0]))
            .hash(&mut key);
        for path in crate::cache::include_dirs(args, None) {
            self.directories
                .entry(path)
                .or_insert_with_key(|path| process::file_stamp(Some(path)))
                .hash(&mut key);
        }
        key.finish()
    }

    fn save(&mut self) -> Result<(), String> {
        if self.dirty {
            self.entries.retain(|source, _| source.is_file());
            let content = generated::encode_cache(&self.file, &self.entries)
                .map_err(|error| error.to_string())?;
            generated::write_if_changed(&self.file, &content).map_err(|error| error.to_string())?;
            self.dirty = false;
        }
        Ok(())
    }
}
