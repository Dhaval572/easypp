//! Resolve toolchains from the Lmod stack available to the invoking job.
use crate::config::{Config, Discovery, Lmod, valid_name};
use crate::easybuild::EasyBuild;
use crate::environment::Environment;
use easypp_core::{layout::ExecutableSelection, options::Options, ui};
use easypp_deps::requirements::{self, Requirement};
use std::path::{Path, PathBuf};

impl Config {
    fn replay(
        &self,
        environment: &mut Environment,
        provision_root: Option<&Path>,
    ) -> Result<(), String> {
        let missing: Vec<_> = self
            .lmod
            .modules
            .iter()
            .map(String::as_str)
            .filter(|name| !environment.loaded().any(|item| item == *name))
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        let lmod = environment
            .lmod()
            .ok_or("the HPC module stack requires an initialized Lmod environment")?;
        let mut prepared = environment.clone();
        let prefix = easybuild_prefix(&prepared);
        if let Some(path) = prefix
            .as_ref()
            .map(|prefix| prefix.join("modules/all"))
            .filter(|path| path.is_dir())
        {
            prepared = prepared.use_first(&lmod, &path)?;
        }
        // Avoid one Lmod startup per module on every MPI rank. Retry an
        // incomplete stack from the original environment to identify the
        // failing module before considering any EasyBuild installation.
        if missing.len() > 1 {
            ui::status("Loading", &missing.join(" "));
            if let Ok(next) = prepared.load(&lmod, &missing, false) {
                *environment = next;
                return Ok(());
            }
        }
        let mut ran_install = false;
        let mut active = prepared.clone();
        for name in missing {
            if active.loaded().any(|item| item == name) {
                continue;
            }
            ui::status("Loading", name);
            active = match active.load(&lmod, &[name], false) {
                Ok(next) => next,
                Err(error) => {
                    if ran_install || self.easybuild.recipes.is_empty() {
                        return Err(error);
                    }
                    let Some(root) = provision_root else {
                        return Err(format!(
                            "{error}\nEasyBuild provisioning is disabled by --no-provision. Install the required modules before retrying."
                        ));
                    };
                    if !active.missing(&lmod, name) {
                        return Err(error);
                    }
                    // Run eb with the original toolchain, before any partial replay.
                    let easybuild = EasyBuild::new(&prepared, root)?;
                    ran_install = easybuild.provision(&self.easybuild.recipes, name)?;
                    let available = active.use_first(&lmod, &easybuild.module_path())?;
                    available.load(&lmod, &[name], false)?
                }
            };
        }
        *environment = active;
        Ok(())
    }
}

pub(super) fn easybuild_prefix(environment: &Environment) -> Option<PathBuf> {
    environment
        .get("EASYBUILD_PREFIX")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            environment
                .get("HOME")
                .filter(|path| !path.is_empty())
                .map(|home| {
                    let mut prefix = Path::new(home).join(".local/easybuild");
                    if !environment.text("SLURM_JOB_ID").is_empty() {
                        prefix.push(easypp_core::toolchain::cluster::cpu_directory());
                    }
                    prefix
                })
        })
        .filter(|prefix| prefix.is_absolute())
}

pub(super) fn replay_stack(modules: Vec<String>, path: Option<&str>) -> Result<(), String> {
    if modules.iter().any(|name| !valid_name(name)) {
        return Err("invalid module name in the Slurm launch plan".into());
    }
    let initial = Environment::current();
    if modules
        .iter()
        .all(|name| initial.loaded().any(|item| item == name))
    {
        return Ok(());
    }
    let mut environment = initial.clone();
    if let Some(path) = path {
        environment.set("MODULEPATH", path);
    }
    Config {
        lmod: Lmod { modules },
        ..Config::default()
    }
    .replay(&mut environment, None)?;
    environment.reexec(".")
}

// Discovery restarts easypp to adopt the new module stack. The project
// lock is reacquired after exec, so the selected inputs may have changed.
fn pending(root: &Path, name: Option<&str>) -> Option<Discovery> {
    if std::env::var_os("EASYPP_HPC_PROJECT").as_deref() != Some(root.as_os_str())
        || std::env::var("EASYPP_HPC_ENVIRONMENT").ok().as_deref() != Some(name.unwrap_or("hpc"))
    {
        return None;
    }
    serde_json::from_str(&std::env::var("EASYPP_HPC_DISCOVERY").ok()?).ok()
}

fn check_inputs(
    root: &Path,
    name: Option<&str>,
    config: &Config,
    expected: &str,
) -> Result<(), String> {
    if config.inputs(root, name)? != expected {
        return Err("HPC dependencies changed during module discovery. Retry the command.".into());
    }
    Ok(())
}

pub fn record(root: &Path, environment: Option<&str>) -> Result<(), String> {
    let Some(discovery) = pending(root, environment) else {
        return Ok(());
    };
    check_inputs(
        root,
        environment,
        &Config::read(root, environment)?,
        &discovery.inputs,
    )?;
    if discovery.modules.is_empty()
        || !discovery
            .modules
            .iter()
            .all(|name| valid_name(name) && name.contains('/'))
        || !discovery
            .recipes
            .iter()
            .all(|name| valid_name(name) && !name.contains('/') && name.ends_with(".eb"))
    {
        return Ok(());
    }
    discovery.record(root, environment)
}

pub fn replay(
    root: &Path,
    opts: &Options,
    executables: Option<&ExecutableSelection>,
) -> Result<Vec<Requirement>, String> {
    let initial = Environment::current();
    let mut environment = initial.clone();
    if let Some(prefix) = crate::slurm::easybuild_prefix(root)? {
        environment.set("EASYBUILD_PREFIX", prefix);
    }
    let name = opts.named_environment();
    let mut config = Config::read(root, name)?;
    if let Some(discovery) = pending(root, name) {
        check_inputs(root, name, &config, &discovery.inputs)?;
    }
    let scan = || {
        executables
            .map(|targets| requirements::for_project(root, targets))
            .transpose()
    };
    let mut requirements = None;
    if (environment.lmod().is_some() || name.is_some())
        && let Some(record) = config.discovery(root, name)?
    {
        requirements = scan()?;
        config = record.apply(config, requirements.as_deref())?;
    }
    config.replay(&mut environment, opts.provision.then_some(root))?;
    if environment != initial {
        environment.reexec(".")?;
    }
    // Reuse the scan for discovery. A profile without Lmod or a saved
    // stack never needs to scan the source tree here.
    if requirements.is_none() && environment.lmod().is_some() {
        requirements = scan()?;
    }
    Ok(requirements.unwrap_or_default())
}

/// Search only after the selected package manager has prepared its headers.
pub fn discover(
    root: &Path,
    invoked_from: &Path,
    requirements: &[Requirement],
    opts: &Options,
) -> Result<(), String> {
    let before = Environment::current();
    let Some(lmod) = before.lmod() else {
        return Ok(());
    };
    let (mut environment, found) =
        crate::discovery::resolve(root, &lmod, before.clone(), requirements, opts)?;
    if environment == before {
        return Ok(());
    }
    let name = opts.named_environment();
    let discovery = if let Some(mut previous) = pending(root, name) {
        previous.merge(found);
        previous
    } else {
        found
    };
    environment.set(
        "EASYPP_HPC_DISCOVERY",
        serde_json::to_string(&discovery).unwrap(),
    );
    environment.set("EASYPP_HPC_PROJECT", root);
    environment.set("EASYPP_HPC_ENVIRONMENT", name.unwrap_or("hpc"));
    // Relative command-line paths and run arguments belong to the caller.
    environment.reexec(invoked_from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slurm_scopes_only_the_default_easybuild_prefix() {
        let mut env = Environment::current();
        env.set("SLURM_JOB_ID", "301");
        env.set("HOME", "/home/test");
        env.set("EASYBUILD_PREFIX", "");
        let default = easybuild_prefix(&env).unwrap();
        assert_eq!(
            default.parent().unwrap(),
            Path::new("/home/test/.local/easybuild")
        );
        env.set("SLURM_JOB_ID", "302");
        assert_eq!(easybuild_prefix(&env).unwrap(), default);
        env.set("EASYBUILD_PREFIX", "/shared/software");
        assert_eq!(
            easybuild_prefix(&env).unwrap(),
            Path::new("/shared/software")
        );
    }
}
