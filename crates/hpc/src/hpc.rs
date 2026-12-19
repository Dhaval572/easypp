//! Resolve toolchains from the Lmod stack available to the invoking job.
use crate::config::{Config, EasyBuild as Recipes, Lmod, valid_name};
use crate::easybuild::EasyBuild;
use crate::environment::Environment;
use easypp_core::{layout::ExecutableSelection, options::Options, ui};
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
fn pending_inputs(root: &Path, name: Option<&str>) -> Option<String> {
    if std::env::var_os("EASYPP_HPC_PROJECT").as_deref() != Some(root.as_os_str())
        || std::env::var("EASYPP_HPC_ENVIRONMENT").ok().as_deref() != Some(name.unwrap_or("hpc"))
    {
        return None;
    }
    std::env::var("EASYPP_HPC_INPUTS").ok()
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
    let Some(inputs) = pending_inputs(root, environment) else {
        return Ok(());
    };
    check_inputs(
        root,
        environment,
        &Config::read(root, environment)?,
        &inputs,
    )?;
    let modules = std::env::var("EASYPP_HPC_MODULES").unwrap_or_default();
    if modules.is_empty()
        || !modules
            .split(':')
            .all(|name| valid_name(name) && name.contains('/'))
    {
        return Ok(());
    }
    let recipes: Vec<_> = std::env::var("EASYPP_HPC_RECIPES")
        .unwrap_or_default()
        .split(':')
        .filter(|name| valid_name(name) && !name.contains('/') && name.ends_with(".eb"))
        .map(str::to_owned)
        .collect();
    let config = Config {
        lmod: Lmod {
            modules: modules.split(':').map(str::to_owned).collect(),
        },
        easybuild: Recipes { recipes },
        ..Config::default()
    };
    config.record(root, environment, inputs)
}

pub fn replay(root: &Path, opts: &Options) -> Result<(), String> {
    let initial = Environment::current();
    let mut environment = initial.clone();
    if let Some(prefix) = crate::slurm::easybuild_prefix(root)? {
        environment.set("EASYBUILD_PREFIX", prefix);
    }
    let name = opts.named_environment();
    let mut config = Config::read(root, name)?;
    if let Some(inputs) = pending_inputs(root, name) {
        check_inputs(root, name, &config, &inputs)?;
    }
    if environment.lmod().is_some() || name.is_some() {
        config = config.with_discovery(root, name)?;
    }
    config.replay(&mut environment, opts.provision.then_some(root))?;
    if environment != initial {
        return environment.reexec(".");
    }
    Ok(())
}

/// Search only after the selected package manager has prepared its headers.
pub fn discover(
    root: &Path,
    invoked_from: &Path,
    executables: &ExecutableSelection,
    opts: &Options,
) -> Result<(), String> {
    let before = Environment::current();
    let Some(lmod) = before.lmod() else {
        return Ok(());
    };
    let (mut environment, recipes) =
        crate::discovery::resolve(root, &lmod, before.clone(), executables, opts)?;
    if environment == before {
        return Ok(());
    }
    let name = opts.named_environment();
    let mut modules = Vec::new();
    let mut recorded_recipes = Vec::new();
    if pending_inputs(root, name).is_some() {
        recorded_recipes.extend(
            before
                .text("EASYPP_HPC_RECIPES")
                .split(':')
                .filter(|name| !name.is_empty()),
        );
        modules.extend(
            before
                .text("EASYPP_HPC_MODULES")
                .split(':')
                .filter(|name| !name.is_empty()),
        );
    }
    modules.extend(
        environment
            .loaded()
            .filter(|name| !before.loaded().any(|old| old == *name)),
    );
    recorded_recipes.extend(recipes.iter().map(String::as_str));
    let modules = modules.join(":");
    environment.set("EASYPP_HPC_RECIPES", recorded_recipes.join(":"));
    environment.set("EASYPP_HPC_PROJECT", root);
    environment.set("EASYPP_HPC_ENVIRONMENT", name.unwrap_or("hpc"));
    environment.set("EASYPP_HPC_MODULES", modules);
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
