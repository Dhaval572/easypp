//! Per-project cache in `build/easypp.db`, a Turso (SQLite-compatible) database.
//!
//! What is stored, and when it is thrown away:
//!
//! - the system snapshot (clang's search folders, the parsed pkg-config
//!   index): redone when its fingerprint changes, i.e. when clang, clang++
//!   or pkg-config is replaced, `PKG_CONFIG_PATH` changes, or any include,
//!   library or pkg-config folder or .pc file is modified;
//! - which system library each header maps to, and each package's flags:
//!   dropped together with the snapshot;
//! - the `#include` list of every project file: reused while the file's
//!   input time and size are unchanged.
//!
//! The first build of a project pays for detection and for writing the
//! database; later builds read it back in one pass. The cache is an
//! optimisation for discovery. The database also holds the CUDA architecture
//! chosen on the first build. `easypp clean` removes the database.

use easypp_core::{cross, generated, source::Lang, toolchain};
use easypp_deps::system::{Answers, Snapshot, System};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::thread;
use std::time::{Duration, UNIX_EPOCH};
use turso::{Connection, Database};

/// Both compiler probes inherit the environment and system header search paths.
pub(crate) fn hash_scan_context(snapshot: &Snapshot, key: &mut impl std::hash::Hasher) {
    use std::hash::Hash;
    snapshot.fingerprint().hash(key);
    let mut environment: Vec<_> = std::env::vars_os().collect();
    environment.sort_unstable();
    environment.hash(key);
}

/// Track directories that can start providing a header absent from the depfile.
/// For header probes without a known source language, check both sets of paths.
pub(crate) fn include_dirs(args: &[String], lang: Option<Lang>) -> Vec<PathBuf> {
    let expanded = toolchain::expanded_compile_flags(args);
    let mut args = expanded.iter().map(String::as_str);
    let mut dirs = Vec::new();
    while let Some(arg) = args.next() {
        if let Some(dir) = ["-I", "-isystem", "-iquote", "-idirafter", "-F"]
            .iter()
            .find_map(|prefix| arg.strip_prefix(prefix))
        {
            let dir = if dir.is_empty() {
                args.next().unwrap_or(".")
            } else {
                dir
            };
            dirs.push(PathBuf::from(dir));
        }
    }
    let variables: &[&str] = match lang {
        Some(Lang::C) => &["CPATH", "C_INCLUDE_PATH"],
        Some(Lang::Cpp) => &["CPATH", "CPLUS_INCLUDE_PATH"],
        _ => &["CPATH", "C_INCLUDE_PATH", "CPLUS_INCLUDE_PATH"],
    };
    for key in variables {
        if let Some(paths) = std::env::var_os(key).filter(|paths| !paths.is_empty()) {
            dirs.extend(std::env::split_paths(&paths).map(|path| {
                if path.as_os_str().is_empty() {
                    PathBuf::from(".")
                } else {
                    path
                }
            }));
        }
    }
    dirs
}

const SAVE_META: &str = "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)";

struct WakeCacheThread(thread::Thread);

impl Wake for WakeCacheThread {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.unpark();
    }
}

/// Turso can return Pending after advancing local I/O without issuing a wake.
/// Repoll after a short wait in that case, or immediately if the I/O wakes us.
fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    let waker = Waker::from(Arc::new(WakeCacheThread(thread::current())));
    let mut cx = Context::from_waker(&waker);
    loop {
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(value) => return value,
            Poll::Pending => thread::park_timeout(Duration::from_millis(1)),
        }
    }
}

fn db_err(e: turso::Error) -> String {
    e.to_string()
}

/// `#include` lists of project files, keyed by canonical path.
#[derive(Default)]
pub struct IncludeIndex {
    entries: HashMap<String, (i64, i64, Vec<String>)>,
    changed: HashSet<String>,
    seen: HashSet<String>,
}

impl IncludeIndex {
    /// Adding `pkg/value.h` updates `pkg`, not the include root. Reuse the
    /// discovery scan so warm builds need neither a tree walk nor source reads.
    pub(crate) fn nested_include_dirs(
        &self,
        root: &Path,
    ) -> HashMap<PathBuf, Vec<(PathBuf, bool)>> {
        let mut dirs = HashMap::new();
        for key in &self.seen {
            let Some((_, _, tokens)) = self.entries.get(key) else {
                continue;
            };
            let mut parents = Vec::new();
            for token in tokens {
                let (name, quoted) = easypp_core::source::include_target(token);
                if let Some(parent) = Path::new(name).parent()
                    && !parent.as_os_str().is_empty()
                    && parent.is_relative()
                {
                    parents.push((parent.to_owned(), quoted));
                }
            }
            if !parents.is_empty() {
                parents.sort_unstable();
                parents.dedup();
                let path = Path::new(key);
                dirs.insert(path.strip_prefix(root).unwrap_or(path).to_owned(), parents);
            }
        }
        dirs
    }

    /// The includes of `path`, from the index if the file is unchanged.
    pub fn includes(
        &mut self,
        path: &Path,
        parse: impl FnOnce(&str) -> Vec<String>,
    ) -> Vec<String> {
        let key = path.to_string_lossy().into_owned();
        let Ok(meta) = fs::metadata(path) else {
            return Vec::new();
        };
        let mtime = easypp_core::process::input_time(&meta)
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos() as i64);
        let size = meta.len() as i64;
        self.seen.insert(key.clone());

        if let Some((m, s, includes)) = self.entries.get(&key)
            && *m == mtime
            && *s == size
        {
            return includes.clone();
        }
        let Ok(bytes) = fs::read(path) else {
            return Vec::new();
        };
        let includes = parse(&String::from_utf8_lossy(&bytes));
        self.entries
            .insert(key.clone(), (mtime, size, includes.clone()));
        self.changed.insert(key);
        includes
    }
}

// A child spawned by another thread can hold a copy of the descriptor
// until exec. Release the lock when the database closes even in that window.
struct CacheLock(File);

impl Drop for CacheLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

pub struct Cache {
    conn: Connection,
    _db: Database,
    // Drop after both the connection and the database.
    _lock: CacheLock,
    /// The stored snapshot and its fingerprint, as loaded.
    stored: Option<(u64, Snapshot)>,
    answers: Answers,
    index: IncludeIndex,
    /// Set when this project needs a fresh system snapshot.
    redetected: bool,
}

impl Cache {
    /// Opens (or creates) `build_dir/easypp.db`.
    #[cfg(windows)]
    pub fn open(_: &Path) -> Result<Cache, String> {
        Err("the persistent discovery cache is unavailable on Windows".into())
    }

    #[cfg(unix)]
    pub fn open(build_dir: &Path) -> Result<Cache, String> {
        use rustix::fs::{AtFlags, FileType, Mode, OFlags, openat, statat};
        use rustix::io::Errno;

        let directory = easypp_core::generated::open_directory(build_dir, true)
            .map_err(|e| format!("cannot open cache directory {}: {e}", build_dir.display()))?;
        // One easypp at a time per project; a second one just runs uncached.
        let lock_path = build_dir.join("easypp.lock");
        let lock = openat(
            &directory,
            "easypp.lock",
            OFlags::CREATE | OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
            Mode::from_raw_mode(0o600),
        )
        .map(File::from)
        .map_err(|e| format!("cannot open cache lock {}: {e}", lock_path.display()))?;
        if !lock.metadata().map_err(|e| e.to_string())?.is_file() {
            return Err(format!(
                "cache lock {} must be a regular file",
                lock_path.display()
            ));
        }
        lock.try_lock().map_err(|error| match error {
            fs::TryLockError::WouldBlock => "another easypp is using this project's cache".into(),
            fs::TryLockError::Error(e) => format!("cannot lock {}: {e}", lock_path.display()),
        })?;
        let lock = CacheLock(lock);

        for name in ["easypp.db", "easypp.db-wal", "easypp.db-shm"] {
            match statat(&directory, name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(stat)
                    if FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile
                        && stat.st_nlink == 1 => {}
                Err(Errno::NOENT) => {}
                Ok(_) => {
                    return Err(format!(
                        "{} must be a regular, unlinked cache file",
                        build_dir.join(name).display()
                    ));
                }
                Err(error) => return Err(error.to_string()),
            }
        }
        let path = build_dir.join("easypp.db");
        match Cache::open_db(&path, lock) {
            Ok(cache) => Ok(cache),
            Err((e, lock)) => {
                // Unreadable or from an incompatible version: start over once.
                remove_db_files(&path);
                Cache::open_db(&path, lock).map_err(|(again, _)| format!("{e}; then: {again}"))
            }
        }
    }

    #[cfg(unix)]
    fn open_db(path: &Path, lock: CacheLock) -> Result<Cache, (String, CacheLock)> {
        let db = match block_on(turso::Builder::new_local(&path.to_string_lossy()).build()) {
            Ok(db) => db,
            Err(e) => return Err((db_err(e), lock)),
        };
        let conn = match db.connect() {
            Ok(c) => c,
            Err(e) => return Err((db_err(e), lock)),
        };
        let mut cache = Cache {
            conn,
            _db: db,
            _lock: lock,
            stored: None,
            answers: Answers::default(),
            index: IncludeIndex::default(),
            redetected: false,
        };
        match cache.load() {
            Ok(()) => Ok(cache),
            Err(e) => Err((e, cache._lock)),
        }
    }

    #[cfg(any(unix, test))]
    fn exec(&self, sql: &str) -> Result<(), String> {
        block_on(self.conn.execute_batch(sql)).map_err(db_err)
    }

    fn meta(&self, key: &str) -> Result<Option<String>, String> {
        block_on(async {
            let mut rows = self
                .conn
                .query("SELECT value FROM meta WHERE key = ?1", [key])
                .await?;
            rows.next().await?.map(|row| row.get(0)).transpose()
        })
        .map_err(db_err)
    }

    #[cfg(unix)]
    fn load(&mut self) -> Result<(), String> {
        // Bump when the tables or the saved source-scan results change.
        const SCHEMA_VERSION: &str = "12"; // Checksummed discovery records.

        self.exec("CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)")?;
        if self.meta("schema")?.as_deref() != Some(SCHEMA_VERSION) {
            // Keep CUDA configuration across upgrades. The other tables from
            // schema 10 are superseded by the snapshot and answers records.
            self.exec(&format!(
                "BEGIN;
                 DROP TABLE IF EXISTS toolchain;
                 DROP TABLE IF EXISTS packages;
                 DROP TABLE IF EXISTS headers;
                 DROP TABLE IF EXISTS pkg_flags;
                 DROP TABLE IF EXISTS sources;
                 CREATE TABLE sources (path TEXT PRIMARY KEY, mtime INTEGER NOT NULL,
                     size INTEGER NOT NULL, includes TEXT NOT NULL);
                 DELETE FROM meta WHERE key IN ('snapshot', 'answers');
                 INSERT OR REPLACE INTO meta VALUES ('schema', '{SCHEMA_VERSION}');
                 COMMIT;"
            ))?;
            return Ok(());
        }

        // Snapshot and answers each change as a unit. Source scans are
        // independent, so keep one row per file for incremental updates.
        self.stored = self
            .meta("snapshot")?
            .and_then(|json| generated::decode_cache("snapshot", &json));
        // Header answers refer to packages in this particular toolchain.
        if let Some((fingerprint, _)) = &self.stored {
            self.answers = self
                .meta("answers")?
                .and_then(|json| generated::decode_cache(("answers", fingerprint), &json))
                .unwrap_or_default();
        }
        block_on(async {
            let mut rows = self
                .conn
                .query("SELECT path, mtime, size, includes FROM sources", ())
                .await?;
            while let Some(row) = rows.next().await? {
                let path: String = row.get(0)?;
                let modified: i64 = row.get(1)?;
                let size: i64 = row.get(2)?;
                if let Some(includes) =
                    generated::decode_cache((&path, modified, size), &row.get::<String>(3)?)
                {
                    self.index.entries.insert(path, (modified, size, includes));
                }
            }
            Ok(())
        })
        .map_err(db_err)
    }

    pub fn cuda_architecture(&self) -> Result<Option<String>, String> {
        self.meta("cuda_architecture")
    }

    pub fn save_cuda_architecture(&self, architecture: &str) -> Result<(), String> {
        block_on(
            self.conn
                .execute(SAVE_META, ["cuda_architecture", architecture]),
        )
        .map_err(db_err)?;
        Ok(())
    }

    /// True if this run had to ask the compiler and pkg-config again.
    pub fn redetected(&self) -> bool {
        self.redetected
    }

    /// The system description: from the cache when its fingerprint still
    /// matches, otherwise detected again.
    pub fn system(&mut self, cross: Option<&cross::Target>) -> System {
        if let Some((fingerprint, snapshot)) = &self.stored
            && snapshot.fingerprint() == *fingerprint
        {
            let (headers, flags) = self.answers.clone();
            return System::new(snapshot.clone(), headers, flags);
        }
        self.redetected = true;
        self.stored = None;
        self.answers = Answers::default();
        cross.map_or_else(System::detect_cached_host, |target| {
            System::detect(Some(target))
        })
    }

    pub fn take_index(&mut self) -> IncludeIndex {
        std::mem::take(&mut self.index)
    }

    /// Writes back what this run learned, in one transaction. Does nothing
    /// (and touches no file) when nothing changed.
    pub fn save(&mut self, system: &System, index: IncludeIndex) -> Result<(), String> {
        let answers = system.answers();
        let mut removed = index
            .entries
            .keys()
            .filter(|p| !index.seen.contains(*p))
            .peekable();
        if !self.redetected
            && answers == self.answers
            && index.changed.is_empty()
            && removed.peek().is_none()
        {
            return Ok(());
        }
        block_on(async {
            let tx = self.conn.transaction().await?;
            if self.redetected || answers != self.answers {
                let fingerprint = if let Some((fingerprint, _)) = &self.stored {
                    *fingerprint
                } else {
                    let snapshot = system.snapshot();
                    let fingerprint = snapshot.fingerprint();
                    let json = generated::encode_cache("snapshot", &(fingerprint, snapshot))?;
                    tx.execute(SAVE_META, ["snapshot", &json]).await?;
                    fingerprint
                };
                let json = generated::encode_cache(("answers", fingerprint), &answers)?;
                tx.execute(SAVE_META, ["answers", &json]).await?;
            }
            let mut upsert = tx
                .prepare("INSERT OR REPLACE INTO sources VALUES (?1, ?2, ?3, ?4)")
                .await?;
            for path in &index.changed {
                let (mtime, size, includes) = &index.entries[path];
                upsert
                    .execute((
                        path.as_str(),
                        *mtime,
                        *size,
                        generated::encode_cache((path, mtime, size), includes)?,
                    ))
                    .await?;
            }
            let mut delete = tx.prepare("DELETE FROM sources WHERE path = ?1").await?;
            for path in removed {
                delete.execute([path.as_str()]).await?;
            }
            tx.commit().await?;
            Ok::<_, Box<dyn std::error::Error>>(())
        })
        .map_err(|e| e.to_string())?;
        self.answers = answers;
        Ok(())
    }
}

#[cfg(unix)]
fn remove_db_files(path: &Path) {
    for suffix in ["", "-wal", "-shm"] {
        let mut p = path.as_os_str().to_owned();
        p.push(suffix);
        let _ = fs::remove_file(p);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn cache_wait_repolls_local_io_that_does_not_wake() {
        let mut polls = 0;
        let result = block_on(std::future::poll_fn(|_| {
            polls += 1;
            if polls == 3 {
                Poll::Ready("done")
            } else {
                Poll::Pending
            }
        }));
        assert_eq!(result, "done");
        assert_eq!(polls, 3);
    }

    #[test]
    #[cfg(unix)]
    #[cfg_attr(miri, ignore = "requires filesystem access outside Miri isolation")]
    fn refuses_linked_cache_paths_without_changing_their_targets() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let build = dir.path().join("build");
        fs::create_dir(&build).unwrap();
        let sentinel = dir.path().join("notes");
        fs::write(&sentinel, "keep").unwrap();
        for name in ["easypp.lock", "easypp.db"] {
            let link = build.join(name);
            symlink(&sentinel, &link).unwrap();
            assert!(Cache::open(&build).is_err());
            assert_eq!(fs::read_to_string(&sentinel).unwrap(), "keep");
            fs::remove_file(link).unwrap();
        }
        let alias = dir.path().join("alias");
        symlink(&build, &alias).unwrap();
        assert!(Cache::open(&alias).is_err());
    }

    use super::*;
    use easypp_deps::system::{Package, SysDep};

    #[test]
    #[cfg(unix)]
    #[cfg_attr(miri, ignore = "opens a Turso database on the host filesystem")]
    fn a_duplicate_descriptor_does_not_keep_a_closed_cache_busy() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open(dir.path()).unwrap();
        // Model another thread spawning a child between fork and exec.
        let inherited = cache._lock.0.try_clone().unwrap();
        assert!(Cache::open(dir.path()).is_err());
        drop(cache);
        let reopened = Cache::open(dir.path()).unwrap();
        drop(inherited);
        assert!(Cache::open(dir.path()).is_err());
        drop(reopened);
    }

    #[test]
    #[cfg_attr(miri, ignore = "opens a Turso database on the host filesystem")]
    fn damaged_records_are_misses_even_if_the_json_still_parses() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("main.c");
        fs::write(&source, "#include <demo.h>").unwrap();
        let mut index = IncludeIndex::default();
        index.includes(&source, easypp_core::source::include_tokens);
        let snapshot = Snapshot {
            packages: vec![Package {
                name: "demo".into(),
                include_dirs: vec![],
                cflags: vec![],
                libs: vec![],
                declared_libraries: vec![],
            }],
            ..Default::default()
        };
        let headers = HashMap::from([("demo.h".into(), Some(SysDep::Pkg("demo".into())))]);
        let system = System::new(snapshot, headers, HashMap::new());
        {
            let mut cache = Cache::open(dir.path()).unwrap();
            cache.redetected = true;
            cache.save(&system, index).unwrap();
            cache.save_cuda_architecture("sm_70").unwrap();
            cache
                .exec(
                    "UPDATE sources SET includes = replace(includes, 'demo.h', 'gone.h');
                 UPDATE meta SET value = replace(value, 'demo\"', 'gone\"') WHERE key = 'answers';",
                )
                .unwrap();
        }
        let mut cache = Cache::open(dir.path()).unwrap();
        assert!(cache.stored.is_some());
        assert!(cache.answers.0.is_empty());
        assert!(cache.take_index().entries.is_empty());
        assert_eq!(cache.cuda_architecture().unwrap().as_deref(), Some("sm_70"));
    }

    #[test]
    #[cfg_attr(miri, ignore = "opens a Turso database on the host filesystem")]
    fn answers_from_an_older_snapshot_are_discarded() {
        let dir = tempfile::tempdir().unwrap();
        let old = Snapshot {
            include_dirs: vec![dir.path().join("old-sdk")],
            ..Default::default()
        };
        let headers = HashMap::from([("stdio.h".into(), None)]);
        let system = System::new(old, headers, HashMap::new());
        {
            let mut cache = Cache::open(dir.path()).unwrap();
            cache.redetected = true;
            cache.save(&system, IncludeIndex::default()).unwrap();
            let answers = cache.meta("answers").unwrap().unwrap();
            let current = System::new(Snapshot::default(), HashMap::new(), HashMap::new());
            cache.save(&current, IncludeIndex::default()).unwrap();
            block_on(cache.conn.execute(SAVE_META, ["answers", &answers])).unwrap();
        }
        let cache = Cache::open(dir.path()).unwrap();
        assert!(cache.stored.is_some());
        assert!(cache.answers.0.is_empty());
    }

    #[test]
    #[cfg_attr(miri, ignore = "opens a Turso database on the host filesystem")]
    fn round_trips_a_snapshot_and_answers() {
        let dir = tempfile::tempdir().unwrap();

        let snapshot = Snapshot {
            include_dirs: vec!["/nonexistent/include".into()],
            builtin_dirs: vec![],
            lib_dirs: vec!["/nonexistent/lib".into()],
            default_lib_dirs: vec!["/nonexistent/lib".into()],
            pc_dirs: vec!["/nonexistent/pc".into()],
            target_tools: vec!["/nonexistent/cross-pkg-config".into()],
            packages: vec![Package {
                name: "it's".into(),
                include_dirs: vec!["/x/y".into()],
                cflags: vec!["-I/x/y".into(), "-DA=1".into()],
                libs: vec!["-lfoo".into()],
                declared_libraries: vec!["foo".into()],
            }],
            cmake_packages: [("KF6::ConfigGui".into(), "KF6Config".into())].into(),
            pkg_config: true,
        };
        let mut headers = HashMap::new();
        headers.insert(
            "foo.h".to_string(),
            Some(SysDep::Lib {
                name: "foo".into(),
                include_dir: None,
                dir: Some("/opt/lib".into()),
            }),
        );
        headers.insert("stdio.h".to_string(), None);
        let flags = HashMap::from([(
            "it's".into(),
            (
                vec!["-DLINE=a\nb".into(), String::new()],
                vec!["-lfoo".into()],
            ),
        )]);
        let system = System::new(snapshot.clone(), headers.clone(), flags.clone());

        {
            let mut cache = Cache::open(dir.path()).unwrap();
            cache.redetected = true;
            cache.save(&system, IncludeIndex::default()).unwrap();
        }
        let mut cache = Cache::open(dir.path()).unwrap();
        let (fingerprint, stored) = cache.stored.clone().unwrap();
        assert_eq!(stored, snapshot);
        assert_eq!(fingerprint, snapshot.fingerprint());
        let loaded = cache.system(None);
        assert!(!cache.redetected());
        assert_eq!(loaded.answers(), (headers, flags));
    }

    #[test]
    #[cfg_attr(miri, ignore = "opens a Turso database on the host filesystem")]
    fn clears_obsolete_scan_results_without_losing_cuda_configuration() {
        let dir = tempfile::tempdir().unwrap();
        {
            let cache = Cache::open(dir.path()).unwrap();
            cache
                .exec(
                    "UPDATE meta SET value = '5' WHERE key = 'schema';
                     INSERT INTO sources VALUES ('src/probe.cpp', 1, 1, 'mpi.h');",
                )
                .unwrap();
            cache.save_cuda_architecture("sm_70").unwrap();
        }
        let mut cache = Cache::open(dir.path()).unwrap();
        assert!(cache.take_index().entries.is_empty());
        assert_eq!(cache.cuda_architecture().unwrap().as_deref(), Some("sm_70"));
    }
}
