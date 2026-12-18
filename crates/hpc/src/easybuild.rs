//! EasyBuild recipe discovery and provisioning within the project's active stack.

use crate::config::valid_name;
use crate::environment::Environment;
use crate::progress;
use easypp_core::ui;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

pub(super) struct EasyBuild<'a> {
    environment: &'a Environment,
    root: &'a Path,
    prefix: PathBuf,
}

impl<'a> EasyBuild<'a> {
    pub fn new(environment: &'a Environment, root: &'a Path) -> Result<Self, String> {
        let prefix = crate::hpc::easybuild_prefix(environment)
            .ok_or("set EASYBUILD_PREFIX or HOME to an absolute path for EasyBuild")?;
        Ok(Self {
            environment,
            root,
            prefix,
        })
    }

    pub fn module_path(&self) -> PathBuf {
        self.prefix.join("modules/all")
    }

    fn command(&self, dry_run: bool) -> Command {
        let mut command = self.environment.command("eb");
        let modules = self.prefix.join("modules");
        command.current_dir(self.root).arg("--robot");
        for (flag, path) in [
            ("--prefix=", self.prefix.as_path()),
            ("--installpath-modules=", modules.as_path()),
        ] {
            let mut option = OsString::from(flag);
            option.push(path);
            command.arg(option);
        }
        command.arg("--suffix-modules-path=all");
        if let Some(cpus) = crate::slurm::cpu_limit() {
            let maximum = self
                .environment
                .text("EASYBUILD_MAX_PARALLEL")
                .parse::<usize>()
                .unwrap_or(16);
            command.arg(format!("--max-parallel={}", cpus.min(maximum)));
        }
        if dry_run {
            command.arg("--dry-run");
        } else if self
            .environment
            .text("EBVERSIONEASYBUILD")
            .split('.')
            .next()
            .and_then(|v| v.parse::<u32>().ok())
            .is_some_and(|major| major >= 5)
            && self
                .environment
                .get("EASYBUILD_WAIT_ON_LOCK_LIMIT")
                .is_none()
            && self.environment.get("EASYBUILD_WAIT_ON_LOCK").is_none()
        {
            // Different experiments can discover the same missing recipe.
            // Let EasyBuild own its locks, including locks on dependencies.
            command.env("EASYBUILD_WAIT_ON_LOCK_LIMIT", "300");
        }
        command
    }

    /// Returns true only if we ran the installation for the full recipe list.
    pub fn provision(&self, recipes: &[String], missing: &str) -> Result<bool, String> {
        let names = recipes.join(", ");
        ui::status("Planning", &names);
        let plan = progress::output(
            self.command(true).args(recipes),
            &format!("EasyBuild to plan {names}"),
        )
        .map_err(|error| format!("cannot run EasyBuild: {error}"))?;
        let output = String::from_utf8_lossy(&plan.stdout);
        print!("{output}");
        eprint!("{}", String::from_utf8_lossy(&plan.stderr));
        if !plan.status.success() {
            return Err(format!("EasyBuild dry run exited with {}", plan.status));
        }
        // A competing installation can finish between Lmod discovery and
        // this dry run. The caller still reloads and verifies the module.
        if installed(&output).any(|(_, module)| module == missing) {
            return Ok(false);
        }
        if !output
            .lines()
            .filter_map(|line| line.trim().strip_prefix("* [ ] "))
            .filter_map(dry_run_entry)
            .any(|(_, module)| module == missing)
        {
            return Err(format!(
                "EasyBuild plan for {names} does not install missing module {missing}"
            ));
        }
        ui::status("Provisioning", &names);
        self.run(
            self.command(false).args(recipes),
            &format!("EasyBuild to install {names}"),
        )?;
        Ok(true)
    }

    fn run(&self, command: &mut Command, context: &str) -> Result<(), String> {
        let mut child = command
            .spawn()
            .map_err(|error| format!("cannot run EasyBuild: {error}"))?;
        let status = progress::wait(&mut child, progress::INTERVAL, |elapsed| {
            progress::report(context, elapsed);
        })
        .map_err(|error| format!("cannot wait for EasyBuild: {error}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("EasyBuild exited with {status}"))
        }
    }

    pub fn discover(
        &self,
        families: &[&str],
        matches_family: impl Fn(&str) -> bool,
    ) -> Result<Option<Recipe>, String> {
        let families: Vec<_> = families
            .iter()
            .filter(|name| {
                !name.is_empty()
                    && name
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"_.+-".contains(&c))
            })
            .map(|name| regex::escape(name))
            .collect();
        if families.is_empty() {
            return Ok(None);
        }
        let stack: Vec<_> = self
            .environment
            .loaded()
            .filter_map(|module| {
                let (family, version) = module.rsplit_once('/')?;
                let family = family.rsplit('/').next()?;
                Some((module, format!("-{family}-{version}")))
            })
            .collect();
        if stack.is_empty() {
            return Ok(None);
        }
        let query = format!("(^|/)({})-[0-9]", families.join("|"));
        let output = match crate::progress::output(
            self.environment.command("eb").current_dir(self.root).args([
                "--detect-loaded-modules=ignore",
                "--terse",
                "--search",
                &query,
            ]),
            "EasyBuild to search for recipes",
        ) {
            Ok(output) => output,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("cannot search EasyBuild recipes: {error}")),
        };
        if !output.status.success() {
            return Err(format!(
                "EasyBuild recipe search failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }

        let recipes: BTreeSet<_> = String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(|line| {
                let line = line.trim();
                Path::new(line.strip_prefix("* ").unwrap_or(line))
            })
            .filter(|path| path.is_absolute())
            .filter_map(|path| {
                let file = path.file_name()?.to_str()?;
                let stem = file.strip_suffix(".eb")?;
                let (toolchain, package) = stack.iter().find_map(|(module, suffix)| {
                    stem.strip_suffix(suffix).map(|name| (*module, name))
                })?;
                let (family, _) = package.match_indices('-').find_map(|(separator, _)| {
                    let version = &package[separator + 1..];
                    version
                        .as_bytes()
                        .first()
                        .is_some_and(u8::is_ascii_digit)
                        .then(|| (&package[..separator], version))
                })?;
                (valid_name(file) && matches_family(family)).then(|| (path.to_owned(), toolchain))
            })
            .collect();
        if recipes.len() > 1 {
            let choices = recipes
                .iter()
                .filter_map(|(path, _)| path.file_name()?.to_str())
                .collect::<Vec<_>>();
            return Err(format!(
                "Several EasyBuild recipes match the active stack. Pin one in the selected easypp.conf environment: {}",
                choices.join(", ")
            ));
        }
        let Some((path, toolchain)) = recipes.into_iter().next() else {
            return Ok(None);
        };
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        ui::status("Planning", &name);
        let output = crate::progress::output(
            self.command(true).arg(&path),
            &format!("EasyBuild to plan {name}"),
        )
        .map_err(|error| format!("cannot plan EasyBuild provisioning: {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "EasyBuild dry run failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        let plan = String::from_utf8_lossy(&output.stdout);
        if let Some((_, module)) = installed(&plan)
            .find(|(recipe, module)| *recipe == path && valid_name(module) && module.contains('/'))
        {
            return Ok(Some(Recipe {
                path,
                name,
                module: module.to_owned(),
                present: true,
            }));
        }
        let module = planned_module(&plan, &path, toolchain)
            .ok_or_else(|| format!("EasyBuild cannot safely provision {name} automatically. Pin it in the selected easypp.conf environment to review and install its dependencies."))?;
        Ok(Some(Recipe {
            path,
            name,
            module,
            present: false,
        }))
    }

    pub fn install(&self, recipe: &Recipe) -> Result<(), String> {
        if recipe.present {
            return Ok(());
        }
        ui::status("Provisioning", &recipe.name);
        self.run(
            self.command(false).arg(&recipe.path),
            &format!("EasyBuild to install {}", recipe.name),
        )
    }
}

pub(super) struct Recipe {
    present: bool,
    path: PathBuf,
    pub name: String,
    pub module: String,
}

fn planned_module(output: &str, recipe: &Path, toolchain: &str) -> Option<String> {
    // Limit automatic provisioning to a single missing recipe. Installing
    // a second dependency or a toolchain needs an explicit recipe choice.
    let mut missing = output
        .lines()
        .filter_map(|line| line.trim().strip_prefix("* [ ] "));
    let entry = missing.next()?;
    if missing.next().is_some()
        || output.lines().any(|line| {
            let line = line.trim();
            line.starts_with("* [F]") || line.starts_with("* [R]")
        })
    {
        return None;
    }
    if !installed(output).any(|(_, module)| module == toolchain) {
        return None;
    }
    let (path, module) = dry_run_entry(entry)?;
    let same_recipe = path == recipe
        || std::fs::canonicalize(path)
            .ok()
            .zip(std::fs::canonicalize(recipe).ok())
            .is_some_and(|(path, recipe)| path == recipe);
    (same_recipe && valid_name(module) && module.contains('/')).then(|| module.to_owned())
}

fn installed(output: &str) -> impl Iterator<Item = (&Path, &str)> {
    output
        .lines()
        .filter_map(|line| line.trim().strip_prefix("* [x] "))
        .filter_map(dry_run_entry)
}

fn dry_run_entry(line: &str) -> Option<(&Path, &str)> {
    let (path, module) = line.rsplit_once(" (module: ")?;
    Some((Path::new(path), module.strip_suffix(')')?))
}
