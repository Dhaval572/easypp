//! The on-disk HPC configuration and validation shared by Lmod and Slurm.

use easypp_deps::requirements::Requirement;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::{io, path::Path};

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Config {
    pub lmod: Lmod,
    pub easybuild: EasyBuild,
    pub slurm: Option<Profile>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Lmod {
    pub modules: Vec<String>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct EasyBuild {
    pub recipes: Vec<String>,
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Profile {
    pub(super) nodes: u32,
    pub(super) tasks_per_node: u32,
    pub(super) cpus_per_task: u32,
    pub(super) gpus_per_node: u32,
    pub(super) gpus_per_task: u32,
    pub(super) account: Option<String>,
    pub(super) memory: Option<String>,
    pub(super) mpi: Option<String>,
    pub(super) cpu_bind: Option<String>,
    pub(super) gpu_bind: Option<String>,
    pub(super) partition: Option<String>,
    pub(super) qos: Option<String>,
    pub(super) constraint: Option<String>,
    pub(super) time: Option<String>,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            nodes: 1,
            tasks_per_node: 1,
            cpus_per_task: 1,
            gpus_per_node: 0,
            gpus_per_task: 0,
            account: None,
            memory: None,
            mpi: None,
            cpu_bind: None,
            gpu_bind: None,
            partition: None,
            qos: None,
            constraint: None,
            time: None,
        }
    }
}

pub(super) fn valid_name(name: &str) -> bool {
    name.split('/').all(|part| {
        part.as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
            && part
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._+-".contains(&c))
    })
}

const LOCK: &str = "easypp.lock";

#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct Lockfile {
    environment: BTreeMap<String, Discovery>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Discovery {
    pub inputs: String,
    pub modules: Vec<String>,
    pub recipes: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub supplies: BTreeMap<String, BTreeSet<String>>,
}

impl Lockfile {
    fn read(root: &Path) -> Result<Self, String> {
        match easypp_core::generated::read_text(&root.join(LOCK)) {
            Ok(text) => toml::from_str(&text).map_err(|e| format!("{LOCK}: {e}")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(format!("cannot read {LOCK}: {error}")),
        }
    }
}

impl Config {
    // Scheduler resources do not affect which packages supply headers.
    pub(super) fn inputs(&self, root: &Path, environment: Option<&str>) -> Result<String, String> {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        hash.update(serde_json::to_vec(&(&self.lmod, &self.easybuild)).unwrap());
        if let Some((file, contents)) = easypp_deps::dependency::native_manifest(root, environment)?
        {
            hash.update(file);
            hash.update(contents);
        }
        Ok(format!("{:x}", hash.finalize()))
    }

    pub fn discovery(
        &self,
        root: &Path,
        environment: Option<&str>,
    ) -> Result<Option<Discovery>, String> {
        if let Some(record) = Lockfile::read(root)?
            .environment
            .remove(environment.unwrap_or("hpc"))
            && record.inputs == self.inputs(root, environment)?
        {
            return Ok(Some(record));
        }
        Ok(None)
    }
}

impl Discovery {
    pub fn apply(
        mut self,
        mut config: Config,
        requirements: Option<&[Requirement]>,
    ) -> Result<Config, String> {
        // Older records lack probe data, so keep their original stack.
        if let Some(requirements) = requirements
            && !self.supplies.is_empty()
        {
            let needed: BTreeSet<_> = requirements.iter().map(Requirement::label).collect();
            let relevant = |name: &String| {
                self.supplies
                    .get(name)
                    .is_none_or(|labels| !labels.is_disjoint(&needed))
            };
            self.modules.retain(relevant);
            self.recipes.retain(relevant);
        }
        config.lmod.modules.extend(self.modules);
        config.easybuild.recipes.extend(self.recipes);
        config.validate().map_err(|e| format!("{LOCK}: {e}"))
    }

    pub fn merge(&mut self, other: Self) {
        for (saved, additions) in [
            (&mut self.modules, other.modules),
            (&mut self.recipes, other.recipes),
        ] {
            for entry in additions {
                if !saved.contains(&entry) {
                    saved.push(entry);
                }
            }
        }
        for (name, labels) in other.supplies {
            self.supplies.entry(name).or_default().extend(labels);
        }
    }

    pub fn record(self, root: &Path, environment: Option<&str>) -> Result<(), String> {
        let mut lock = Lockfile::read(root)?;
        let record = lock
            .environment
            .entry(environment.unwrap_or("hpc").to_owned())
            .or_default();
        if record.inputs == self.inputs {
            record.merge(self);
        } else {
            *record = self;
        }
        let content = toml::to_string_pretty(&lock).map_err(|e| format!("{LOCK}: {e}"))?;
        easypp_core::generated::write_if_changed(&root.join(LOCK), &content)
            .map_err(|e| format!("cannot write {LOCK}: {e}"))?;
        easypp_core::ui::status("Wrote", LOCK);
        Ok(())
    }
}

impl Config {
    pub fn read(root: &Path, environment: Option<&str>) -> Result<Self, String> {
        let Some(name) = environment.filter(|name| *name != "local") else {
            return Ok(Self::default());
        };
        let settings = easypp_core::project_config::read(root)?
            .environment
            .remove(name)
            .ok_or_else(|| format!("unknown environment {name:?} in easypp.conf"))?
            .settings;
        let source = format!("easypp.conf: environment.{name}");
        let config: Self = settings.try_into().map_err(|e| format!("{source}: {e}"))?;
        config.validate().map_err(|e| format!("{source}: {e}"))
    }

    fn validate(mut self) -> Result<Self, String> {
        for name in &self.lmod.modules {
            if !valid_name(name) || !name.contains('/') {
                return Err(format!("invalid Lmod module name {name:?}"));
            }
        }
        for recipe in &self.easybuild.recipes {
            if !valid_name(recipe) || recipe.contains('/') || !recipe.ends_with(".eb") {
                return Err(format!("invalid EasyBuild recipe {recipe:?}"));
            }
        }
        if !self.easybuild.recipes.is_empty() && self.lmod.modules.is_empty() {
            return Err("list the modules produced by EasyBuild recipes in lmod.modules".into());
        }
        if let Some(profile) = &self.slurm {
            profile.validate()?;
        }
        for entries in [&mut self.lmod.modules, &mut self.easybuild.recipes] {
            let mut seen = HashSet::new();
            entries.retain(|entry| seen.insert(entry.clone()));
        }
        Ok(self)
    }
}

impl Profile {
    fn validate(&self) -> Result<(), String> {
        for (name, value) in [
            ("nodes", self.nodes),
            ("tasks_per_node", self.tasks_per_node),
            ("cpus_per_task", self.cpus_per_task),
        ] {
            if value == 0 {
                return Err(format!("slurm.{name} must be positive"));
            }
        }
        for (name, value) in [
            ("account", &self.account),
            ("memory", &self.memory),
            ("mpi", &self.mpi),
            ("cpu_bind", &self.cpu_bind),
            ("gpu_bind", &self.gpu_bind),
            ("partition", &self.partition),
            ("qos", &self.qos),
            ("constraint", &self.constraint),
            ("time", &self.time),
        ] {
            if value
                .as_ref()
                .is_some_and(|value| value.trim().is_empty() || value.contains(['\0', '\n', '\r']))
            {
                return Err(format!("invalid slurm.{name}"));
            }
        }
        let required = self
            .tasks_per_node
            .checked_mul(self.gpus_per_task)
            .ok_or_else(|| "slurm.tasks_per_node times slurm.gpus_per_task exceeds the per-node GPU count limit".to_owned())?;
        if self.gpus_per_node != 0 && required > self.gpus_per_node {
            return Err(format!(
                "slurm.gpus_per_node cannot supply {required} GPUs per node requested via gpus_per_task"
            ));
        }
        self.tasks().map(|_| ())
    }

    pub(super) fn tasks(&self) -> Result<u32, String> {
        self.nodes.checked_mul(self.tasks_per_node).ok_or_else(|| {
            "slurm.nodes times slurm.tasks_per_node exceeds the task count limit".to_owned()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::fs;

    #[test]
    fn discovery_follows_the_selected_native_packages() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join("easypp.conf");
        let inputs = || {
            Config::read(root, Some("lab"))
                .unwrap()
                .inputs(root, Some("lab"))
                .unwrap()
        };
        let profile = "[environment.lab.slurm]\nnodes = 2\n";
        fs::write(&path, profile).unwrap();
        let original = inputs();
        fs::write(&path, profile.replace('2', "4")).unwrap();
        assert_eq!(inputs(), original);

        fs::write(root.join("spack.yaml"), "spack: {specs: [fmt]}").unwrap();
        let inherited = inputs();
        assert_ne!(inherited, original);
        fs::write(root.join("spack.yaml"), "spack: {specs: [zlib]}").unwrap();
        assert_ne!(inputs(), inherited);

        fs::write(&path, "[environment.lab.packages]\nvcpkg = ['fmt']\n").unwrap();
        let overridden = inputs();
        fs::remove_file(root.join("spack.yaml")).unwrap();
        assert_eq!(inputs(), overridden);
        let library = root.join("src/libs/math");
        fs::create_dir_all(&library).unwrap();
        fs::write(
            library.join("easypp.conf"),
            "[environment.lab.packages]\nvcpkg = ['zlib']\n",
        )
        .unwrap();
        assert_ne!(inputs(), overridden);
    }

    #[test]
    fn discovery_is_scoped_and_invalidated_by_changed_pins() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join("easypp.conf");
        let project = "[environment.hpc.lmod]\nmodules = ['cc/1']\n[environment.lab]\n";
        fs::write(&path, project).unwrap();
        for (name, module) in [("hpc", "mpi/1"), ("lab", "mpi/2")] {
            let inputs = Config::read(root, Some(name))
                .unwrap()
                .inputs(root, Some(name))
                .unwrap();
            Discovery {
                inputs,
                modules: vec![module.to_owned()],
                ..Discovery::default()
            }
            .record(root, Some(name))
            .unwrap();
        }
        let modules = |name| {
            let mut config = Config::read(root, Some(name)).unwrap();
            if let Some(record) = config.discovery(root, Some(name)).unwrap() {
                config = record.apply(config, None).unwrap();
            }
            config.lmod.modules
        };
        assert_eq!(modules("hpc"), ["cc/1", "mpi/1"]);
        assert_eq!(modules("lab"), ["mpi/2"]);
        assert_eq!(fs::read_to_string(&path).unwrap(), project);
        fs::write(&path, project.replace("cc/1", "cc/2")).unwrap();
        assert_eq!(modules("hpc"), ["cc/2"]);
        assert_eq!(modules("lab"), ["mpi/2"]);
    }
}
