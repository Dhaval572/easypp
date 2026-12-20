//! Dependencies between project-local C++ named module units.
mod cache;

use easypp_core::{
    cond::Conditions,
    depfile,
    options::Options,
    process,
    source::{Lang, mask_comments_and_literals},
    toolchain,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

type HeaderResolution = Arc<Mutex<Option<PathBuf>>>;

#[derive(Clone, Default, Debug, serde::Deserialize, serde::Serialize)]
struct Unit {
    provides: Option<String>,
    imports: BTreeSet<String>,
    headers: BTreeSet<HeaderUnit>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Deserialize, serde::Serialize)]
pub struct HeaderUnit {
    pub name: String,
    pub quoted: bool,
}

#[derive(Default, Debug)]
pub struct Modules {
    units: BTreeMap<PathBuf, Unit>,
    providers: BTreeMap<String, (PathBuf, Option<String>)>,
    plans: BTreeMap<PathBuf, Plan>,
    standard: BTreeMap<PathBuf, Vec<String>>,
    header_resolutions: Mutex<HashMap<Vec<String>, HeaderResolution>>,
}

#[derive(Default, Debug)]
pub struct Plan {
    pub imports: BTreeSet<String>,
}

#[derive(Clone, Copy)]
pub(crate) struct Source<'a> {
    pub path: &'a Path,
    pub component: &'a Path,
    pub library: Option<&'a str>,
}

impl Modules {
    pub(crate) fn discover<'a>(
        sources: impl Iterator<Item = Source<'a>>,
        opts: &Options,
        system: &easypp_deps::system::Snapshot,
        cache_enabled: bool,
        flags: impl FnMut(Source<'a>) -> Vec<String>,
    ) -> Result<Self, String> {
        let mut graph = Self::default();
        let mut lexical = cache::Lexical::load(opts, cache_enabled);
        let mut sources: Vec<_> = sources
            .filter(|src| Lang::of(src.path) == Some(Lang::Cpp))
            .filter_map(|src| lexical.parse(src.path).map(|unit| (src, unit)))
            .collect();
        lexical.save();
        // Direct declarations are a cheap indication that the project uses
        // named modules. The scanner can also find imports in included headers.
        if sources
            .iter()
            .any(|(_, unit)| unit.provides.is_some() || !unit.imports.is_empty())
        {
            scan_named_modules(&mut sources, opts, system, cache_enabled, flags);
        }
        for (src, unit) in sources {
            let path = src.path;
            if let Some(name) = &unit.provides
                && let Some((previous, _)) = graph.providers.insert(
                    name.clone(),
                    (path.to_path_buf(), src.library.map(str::to_owned)),
                )
            {
                return Err(format!(
                    "module '{name}' is provided by both {} and {}",
                    previous.display(),
                    path.display()
                ));
            }
            if unit.provides.is_some() || !unit.imports.is_empty() || !unit.headers.is_empty() {
                graph.units.insert(path.to_path_buf(), unit);
            }
        }
        if opts.cross.is_some() && !graph.units.is_empty() {
            return Err("C++ modules and header units are not available for cross targets.".into());
        }
        if !graph.units.is_empty() && !toolchain::clang_cpp() {
            return Err(
                "C++ modules and header units require Clang. Load a Clang module or set CXX."
                    .into(),
            );
        }
        graph.add_standard_modules()?;
        let mut active = BTreeSet::new();
        for path in graph.units.keys() {
            visit(
                path,
                &graph.units,
                &graph.providers,
                &mut graph.plans,
                &mut active,
            )?;
        }
        Ok(graph)
    }

    pub fn provider(&self, name: &str) -> &Path {
        &self.providers[name].0
    }

    pub fn provides(&self, src: &Path) -> bool {
        self.units.get(src).is_some_and(|u| u.provides.is_some())
    }

    pub fn plan(&self, src: &Path) -> Option<&Plan> {
        self.plans.get(src)
    }

    pub fn headers(&self, src: &Path) -> impl Iterator<Item = &HeaderUnit> {
        self.units
            .get(src)
            .into_iter()
            .flat_map(|unit| &unit.headers)
    }

    pub fn resolve_header(&self, mut command: Vec<String>, name: &str) -> Option<PathBuf> {
        command.extend([
            // The driver lists sanitizer ignorelists before the primary input.
            // Suppress them only in this lookup, not when compiling the PCM.
            "-fno-sanitize-ignorelist".into(),
            "-M".into(),
            "-MT".into(),
            "header".into(),
            "--".into(),
            name.into(),
        ]);
        let entry = self
            .header_resolutions
            .lock()
            .unwrap()
            .entry(command.clone())
            .or_default()
            .clone();
        let mut resolution = entry.lock().unwrap();
        if let Some(path) = &*resolution {
            return Some(path.clone());
        }
        let output = Command::new(&command[0])
            .args(&command[1..])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let text = String::from_utf8(output.stdout).ok()?;
        let path = depfile::paths(&text).first()?.canonicalize().ok()?;
        *resolution = Some(path.clone());
        Some(path)
    }

    pub fn has_header_units(&self) -> bool {
        self.units.values().any(|unit| !unit.headers.is_empty())
    }

    pub fn is_empty(&self) -> bool {
        self.units.is_empty()
    }

    pub fn standard_sources(&self) -> impl Iterator<Item = (&Path, &[String])> {
        self.standard
            .iter()
            .map(|(path, flags)| (path.as_path(), flags.as_slice()))
    }

    pub fn required_standard_sources<'a, 'b>(
        &'a self,
        sources: impl Iterator<Item = &'b Path>,
    ) -> BTreeSet<&'a Path> {
        if self.standard.is_empty() {
            return BTreeSet::new();
        }
        sources
            .filter_map(|src| self.plan(src))
            .flat_map(|plan| &plan.imports)
            .map(|name| self.provider(name))
            .filter(|path| self.is_standard_source(path))
            .collect()
    }

    pub fn is_standard_source(&self, path: &Path) -> bool {
        self.standard.contains_key(path)
    }

    fn add_standard_modules(&mut self) -> Result<(), String> {
        let names: BTreeSet<&str> = self
            .units
            .values()
            .flat_map(|unit| &unit.imports)
            .map(String::as_str)
            .filter(|name| {
                matches!(*name, "std" | "std.compat") && !self.providers.contains_key(*name)
            })
            .collect();
        if names.is_empty() {
            return Ok(());
        }
        let needs_compat = names.contains("std.compat");
        let manifest = standard_manifest()?;
        let text = fs::read_to_string(&manifest).map_err(|e| {
            format!(
                "cannot read C++ module manifest {}: {e}",
                manifest.display()
            )
        })?;
        let data: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| format!("invalid C++ module manifest {}: {e}", manifest.display()))?;
        let entries = data["modules"]
            .as_array()
            .ok_or("C++ module manifest has no modules list")?;
        let base = manifest.parent().unwrap();
        for name in ["std", "std.compat"]
            .into_iter()
            .filter(|&name| name == "std" || needs_compat)
        {
            if self.providers.contains_key(name) {
                continue;
            }
            let entry = entries
                .iter()
                .find(|entry| {
                    entry["logical-name"].as_str() == Some(name)
                        && entry["is-std-library"].as_bool() == Some(true)
                })
                .ok_or_else(|| {
                    format!(
                        "{} does not provide the '{name}' module",
                        manifest.display()
                    )
                })?;
            let path = base.join(
                entry["source-path"]
                    .as_str()
                    .ok_or("missing standard module source path")?,
            );
            let path = path.canonicalize().map_err(|e| {
                format!(
                    "cannot locate '{name}' module source {}: {e}",
                    path.display()
                )
            })?;
            if Lang::of(&path) != Some(Lang::Cpp) {
                return Err(format!(
                    "unsupported standard module source: {}",
                    path.display()
                ));
            }
            let flags = entry["local-arguments"]["system-include-directories"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|dir| dir.as_str())
                .flat_map(|dir| ["-isystem".to_string(), base.join(dir).display().to_string()])
                .collect();
            let imports = if name == "std.compat" {
                BTreeSet::from(["std".to_string()])
            } else {
                BTreeSet::new()
            };
            self.providers
                .insert(name.to_string(), (path.clone(), None));
            self.units.insert(
                path.clone(),
                Unit {
                    provides: Some(name.to_string()),
                    imports,
                    ..Unit::default()
                },
            );
            self.standard.insert(path, flags);
        }
        Ok(())
    }

    /// Turn named imports into edges in the existing static-library graph.
    pub(crate) fn libraries(
        &self,
        sources: &[PathBuf],
        own: Option<&str>,
        mut on_import: impl FnMut(&str, &Path),
    ) -> Result<BTreeSet<String>, String> {
        let mut libraries = BTreeSet::new();
        for src in sources {
            if let Some(unit) = self.units.get(src) {
                for name in &unit.imports {
                    let (provider, library) = &self.providers[name];
                    match library {
                        Some(name) if Some(name.as_str()) != own => {
                            on_import(name, src);
                            libraries.insert(name.clone());
                        }
                        None if !self.is_standard_source(provider)
                            && !sources.contains(provider) =>
                        {
                            return Err(format!(
                                "{} imports '{name}' from another executable or test ({}); move the module to src/libs/",
                                src.display(),
                                provider.display()
                            ));
                        }
                        _ => {}
                    }
                }
            }
        }
        Ok(libraries)
    }
}

#[derive(Hash, serde::Serialize)]
struct ScanEntry<'a> {
    directory: &'a Path,
    file: &'a Path,
    output: String,
    arguments: Vec<String>,
}

fn scan_named_modules<'a>(
    sources: &mut [(Source<'a>, Unit)],
    opts: &Options,
    system: &easypp_deps::system::Snapshot,
    cache_enabled: bool,
    mut flags: impl FnMut(Source<'a>) -> Vec<String>,
) {
    if !toolchain::clang_cpp() {
        return;
    }
    let Some(scanner) = process::executable_in_path("clang-scan-deps") else {
        return;
    };
    let Ok(directory) = std::env::current_dir() else {
        return;
    };
    let mut entries: Vec<_> = sources
        .iter()
        .enumerate()
        // P1689 can't scan a header-unit import before its PCM exists.
        .filter(|(_, (_, unit))| unit.headers.is_empty())
        .map(|(index, (source, unit))| {
            let output = format!("easypp-scan-{index}.o");
            let src = source.path;
            let mut arguments = flags(*source);
            // The scan runs through a JSON compilation database, so the
            // cache-free driver is recorded only when its path is valid
            // UTF-8. A lossy path would corrupt both the database and the
            // scan, so a non-UTF-8 driver is left as written.
            if let Some(compiler) = arguments
                .first()
                .and_then(|program| process::compiler_in_path(program))
                .and_then(|compiler| compiler.into_os_string().into_string().ok())
            {
                arguments[0] = compiler;
            }
            if unit.provides.is_some()
                || matches!(
                    src.extension().and_then(|s| s.to_str()),
                    Some("cppm" | "ixx" | "ccm" | "cxxm")
                )
            {
                arguments.extend(["-x".into(), "c++".into()]);
            }
            arguments.extend([
                "-c".into(),
                src.display().to_string(),
                "-o".into(),
                output.clone(),
            ]);
            ScanEntry {
                directory: &directory,
                file: src,
                output,
                arguments,
            }
        })
        .collect();
    if entries.is_empty() {
        return;
    }

    // These options can change preprocessing through files the scanner's
    // depfile does not describe, such as a compiler response file.
    let cache_enabled = cache_enabled
        && !entries
            .iter()
            .flat_map(|entry| &entry.arguments)
            .any(|arg| {
                [
                    "@",
                    "--config",
                    "-ivfsoverlay",
                    "-fmodule-map-file",
                    "-include-pch",
                    "-Xclang",
                ]
                .iter()
                .any(|prefix| arg.starts_with(prefix))
            });
    let path = opts.dir().join("module-scan-v1.json");
    let fingerprint = cache_enabled.then(|| scan_fingerprint(&entries, &scanner, system, opts));
    if let Some(rules) = fingerprint.and_then(|key| cache::load_scan(&path, key)) {
        apply_scan_rules(sources, rules);
        return;
    }

    let Ok(temporary) = tempfile::tempdir() else {
        return;
    };
    let db = temporary.path().join("compile_commands.json");
    let depfiles: Vec<_> = if cache_enabled {
        entries
            .iter_mut()
            .map(|entry| {
                let file = temporary.path().join(&entry.output).with_extension("d");
                entry
                    .arguments
                    .extend(["-MD".into(), "-MF".into(), file.display().to_string()]);
                file
            })
            .collect()
    } else {
        Vec::new()
    };
    let Ok(file) = fs::File::create(&db) else {
        return;
    };
    if serde_json::to_writer(file, &entries).is_err() {
        return;
    }
    let count = entries.len();
    let started = SystemTime::now();
    let Ok(output) = Command::new(&scanner)
        .arg("-format=p1689")
        .arg(format!("-compilation-database={}", db.display()))
        .arg("-j")
        .arg(opts.jobs.to_string())
        .output()
    else {
        return;
    };
    let Ok(document) = serde_json::from_slice::<serde_json::Value>(&output.stdout) else {
        return;
    };
    let Some(scanned) = document["rules"].as_array() else {
        return;
    };
    let rules: Vec<_> = scanned
        .iter()
        .filter_map(|rule| {
            let index = Path::new(rule["primary-output"].as_str()?)
                .file_name()?
                .to_str()?
                .strip_prefix("easypp-scan-")?
                .strip_suffix(".o")?
                .parse()
                .ok()?;
            let provides = rule["provides"]
                .as_array()
                .and_then(|entries| entries.first())
                .and_then(|entry| entry["logical-name"].as_str())
                .map(str::to_owned);
            let imports = rule["requires"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|entry| entry["logical-name"].as_str().map(str::to_owned))
                .collect();
            Some(cache::Rule {
                index,
                provides,
                imports,
            })
        })
        .collect();
    // Failed units can be absent, for example when Qt headers have not yet
    // been generated. Apply partial answers for this invocation only.
    apply_scan_rules(sources, rules.iter().cloned());
    if let Some(key) = fingerprint
        && output.status.success()
        && rules.len() == count
        && let Some(files) = scan_inputs(&depfiles, &directory)
    {
        cache::save_scan(&path, key, files, rules, started);
    }
}

fn scan_fingerprint(
    entries: &[ScanEntry<'_>],
    scanner: &Path,
    system: &easypp_deps::system::Snapshot,
    opts: &Options,
) -> u64 {
    let mut key = DefaultHasher::new();
    process::program_identity(scanner).hash(&mut key);
    crate::cache::hash_scan_context(system, &mut key);
    entries.hash(&mut key);
    let project = entries[0].directory;
    let source_tree = project.join("src");
    let generated_tree = project.join(opts.dir()).join("gen");
    for root in [&source_tree, &generated_tree] {
        easypp_core::layout::hash_directory_tree(root, &mut key);
    }
    let include_dirs: BTreeSet<_> = entries
        .iter()
        .flat_map(|entry| crate::cache::include_dirs(&entry.arguments))
        .collect();
    let mut additional_trees = BTreeSet::new();
    for dir in include_dirs
        .into_iter()
        .chain(system.include_dirs.iter().map(PathBuf::as_path))
    {
        process::file_stamp(Some(dir)).hash(&mut key);
        if let Ok(resolved) = project.join(dir).canonicalize()
            && resolved != project
            && resolved.starts_with(project)
            && !resolved.starts_with(&source_tree)
            && !resolved.starts_with(&generated_tree)
        {
            additional_trees.insert(resolved);
        }
    }
    for root in additional_trees {
        easypp_core::layout::hash_directory_tree(&root, &mut key);
    }
    key.finish()
}

fn scan_inputs(depfiles: &[PathBuf], root: &Path) -> Option<BTreeSet<PathBuf>> {
    let mut files = BTreeSet::new();
    for depfile in depfiles {
        let paths = depfile::paths(&fs::read_to_string(depfile).ok()?);
        if paths.is_empty() {
            return None;
        }
        files.extend(paths.into_iter().map(|path| root.join(path)));
    }
    let directories: BTreeSet<_> = files
        .iter()
        .filter_map(|path| path.parent().map(Path::to_path_buf))
        .collect();
    files.extend(directories);
    Some(files)
}

fn apply_scan_rules(
    sources: &mut [(Source<'_>, Unit)],
    rules: impl IntoIterator<Item = cache::Rule>,
) {
    for rule in rules {
        if let Some((_, unit)) = sources.get_mut(rule.index) {
            unit.provides = rule.provides;
            unit.imports = rule.imports;
        }
    }
}

fn standard_manifest() -> Result<PathBuf, String> {
    let query = |arg: &str| -> Option<PathBuf> {
        let output = toolchain::host(Lang::Cpp)
            .command()
            .arg(arg)
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let path = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
        if !path.is_absolute() {
            return None;
        }
        path.canonicalize().ok().filter(|p| p.is_file())
    };
    if let Some(path) = query("-print-library-module-manifest-path") {
        return Ok(path);
    }
    // Older drivers can locate the manifest as a library file but do not
    // expose it through the dedicated driver query.
    let macros = toolchain::host(Lang::Cpp)
        .command()
        .args(["-dM", "-E", "-x", "c++", "-include", "version", "-"])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("cannot query Clang's C++ standard library: {e}"))?;
    let macros = String::from_utf8_lossy(&macros.stdout);
    let fallback = if macros.contains("#define _LIBCPP_VERSION ") {
        "-print-file-name=libc++.modules.json"
    } else {
        "-print-file-name=libstdc++.modules.json"
    };
    query(fallback).ok_or_else(|| "import std requires a Clang-compatible standard library module manifest. Install your C++ standard library's module sources.".into())
}

type Providers = BTreeMap<String, (PathBuf, Option<String>)>;

fn visit(
    path: &Path,
    units: &BTreeMap<PathBuf, Unit>,
    providers: &Providers,
    plans: &mut BTreeMap<PathBuf, Plan>,
    active: &mut BTreeSet<PathBuf>,
) -> Result<(), String> {
    if plans.contains_key(path) {
        return Ok(());
    }
    if !active.insert(path.to_path_buf()) {
        return Err(format!("C++ module import cycle at {}", path.display()));
    }
    let mut plan = Plan::default();
    for name in &units[path].imports {
        let (provider, _) = providers.get(name).ok_or_else(|| {
            format!(
                "{} imports '{name}', but no project source provides that module",
                path.display()
            )
        })?;
        visit(provider, units, providers, plans, active)?;
        let dependency = &plans[provider];
        plan.imports.extend(dependency.imports.iter().cloned());
        plan.imports.insert(name.clone());
    }
    active.remove(path);
    plans.insert(path.to_path_buf(), plan);
    Ok(())
}

fn parse(text: &str) -> Unit {
    // Skip ordinary sources quickly, then mask comments and literals before
    // looking at statements. Like include discovery, this is not a preprocessor.
    if !text.contains("module") && !text.contains("import") {
        return Unit::default();
    }
    let spliced = text.replace("\\\r\n", "").replace("\\\n", "");
    let text = mask_comments_and_literals(&spliced);
    let mut conditions = Conditions::default();
    let mut code = String::new();
    for line in text.lines() {
        if let Some(directive) = line.trim_start().strip_prefix('#') {
            conditions.directive(directive.trim_start());
        } else if conditions.active() {
            code.push_str(line);
            code.push(' ');
        }
    }

    let mut unit = Unit::default();
    let mut primary = None;
    let mut at_preamble = true;
    let mut depth = 0usize;
    for statement in code.split_inclusive([';', '{', '}']) {
        let statement = statement.trim();
        if statement.ends_with('{') {
            depth += 1;
            at_preamble = false;
            continue;
        }
        if statement.ends_with('}') {
            depth = depth.saturating_sub(1);
            continue;
        }
        let Some(statement) = statement.strip_suffix(';') else {
            continue;
        };
        if depth != 0 || statement.trim() == "module" {
            continue;
        }
        let can_declare_module = std::mem::replace(&mut at_preamble, false);
        let (exported, statement) =
            keyword(statement, "export").map_or((false, statement), |s| (true, s));
        if can_declare_module && let Some(name) = keyword(statement, "module").and_then(module_name)
        {
            primary = Some(name.split(':').next().unwrap().to_string());
            if exported || name.contains(':') {
                unit.provides = Some(name);
            } else {
                // A non-partition implementation unit implicitly imports its interface.
                unit.imports.insert(name);
            }
        } else if let Some(operand) = keyword(statement, "import") {
            if let Some((name, quoted)) = operand
                .strip_prefix('<')
                .and_then(|text| text.split_once('>'))
                .map(|(name, _)| (name, false))
                .or_else(|| {
                    operand
                        .strip_prefix('"')
                        .and_then(|text| text.split_once('"'))
                        .map(|(name, _)| (name, true))
                })
            {
                unit.headers.insert(HeaderUnit {
                    name: name.to_owned(),
                    quoted,
                });
                continue;
            }
            let name = if let Some(partition) = operand.strip_prefix(':') {
                primary
                    .as_ref()
                    .zip(module_name(partition))
                    .map(|(m, p)| format!("{m}:{p}"))
            } else {
                module_name(operand)
            };
            unit.imports.extend(name);
        }
    }
    unit
}

fn keyword<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    let rest = text.strip_prefix(word)?;
    (!rest.starts_with(|c: char| c.is_alphanumeric() || c == '_')).then(|| rest.trim_start())
}

fn module_name(text: &str) -> Option<String> {
    let text = text.split_once("[[").map_or(text, |(name, _)| name);
    let mut name = String::new();
    // Dots and colons are separate tokens and may be surrounded by spaces.
    for part in text.split_inclusive(['.', ':']) {
        let delimiter = part.chars().last().filter(|c| matches!(c, '.' | ':'));
        let ident = delimiter
            .map_or(part, |d| &part[..part.len() - d.len_utf8()])
            .trim();
        let mut chars = ident.chars();
        if !chars.next().is_some_and(|c| c.is_alphabetic() || c == '_')
            || !chars.all(|c| c.is_alphanumeric() || c == '_')
        {
            return None;
        }
        name.push_str(ident);
        name.extend(delimiter);
    }
    (!name.is_empty() && !name.ends_with(['.', ':'])).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg_attr(miri, ignore = "spawns external commands")]
    fn independent_header_probes_can_overlap() {
        let dir = tempfile::tempdir().unwrap();
        let modules = Modules::default();
        std::thread::scope(|scope| {
            let start = |own: &str, other: &str| {
                let modules = &modules;
                let own = dir.path().join(own);
                let other = dir.path().join(other);
                scope.spawn(move || {
                    let cmd = vec!["sh".into(), "-c".into(),
                        "touch \"$1\"; for i in $(seq 100); do if [ -f \"$2\" ]; then printf 'header: %s\\n' \"$1\"; exit; fi; sleep .02; done; exit 1".into(),
                        "probe".into(), own.to_string_lossy().into_owned(), other.to_string_lossy().into_owned()];
                    assert_eq!(modules.resolve_header(cmd, "header.h"), Some(own));
                })
            };
            let first = start("first", "second");
            let second = start("second", "first");
            first.join().unwrap();
            second.join().unwrap();
        });
    }
}
