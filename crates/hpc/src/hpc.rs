//! Resolve toolchains from the Lmod stack available to the invoking job.
use crate::config::{CONFIG, Config, EasyBuild as Recipes, Lmod, valid_name};
use crate::easybuild::EasyBuild;
use crate::environment::Environment;
use easypp_core::{generated, layout::ExecutableSelection, ui};
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

impl Config {
    fn replay(&self, environment: &mut Environment, provision: bool) -> Result<(), String> {
        if self
            .lmod
            .modules
            .iter()
            .all(|name| environment.loaded().any(|item| item == name))
        {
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
            prepared = prepared.apply(&lmod, [OsStr::new("use"), path.as_os_str()], false)?;
        }
        let mut installed = false;
        let mut active = prepared.clone();
        for name in &self.lmod.modules {
            if active.loaded().any(|item| item == name) {
                continue;
            }
            ui::status("Loading", name);
            active = match active.load(&lmod, name, false) {
                Ok(next) => next,
                Err(error) => {
                    if installed || self.easybuild.recipes.is_empty() {
                        return Err(error);
                    }
                    if !provision {
                        return Err(format!(
                            "{error}\nEasyBuild provisioning is disabled by --no-provision. Install the modules recorded in hpc.conf before retrying."
                        ));
                    }
                    if !active.missing(&lmod, name) {
                        return Err(error);
                    }
                    // Run eb with the original toolchain, before any partial replay.
                    let root = std::env::current_dir().map_err(|error| error.to_string())?;
                    let easybuild = EasyBuild::new(&prepared, &root)?;
                    easybuild.provision(&self.easybuild.recipes, name)?;
                    installed = true;
                    active
                        .apply(
                            &lmod,
                            [OsStr::new("use"), easybuild.module_path().as_os_str()],
                            false,
                        )?
                        .load(&lmod, name, false)?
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
    .replay(&mut environment, false)?;
    environment.reexec()
}

pub fn record(root: &Path) -> Result<(), String> {
    if std::env::var_os("EASYPP_HPC_PROJECT").as_deref() != Some(root.as_os_str()) {
        return Ok(());
    }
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
    let path = root.join(CONFIG);
    let (content, replace) = config.merge_discovery(&path)?;
    match generated::publish(&path, &content, replace) {
        Ok(()) => ui::status("Wrote", CONFIG),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(format!("cannot write {CONFIG}: {error}")),
    }
    Ok(())
}

pub fn resolve(
    root: &Path,
    executables: &ExecutableSelection,
    verbose: bool,
    provision: bool,
) -> Result<(), String> {
    let initial = Environment::current();
    let mut environment = initial.clone();
    if let Some(prefix) = crate::slurm::easybuild_prefix(root)? {
        environment.set("EASYBUILD_PREFIX", prefix);
    }
    if let Some(config) = Config::read(root)? {
        config.replay(&mut environment, provision)?;
    }
    if let Some(lmod) = environment.lmod() {
        let before = environment.clone();
        let recipes;
        (environment, recipes) =
            crate::discovery::resolve(root, &lmod, environment, executables, verbose, provision)?;
        if environment != before {
            let mut modules = Vec::new();
            let mut recorded_recipes = Vec::new();
            if before.get("EASYPP_HPC_PROJECT") == Some(root.as_os_str()) {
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
            environment.set("EASYPP_HPC_MODULES", modules);
        }
    }
    if environment != initial {
        environment.reexec()?;
    }
    Ok(())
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
