//! Keep local executables and their relative library and data paths alive
//! across concurrent rebuilds and cleanup. Build commands replace old files
//! before writing, so hard links retain the version selected under the lock.

use easypp_build::{
    builder,
    project::{Project, Target},
};
use easypp_core::{generated, layout, options::Options};
use std::path::{Path, PathBuf};

pub const DIRECTORY: &str = ".easypp-runtime";

pub struct Stage {
    build: PathBuf,
    dir: tempfile::TempDir,
}

impl Stage {
    pub fn new(project: &Project, opts: &Options) -> Result<Self, String> {
        // A stable parent keeps creating and removing stages from touching
        // the project root (it can be an include path via -I.).
        let base = project.root.join(DIRECTORY);
        let dir = generated::ensure_ignored_directory(&base)
            .and_then(|()| tempfile::tempdir_in(base))
            .map_err(|error| format!("cannot prepare runtime directory: {error}"))?;
        Ok(Self {
            build: opts.dir(),
            dir,
        })
    }

    pub fn populate(&self, project: &Project, opts: &Options) -> Result<(), String> {
        let generated = builder::generated_share(opts);
        for catalog in &project.gettext {
            self.link(&generated.join(catalog.destination()))?;
        }
        if opts.shared {
            for name in project.libs.keys() {
                let path = builder::library_path(opts, name);
                if path.is_file() {
                    self.link(&path)?;
                }
            }
        }
        let binaries = self.build.join("bin");
        if std::fs::symlink_metadata(&binaries).is_ok_and(|metadata| metadata.is_dir()) {
            for binary in layout::sorted_entries(&binaries) {
                if std::fs::symlink_metadata(&binary).is_ok_and(|metadata| metadata.is_file()) {
                    self.link(&binary)?;
                }
            }
        }

        Ok(())
    }

    pub fn executable(&self, opts: &Options, target: &Target) -> Result<PathBuf, String> {
        self.link(&builder::exe_path(opts, target))
    }

    fn link(&self, source: &Path) -> Result<PathBuf, String> {
        if !source.starts_with(&self.build) {
            return Err(format!(
                "artifact outside build directory: {}",
                source.display()
            ));
        }
        // Preserve the profile and linkage in paths shown by debuggers.
        let destination = self.dir.path().join(source);
        // Binaries can also be helpers for other executables.
        if !destination.exists() {
            std::fs::create_dir_all(destination.parent().unwrap())
                .and_then(|()| {
                    std::fs::hard_link(source, &destination)
                        .or_else(|_| std::fs::copy(source, &destination).map(|_| ()))
                })
                .map_err(|error| format!("cannot stage {}: {error}", source.display()))?;
        }
        Ok(destination)
    }
}
