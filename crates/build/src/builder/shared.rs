//! Native shared library outputs and the corresponding compiler driver flags.

use super::path_str;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Format {
    Elf,
    MachO,
    Pe,
}

pub(super) const NATIVE: Format = if cfg!(windows) {
    Format::Pe
} else if cfg!(target_os = "macos") {
    Format::MachO
} else {
    Format::Elf
};

impl Format {
    pub(super) fn library(self, dir: &Path, name: &str) -> PathBuf {
        match self {
            Self::Elf => dir.join("lib").join(format!("lib{name}.so")),
            Self::MachO => dir.join("lib").join(format!("lib{name}.dylib")),
            // The Windows loader searches the directory of the executable.
            Self::Pe => dir.join("bin").join(format!("lib{name}.dll")),
        }
    }

    pub(super) fn import_library(self, dir: &Path, name: &str) -> Option<PathBuf> {
        (self == Self::Pe).then(|| dir.join("lib").join(format!("lib{name}.dll.a")))
    }

    pub(super) fn library_flags(self, cmd: &mut Vec<String>, output: &Path, import: Option<&Path>) {
        let file = output.file_name().unwrap().to_string_lossy();
        match self {
            Self::Elf => cmd.extend([
                "-shared".into(),
                "-Xlinker".into(),
                "-soname".into(),
                "-Xlinker".into(),
                file.into_owned(),
                "-Wl,-rpath,$ORIGIN".into(),
            ]),
            Self::MachO => cmd.extend([
                "-dynamiclib".into(),
                "-Xlinker".into(),
                "-install_name".into(),
                "-Xlinker".into(),
                format!("@rpath/{file}"),
                "-Wl,-rpath,@loader_path".into(),
            ]),
            Self::Pe => cmd.extend([
                "-shared".into(),
                "-Wl,--export-all-symbols".into(),
                "-Xlinker".into(),
                "--out-implib".into(),
                "-Xlinker".into(),
                path_str(import.expect("MinGW import library")),
            ]),
        }
    }

    /// Keep libraries that register resources at startup even without a symbol reference.
    pub(super) fn link_libraries(self, cmd: &mut Vec<String>, paths: &[PathBuf], program: bool) {
        if paths.is_empty() {
            return;
        }
        match self {
            Self::Elf => {
                if program {
                    cmd.push("-Wl,-rpath,$ORIGIN/../lib".into());
                }
                cmd.push("-Wl,--push-state,--no-as-needed".into());
                cmd.extend(paths.iter().map(|path| path_str(path)));
                cmd.push("-Wl,--pop-state".into());
            }
            Self::MachO => {
                if program {
                    cmd.push("-Wl,-rpath,@loader_path/../lib".into());
                }
                for path in paths {
                    cmd.extend([
                        "-Xlinker".into(),
                        "-needed_library".into(),
                        "-Xlinker".into(),
                        path_str(path),
                    ]);
                }
            }
            Self::Pe => cmd.extend(paths.iter().map(|path| path_str(path))),
        }
    }
}
