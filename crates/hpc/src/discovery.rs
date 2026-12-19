//! Find Lmod modules that can supply unresolved headers and tools.

use crate::config::{Config, Discovery, valid_name};
use crate::easybuild::EasyBuild;
use crate::environment::Environment;
use crate::progress;
use easypp_core::{options::Options, ui};
use easypp_deps::requirements::{Probe, Requirement};
use easypp_deps::system::System;
use std::collections::BTreeSet;
use std::env;
use std::ffi::OsStr;
use std::io::{Read, Seek};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

pub fn probe_headers<'a>(
    headers: &'a [String],
    link: bool,
    diagnose: Option<&str>,
    cache: bool,
) -> Result<Vec<&'a str>, String> {
    // Share discovery with the following native build. Speculative module
    // candidates still get fresh detection and a real compile/link check.
    let system = if cache && !link {
        System::detect_cached_host()
    } else {
        System::detect(None)
    };
    let scratch = link
        .then(tempfile::tempdir)
        .transpose()
        .map_err(|error| format!("cannot create HPC probe directory: {error}"))?;
    Ok(headers
        .iter()
        .map(String::as_str)
        .filter(|header| {
            let explain = diagnose == Some(*header);
            if !system.has_header(header) {
                if explain {
                    eprintln!("no usable installed header or package for <{header}>");
                }
                return false;
            }
            match scratch
                .as_ref()
                .map(|dir| system.links_header(header, dir.path(), explain))
            {
                None | Some(Ok(())) => true,
                Some(Err(errors)) => {
                    if explain {
                        for error in errors {
                            eprintln!("{error}");
                        }
                    }
                    false
                }
            }
        })
        .collect())
}

pub(super) fn resolve(
    root: &Path,
    lmod: &OsStr,
    environment: Environment,
    requirements: &[Requirement],
    opts: &Options,
) -> Result<(Environment, Discovery), String> {
    let (verbose, provision) = (opts.verbose, opts.provision);
    let pmix = crate::slurm::uses_pmix();
    let program = env::current_exe().map_err(|error| format!("cannot locate easypp: {error}"))?;
    let probe =
        |environment: &Environment, pending: &BTreeSet<usize>, candidate: Option<(usize, &str)>| {
            let header = |index: usize| match &requirements[index].probe {
                Probe::Header(header) => Some(header),
                Probe::Executable(_) => None,
            };
            let diagnose = candidate
                .filter(|_| verbose)
                .and_then(|(index, _)| header(index));
            let headers: Vec<_> = pending.iter().copied().filter_map(header).collect();
            let mut details = String::new();
            let available: BTreeSet<String> = if headers.is_empty() {
                BTreeSet::new()
            } else {
                let mut command = environment.command(&program);
                command.current_dir(root).arg(crate::PROBE);
                if easypp_deps::dependency::kind() != easypp_deps::dependency::Kind::None {
                    command.arg("--managed");
                    if let Some(name) = &opts.environment {
                        command.arg("--environment").arg(name);
                    }
                    if opts.release {
                        command.arg("--release");
                    }
                }
                if candidate.is_some() {
                    command.arg("--link");
                } else if !opts.cache {
                    command.arg("--no-cache");
                }
                if let Some(header) = diagnose {
                    command.arg(format!("--diagnose={header}"));
                }
                let context = match candidate {
                    Some((_, module)) => format!("a compiler and linker probe using {module}"),
                    None => "a header probe in the current environment".to_owned(),
                };
                let output = progress::output(command.arg("--").args(headers), &context)
                    .map_err(|error| format!("cannot probe HPC headers: {error}"))?;
                if !output.status.success() {
                    return Err(format!(
                        "cannot probe HPC headers: {}",
                        String::from_utf8_lossy(&output.stderr).trim()
                    ));
                }
                if diagnose.is_some() {
                    details = String::from_utf8_lossy(&output.stderr)
                        .trim_end()
                        .to_owned();
                }
                serde_json::from_slice(&output.stdout)
                    .map_err(|error| format!("cannot read HPC header probe: {error}"))?
            };
            let mut found = BTreeSet::new();
            for &index in pending {
                let usable = match &requirements[index].probe {
                    Probe::Header(header) => available.contains(header),
                    Probe::Executable(tool) => {
                        let module = candidate
                            .filter(|(target, _)| *target == index)
                            .map(|(_, module)| module);
                        let explain = verbose && module.is_some();
                        let mut command = environment.command(tool);
                        command.current_dir(root).arg("--version");
                        let context = format!(
                            "{tool} --version in {}",
                            module.unwrap_or("the current environment")
                        );
                        let report = |elapsed| progress::report(&context, elapsed);
                        match probe_executable(&mut command, explain, progress::INTERVAL, report) {
                            Ok(()) => true,
                            Err(error) => {
                                if explain {
                                    details = format!("{tool} --version: {error}");
                                }
                                false
                            }
                        }
                    }
                };
                if usable {
                    found.insert(index);
                }
            }
            Ok::<_, String>((found, details))
        };
    let mut missing: BTreeSet<_> = (0..requirements.len()).collect();
    let (available, _) = probe(&environment, &missing, None)?;
    missing.retain(|index| !available.contains(index));
    if missing.is_empty() {
        return Ok((environment, Discovery::default()));
    }

    // Only fingerprint a stack when a missing dependency needs a search.
    let name = opts.named_environment();
    let mut discovery = Discovery {
        inputs: Config::read(root, name)?.inputs(root, name)?,
        ..Discovery::default()
    };
    let mut active = environment.clone();
    if let Some(path) = crate::hpc::easybuild_prefix(&active)
        .map(|prefix| prefix.join("modules/all"))
        .filter(|path| path.is_dir())
    {
        active = active.use_first(lmod, &path)?;
    }
    let trace = |message: std::fmt::Arguments<'_>| {
        if verbose {
            eprintln!("HPC: {message}");
        }
    };
    let mut adopted = false;
    let mut modules = catalog(&active, lmod)?;
    while !missing.is_empty() {
        let mut ambiguity = None;
        let mut selected = None;
        let mut unavailable = None;
        let mut absent = Vec::new();
        for &index in &missing {
            let requirement = &requirements[index];
            let label = requirement.label();
            let mut visible = modules
                .iter()
                .filter(|module| matches_requirement(module, requirement))
                .peekable();
            if visible.peek().is_none() {
                trace(format_args!("{label} has no matching visible Lmod modules"));
                absent.push(index);
            }
            let mut candidates = Vec::new();
            for module in visible {
                let reject =
                    |why: &str| trace(format_args!("rejecting {module} for {label}: {why}"));
                let proposed = match active.load(lmod, &[module], true) {
                    Ok(env) => env,
                    Err(reason) => {
                        reject(&reason);
                        continue;
                    }
                };
                if pmix
                    && module_family(module).eq_ignore_ascii_case("MPICH")
                    && !mpich_supports_pmix(&proposed)
                {
                    reject("mpichversion did not confirm PMIx support");
                    continue;
                }
                let (found, details) = probe(&proposed, &missing, Some((index, module)))?;
                let probe_kind = match requirement.probe {
                    Probe::Header(_) => "compile and link probe",
                    Probe::Executable(_) => "executable version probe",
                };
                if found.contains(&index) {
                    trace(format_args!(
                        "{module} supplies {label}: {probe_kind} passed"
                    ));
                    candidates.push((module, proposed, found));
                } else {
                    reject(&format!("{probe_kind} failed"));
                    trace_details(&details);
                }
            }
            if candidates.len() == 1 {
                selected = candidates
                    .pop()
                    .map(|(module, proposed, found)| (module.clone(), proposed, found));
                break;
            }
            if candidates.len() > 1 {
                let names: Vec<_> = candidates
                    .iter()
                    .map(|(name, _, _)| name.as_str())
                    .collect();
                let advice = if matches!(requirement.probe, Probe::Header(_))
                    && let Some(loaded) = active.loaded().find(|name| names.contains(name))
                {
                    format!(
                        "{loaded} is already loaded, but the header probe only succeeded after reloading it. Check whether .env or --env overrides PKG_CONFIG_PATH or CPATH."
                    )
                } else {
                    "Load one module or list it in the selected easypp.conf environment.".into()
                };
                ambiguity = Some(format!(
                    "Several Lmod modules supply {label}: {}. {advice}",
                    names.join(", ")
                ));
            } else if !requirement.families.is_empty() {
                unavailable = Some(format!(
                    "No visible Lmod module supplies {label} for the current stack. Try module spider {}.",
                    requirement.families.join(" or module spider ")
                ));
            }
        }
        let mut installed_recipe = None;
        let (module, proposed, found) = if let Some(selected) = selected {
            selected
        } else {
            if let Some(message) = ambiguity {
                return Err(message);
            }
            if !provision && !absent.is_empty() {
                trace(format_args!(
                    "EasyBuild provisioning is disabled by --no-provision"
                ));
            }
            let mut installed = None;
            if provision && let Ok(easybuild) = EasyBuild::new(&active, root) {
                for index in absent {
                    let requirement = &requirements[index];
                    let label = requirement.label();
                    trace(format_args!("searching EasyBuild recipes for {label}"));
                    let families = search_families(requirement);
                    let Some(recipe) = easybuild.discover(&families, |family| {
                        // Without an installed mpichversion, the recipe name
                        // alone cannot establish PMIx support.
                        !(pmix && family.eq_ignore_ascii_case("MPICH"))
                            && matches_family(family, requirement)
                    })?
                    else {
                        trace(format_args!("no matching EasyBuild recipe for {label}"));
                        continue;
                    };
                    easybuild.install(&recipe)?;
                    let proposed = active
                        .clone()
                        .use_first(lmod, &easybuild.module_path())?
                        .load(lmod, &[&recipe.module], false)?;
                    let (found, details) =
                        probe(&proposed, &missing, Some((index, &recipe.module)))?;
                    if !found.contains(&index) {
                        trace_details(&details);
                        return Err(format!(
                            "{} installed successfully but does not supply {label}",
                            recipe.module
                        ));
                    }
                    trace(format_args!(
                        "EasyBuild recipe {} supplies {label}",
                        recipe.name
                    ));
                    installed = Some((recipe.module, proposed, found));
                    installed_recipe = Some(recipe.name);
                    break;
                }
            }
            let Some(installed) = installed else {
                if let Some(message) = unavailable {
                    return Err(if provision {
                        message
                    } else {
                        format!("{message}\nEasyBuild provisioning is disabled by --no-provision.")
                    });
                }
                break;
            };
            installed
        };
        ui::status("Loading", &module);
        // An Lmod load may bring in several prerequisites and resolve more
        // than one missing header. Replay the whole group for any of them.
        let labels: BTreeSet<_> = found.iter().map(|&i| requirements[i].label()).collect();
        for name in proposed
            .loaded()
            .filter(|name| !active.loaded().any(|old| old == *name))
        {
            discovery.modules.push(name.to_owned());
            discovery.supplies.insert(name.to_owned(), labels.clone());
        }
        if let Some(recipe) = installed_recipe {
            discovery.supplies.insert(recipe.clone(), labels);
            discovery.recipes.push(recipe);
        }
        let paths_changed = active.get("MODULEPATH") != proposed.get("MODULEPATH");
        active = proposed;
        adopted = true;
        missing.retain(|header| !found.contains(header));
        modules.insert(module);
        if paths_changed && !missing.is_empty() {
            modules = catalog(&active, lmod)?;
        }
    }
    Ok((if adopted { active } else { environment }, discovery))
}

fn trace_details(details: &str) {
    for line in details.lines() {
        eprintln!("  {line}");
    }
}

fn probe_executable(
    command: &mut Command,
    explain: bool,
    progress_interval: Duration,
    progress: impl FnMut(Duration),
) -> Result<(), String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut capture = explain.then(tempfile::tempfile).and_then(Result::ok);
    if let Some(file) = &capture
        && let (Ok(stdout), Ok(stderr)) = (file.try_clone(), file.try_clone())
    {
        command.stdout(stdout).stderr(stderr);
    }

    let mut child = command.spawn().map_err(|error| error.to_string())?;
    let status = progress::wait(&mut child, progress_interval, progress)
        .map_err(|error| format!("cannot wait for version command: {error}"))?;
    if status.success() {
        return Ok(());
    }
    let mut bytes = Vec::new();
    if let Some(file) = &mut capture
        && file.rewind().is_ok()
    {
        let _ = file.take(4096).read_to_end(&mut bytes);
    }
    let output = String::from_utf8_lossy(&bytes);
    let output = output.trim();
    if output.is_empty() {
        Err(status.to_string())
    } else {
        Err(format!("{status}\n{output}"))
    }
}

fn catalog(environment: &Environment, lmod: &OsStr) -> Result<BTreeSet<String>, String> {
    let output = progress::output(
        environment.command(lmod).args(["bash", "-t", "avail"]),
        "Lmod to list available modules",
    )
    .map_err(|error| format!("cannot list Lmod modules: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "cannot list Lmod modules: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stderr)
        .lines()
        .map(str::trim)
        .filter(|name| valid_name(name) && name.contains('/'))
        .map(str::to_owned)
        .collect())
}

fn mpich_supports_pmix(environment: &Environment) -> bool {
    let mut command = environment.command("mpichversion");
    progress::output(&mut command, "mpichversion to check PMIx support").is_ok_and(|output| {
        output.status.success()
            && String::from_utf8_lossy(&output.stdout)
                .split_whitespace()
                .filter_map(|arg| arg.trim_matches(['\'', '"']).strip_prefix("--with-pmi="))
                .any(|list| list.split(',').any(|interface| interface == "pmix"))
    })
}

fn module_family(module: &str) -> &str {
    module.rsplit('/').nth(1).unwrap_or_default()
}

fn matches_requirement(module: &str, requirement: &Requirement) -> bool {
    matches_family(module_family(module), requirement)
}

fn search_families(requirement: &Requirement) -> Vec<&str> {
    if !requirement.families.is_empty() {
        return requirement.families.to_vec();
    }
    let Probe::Header(header) = &requirement.probe else {
        return Vec::new();
    };
    let path = Path::new(header);
    let parts = path
        .components()
        .next()
        .and_then(|component| component.as_os_str().to_str())
        .filter(|_| header.contains('/'))
        .into_iter()
        .chain(path.file_stem().and_then(OsStr::to_str));
    let mut names = BTreeSet::new();
    for name in parts {
        names.insert(name);
        let stem = name.trim_end_matches(|c: char| c.is_ascii_digit());
        if stem.len() >= 3 {
            names.insert(stem);
        }
    }
    names.into_iter().collect()
}

fn matches_family(family: &str, requirement: &Requirement) -> bool {
    if !requirement.families.is_empty() {
        return requirement
            .families
            .iter()
            .any(|name| family.eq_ignore_ascii_case(name));
    }
    let normalize = |name: &str| {
        name.bytes()
            .filter(u8::is_ascii_alphanumeric)
            .map(|byte| byte.to_ascii_lowercase() as char)
            .collect::<String>()
    };
    let family = normalize(family);
    search_families(requirement)
        .into_iter()
        .any(|name| normalize(name) == family)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg_attr(miri, ignore = "spawns external commands")]
    fn reports_progress_and_accepts_a_slow_tool_probe() {
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 0.5"]);
        let interval = Duration::from_millis(75);
        let mut updates = Vec::new();
        probe_executable(&mut command, true, interval, |elapsed| {
            updates.push(elapsed)
        })
        .unwrap();
        assert!(
            updates.first().is_some_and(|elapsed| *elapsed >= interval),
            "{updates:?}"
        );
    }
}
