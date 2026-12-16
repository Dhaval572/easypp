//! Inputs shared by build reports, system discovery and compiler caches.
//! Inspect installed files once per process, without invoking Lmod or eb.
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::LazyLock;
use std::{env, fs, io};

#[derive(Serialize)]
pub struct Cluster {
    cluster: Option<String>,
    cpu: &'static BTreeMap<String, String>,
    modulefiles: BTreeMap<String, Option<String>>,
    easyconfigs: BTreeMap<String, Option<String>>,
    easybuild_version: Option<String>,
}

fn digest(path: &Path) -> Option<String> {
    if !path.is_file() {
        return None;
    }
    let mut sha = Sha256::new();
    io::copy(&mut fs::File::open(path).ok()?, &mut sha).ok()?;
    Some(format!("{:x}", sha.finalize()))
}

fn cpu_fields(info: &str) -> BTreeMap<String, String> {
    info.lines()
        .take_while(|line| !line.is_empty())
        .filter_map(|line| line.split_once(':'))
        .filter_map(|(key, value)| {
            let key = key.trim();
            matches!(
                key,
                "vendor_id"
                    | "cpu family"
                    | "model"
                    | "model name"
                    | "flags"
                    | "CPU implementer"
                    | "CPU part"
                    | "Features"
                    | "isa"
                    | "uarch"
            )
            .then(|| (key.to_owned(), value.trim().to_owned()))
        })
        .collect()
}

static CPU: LazyLock<BTreeMap<String, String>> =
    LazyLock::new(|| cpu_fields(&fs::read_to_string("/proc/cpuinfo").unwrap_or_default()));

pub fn current() -> Option<&'static Cluster> {
    static CLUSTER: LazyLock<Option<Cluster>> = LazyLock::new(|| {
        if !cfg!(target_os = "linux")
            || ![
                "SLURM_CLUSTER_NAME",
                "SLURM_JOB_ID",
                "LOADEDMODULES",
                "_LMFILES_",
            ]
            .iter()
            .any(|key| env::var_os(key).is_some_and(|s| !s.is_empty()))
        {
            return None;
        }
        let mut modulefiles = BTreeMap::new();
        if let Some(paths) = env::var_os("_LMFILES_") {
            for path in env::split_paths(&paths).filter(|p| p.is_absolute()) {
                modulefiles.insert(path.to_string_lossy().into_owned(), digest(&path));
            }
        }
        let mut easyconfigs = BTreeMap::new();
        for (key, root) in env::vars_os() {
            if !key.as_encoded_bytes().starts_with(b"EBROOT") || !Path::new(&root).is_absolute() {
                continue;
            }
            // EasyBuild keeps the installed easyconfig beside its build logs.
            let Ok(entries) = fs::read_dir(Path::new(&root).join("easybuild")) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().is_some_and(|ext| ext == "eb") {
                    easyconfigs.insert(path.to_string_lossy().into_owned(), digest(&path));
                }
            }
        }
        Some(Cluster {
            cluster: env::var("SLURM_CLUSTER_NAME").ok(),
            cpu: &CPU,
            modulefiles,
            easyconfigs,
            easybuild_version: env::var("EBVERSIONEASYBUILD").ok(),
        })
    });
    CLUSTER.as_ref()
}

pub fn identity() -> Option<&'static str> {
    static ID: LazyLock<Option<String>> = LazyLock::new(|| {
        current().map(|cluster| {
            let bytes = serde_json::to_vec(cluster).expect("cluster fields are strings");
            format!("{:x}", Sha256::digest(bytes))
        })
    });
    ID.as_deref()
}

pub fn cpu_directory() -> String {
    let digest = Sha256::digest(serde_json::to_vec(&*CPU).expect("CPU fields are strings"));
    format!("{}-{:.16}", env::consts::ARCH, format!("{digest:x}"))
}

#[test]
fn cpu_identity_ignores_clock_speed_and_processor_index() {
    let cpu = cpu_fields("processor: 0\nmodel: 10\ncpu MHz: 1200\nflags: a b\n");
    assert_eq!(
        cpu,
        cpu_fields("processor: 2\nmodel: 10\ncpu MHz: 2200\nflags: a b\n")
    );
    assert_ne!(cpu, cpu_fields("model: 10\nflags: a b c\n"));
    assert_ne!(cpu, cpu_fields("model: 11\nflags: a b\n"));
}
