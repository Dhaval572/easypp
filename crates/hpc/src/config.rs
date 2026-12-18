//! The on-disk HPC configuration and validation shared by Lmod and Slurm.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::{fs, io, path::Path};

pub(super) const CONFIG: &str = "hpc.conf";

#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Config {
    pub lmod: Lmod,
    pub easybuild: EasyBuild,
    #[serde(skip_serializing_if = "Option::is_none")]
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

#[derive(Deserialize, Serialize)]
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
    environment: std::collections::BTreeMap<String, Discovery>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Discovery {
    inputs: String,
    modules: Vec<String>,
    recipes: Vec<String>,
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
    // Changing a module or recipe invalidates earlier discovery. A change to
    // scheduler resources alone should not force a new module search.
    fn inputs(&self) -> String {
        use sha2::{Digest, Sha256};
        let pins = serde_json::to_vec(&(&self.lmod, &self.easybuild)).unwrap();
        format!("{:x}", Sha256::digest(pins))
    }

    pub fn with_discovery(mut self, root: &Path, name: &str) -> Result<Self, String> {
        if let Some(record) = Lockfile::read(root)?.environment.remove(name)
            && record.inputs == self.inputs()
        {
            self.lmod.modules.extend(record.modules);
            self.easybuild.recipes.extend(record.recipes);
            return self.validate().map_err(|e| e.replace(CONFIG, LOCK));
        }
        Ok(self)
    }

    pub fn record(self, root: &Path, environment: Option<&str>) -> Result<(), String> {
        let inputs = Self::read(root, environment)?.unwrap_or_default().inputs();
        let mut lock = Lockfile::read(root)?;
        let record = lock
            .environment
            .entry(environment.unwrap_or("hpc").to_owned())
            .or_default();
        if record.inputs != inputs {
            *record = Discovery {
                inputs,
                ..Discovery::default()
            };
        }
        for (saved, additions) in [
            (&mut record.modules, self.lmod.modules),
            (&mut record.recipes, self.easybuild.recipes),
        ] {
            for entry in additions {
                if !saved.contains(&entry) {
                    saved.push(entry);
                }
            }
        }
        let content = toml::to_string_pretty(&lock).map_err(|e| format!("{LOCK}: {e}"))?;
        easypp_core::generated::write_if_changed(&root.join(LOCK), &content)
            .map_err(|e| format!("cannot write {LOCK}: {e}"))?;
        easypp_core::ui::status("Wrote", LOCK);
        Ok(())
    }

    pub fn read(root: &Path, environment: Option<&str>) -> Result<Option<Self>, String> {
        if let Some(name) = environment {
            if name == "local" {
                return Ok(None);
            }
            let settings = easypp_core::project_config::read(root)?
                .environment
                .remove(name)
                .ok_or_else(|| format!("unknown environment {name:?} in easypp.conf"))?
                .settings;
            let source = format!("easypp.conf: environment.{name}");
            let config: Self = settings.try_into().map_err(|e| format!("{source}: {e}"))?;
            return config
                .validate()
                .map(Some)
                .map_err(|e| e.replace(CONFIG, &source));
        }
        match fs::read_to_string(root.join(CONFIG)) {
            Ok(text) => Self::parse(&text).map(Some),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(format!("cannot read {CONFIG}: {error}")),
        }
    }

    fn parse(text: &str) -> Result<Self, String> {
        let config: Self = toml::from_str(text).map_err(|error| format!("{CONFIG}: {error}"))?;
        config.validate()
    }

    fn validate(self) -> Result<Self, String> {
        let mut config = self;
        for name in &config.lmod.modules {
            if !valid_name(name) || !name.contains('/') {
                return Err(format!("{CONFIG}: invalid Lmod module name {name:?}"));
            }
        }
        for recipe in &config.easybuild.recipes {
            if !valid_name(recipe) || recipe.contains('/') || !recipe.ends_with(".eb") {
                return Err(format!("{CONFIG}: invalid EasyBuild recipe {recipe:?}"));
            }
        }
        if !config.easybuild.recipes.is_empty() && config.lmod.modules.is_empty() {
            return Err(format!(
                "{CONFIG} needs the modules produced by its recipes in [lmod]"
            ));
        }
        if let Some(profile) = &config.slurm {
            profile.validate()?;
        }
        for entries in [&mut config.lmod.modules, &mut config.easybuild.recipes] {
            let mut seen = HashSet::new();
            entries.retain(|entry| seen.insert(entry.clone()));
        }
        Ok(config)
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
                return Err(format!("{CONFIG}: [slurm] {name} must be positive"));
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
                return Err(format!("{CONFIG}: invalid [slurm] {name}"));
            }
        }
        let required = self
            .tasks_per_node
            .checked_mul(self.gpus_per_task)
            .ok_or_else(|| format!("{CONFIG}: [slurm] exceeds the per-node GPU count limit"))?;
        if self.gpus_per_node != 0 && required > self.gpus_per_node {
            return Err(format!(
                "{CONFIG}: [slurm] gpus_per_node cannot supply {required} GPUs per node requested via gpus_per_task"
            ));
        }
        self.tasks().map(|_| ())
    }

    pub(super) fn tasks(&self) -> Result<u32, String> {
        self.nodes.checked_mul(self.tasks_per_node).ok_or_else(|| {
            format!("{CONFIG}: [slurm] nodes times tasks_per_node exceeds the task count limit")
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toml_round_trip_preserves_module_order_and_profile_defaults() {
        let config = Config::parse(
            r#"
[lmod]
modules = ["compiler/GCC/13", "mpi/OpenMPI/4", "compiler/GCC/13"]
[easybuild]
recipes = ["OpenMPI-4.eb"]
[slurm]
nodes = 2
tasks_per_node = 3
time = "00:05:00"
"#,
        )
        .unwrap();
        let config = Config::parse(&toml::to_string(&config).unwrap()).unwrap();
        assert_eq!(config.lmod.modules, ["compiler/GCC/13", "mpi/OpenMPI/4"]);
        assert_eq!(config.easybuild.recipes, ["OpenMPI-4.eb"]);
        let slurm = config.slurm.unwrap();
        assert_eq!(slurm.tasks().unwrap(), 6);
        assert_eq!(slurm.cpus_per_task, 1);
        assert_eq!(slurm.time.as_deref(), Some("00:05:00"));
    }

    #[test]
    fn discovery_is_scoped_and_invalidated_by_changed_pins() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join("easypp.conf");
        let project = "[environment.hpc.lmod]\nmodules = ['cc/1']\n[environment.lab]\n";
        fs::write(&path, project).unwrap();
        for (name, module) in [("hpc", "mpi/1"), ("lab", "mpi/2")] {
            let discovery = Config::parse(&format!("[lmod]\nmodules=['{module}']")).unwrap();
            discovery.record(root, Some(name)).unwrap();
        }
        let modules = |name| {
            Config::read(root, Some(name))
                .unwrap()
                .unwrap()
                .with_discovery(root, name)
                .unwrap()
                .lmod
                .modules
        };
        assert_eq!(modules("hpc"), ["cc/1", "mpi/1"]);
        assert_eq!(modules("lab"), ["mpi/2"]);
        assert_eq!(fs::read_to_string(&path).unwrap(), project);
        fs::write(&path, project.replace("cc/1", "cc/2")).unwrap();
        assert_eq!(modules("hpc"), ["cc/2"]);
        assert_eq!(modules("lab"), ["mpi/2"]);
    }

    #[test]
    fn rejects_invalid_entries() {
        for (input, message) in [
            ("[lmod]\nmpi/OpenMPI/4", "TOML parse error"),
            (
                "[lmod]\nmodules = [\"../unsafe\"]",
                "invalid Lmod module name",
            ),
            (
                "[easybuild]\nrecipes = [\"path/OpenMPI.eb\"]",
                "invalid EasyBuild recipe",
            ),
            (
                "[easybuild]\nrecipes = [\"OpenMPI.eb\"]",
                "needs the modules",
            ),
            (
                "[slurm]\ntasks_per_node = 2\ngpus_per_node = 1\ngpus_per_task = 1",
                "gpus_per_node cannot supply",
            ),
            (
                "[slurm]\ntasks_per_node = 4294967295\ngpus_per_task = 2",
                "GPU count limit",
            ),
            ("[slurm]\nnodes = 0", "nodes must be positive"),
            ("[slurm]\ntasks_per_node = -1", "invalid value"),
            ("[slurm]\nunknown = 2", "unknown field"),
            ("[slurm]\ntime = [\"00:05:00\"]", "invalid type"),
            (
                "[slurm]\nnodes = 4294967295\ntasks_per_node = 2",
                "exceeds the task count limit",
            ),
        ] {
            let error = Config::parse(input).err().unwrap();
            assert!(error.contains(message), "{error}");
        }
    }
}
