//! Cached source declarations and compiler-scanned module dependencies.

use super::{Unit, parse};
use easypp_core::{generated, options::Options};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::hash::Hash;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Deserialize, Eq, Hash, PartialEq, Serialize)]
struct Stamp {
    modified: SystemTime,
    size: u64,
    #[cfg(unix)]
    identity: (u64, u64),
}

impl Stamp {
    fn read(path: &Path) -> Option<Self> {
        let metadata = path.metadata().ok()?;
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Some(Self {
            modified: metadata.modified().ok()?,
            size: metadata.len(),
            #[cfg(unix)]
            identity: (metadata.dev(), metadata.ino()),
        })
    }
}

fn read<T: DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_reader(BufReader::new(generated::open_regular(path).ok()?)).ok()
}

fn write(path: &Path, value: &impl Serialize) {
    if let Ok(contents) = serde_json::to_string(value) {
        let _ = generated::write_if_changed(path, &contents);
    }
}

#[derive(Deserialize, Serialize)]
struct Source {
    stamp: Stamp,
    unit: Unit,
}

pub(super) struct Lexical {
    path: Option<PathBuf>,
    sources: BTreeMap<PathBuf, Source>,
    dirty: bool,
}

impl Lexical {
    pub(super) fn load(opts: &Options, enabled: bool) -> Self {
        let path = enabled.then(|| opts.cache_dir().join("module-declarations-v1.json"));
        let sources = path.as_deref().and_then(read).unwrap_or_default();
        Self {
            path,
            sources,
            dirty: false,
        }
    }

    pub(super) fn parse(&mut self, path: &Path) -> Option<Unit> {
        let Some(stamp) = self.path.as_ref().and_then(|_| Stamp::read(path)) else {
            return Some(parse(&fs::read_to_string(path).ok()?));
        };
        if let Some(source) = self.sources.get(path)
            && source.stamp == stamp
        {
            return Some(source.unit.clone());
        }
        let unit = parse(&fs::read_to_string(path).ok()?);
        self.sources.insert(
            path.to_path_buf(),
            Source {
                stamp,
                unit: unit.clone(),
            },
        );
        self.dirty = true;
        Some(unit)
    }

    pub(super) fn save(&mut self) {
        if let Some(path) = self.path.as_deref().filter(|_| self.dirty) {
            self.sources.retain(|path, _| path.is_file());
            write(path, &self.sources);
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Rule {
    pub(super) index: usize,
    pub(super) provides: Option<String>,
    pub(super) imports: BTreeSet<String>,
}

#[derive(Deserialize, Serialize)]
struct Scanned {
    command: u64,
    inputs: BTreeMap<PathBuf, Stamp>,
    rules: Vec<Rule>,
}

pub(super) fn load_scan(path: &Path, command: u64) -> Option<Vec<Rule>> {
    let cached: Scanned = read(path)?;
    if cached.command == command
        && cached
            .inputs
            .iter()
            .all(|(path, stamp)| Stamp::read(path).as_ref() == Some(stamp))
    {
        Some(cached.rules)
    } else {
        None
    }
}

pub(super) fn save_scan(
    path: &Path,
    command: u64,
    files: BTreeSet<PathBuf>,
    rules: Vec<Rule>,
    started: SystemTime,
) {
    let inputs: Option<_> = files
        .into_iter()
        .map(|path| {
            let stamp = Stamp::read(&path)?;
            (stamp.modified <= started).then_some((path, stamp))
        })
        .collect();
    if let Some(inputs) = inputs {
        write(
            path,
            &Scanned {
                command,
                inputs,
                rules,
            },
        );
    }
}
