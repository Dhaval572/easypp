//! Compare the library identities recorded by the native linker and the SDK.
//! Never execute the binaries or interpret their ABI names as package releases.

mod darwin;
pub use darwin::MachOPaths;
mod windows;

use super::shared::Format;
use easypp_core::generated;
use easypp_deps::system::{SysDep, sdk_library_dirs};
use object::{Endianness, FileKind, ReadCache, elf, read::elf::FileHeader};
use std::fs::File;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq)]
enum Names {
    Imports,
    Identity,
}

pub(super) fn check(output: &Path, deps: &[SysDep], search: &[PathBuf]) -> Result<(), String> {
    let mut libraries = deps
        .iter()
        .filter_map(|dep| {
            let (name, include) = match dep {
                SysDep::Lib {
                    name,
                    include_dir: Some(dir),
                    ..
                }
                | SysDep::Component {
                    library: Some(name),
                    include_dir: dir,
                    ..
                } => (name, dir),
                _ => return None,
            };
            if !include.ends_with("include") {
                return None;
            }
            Some((name, include.parent()?))
        })
        .peekable();
    if libraries.peek().is_none() {
        return Ok(());
    }

    #[cfg(target_os = "linux")]
    let file = generated::open_generated(output);
    #[cfg(not(target_os = "linux"))]
    let file = generated::open_regular(output);
    let file = file.map_err(|error| format!("cannot inspect {}: {error}", output.display()))?;
    let Some((format, needed)) = inspect(file, Names::Imports)
        .map_err(|error| format!("cannot read dependencies of {}: {error}", output.display()))?
    else {
        return Ok(());
    };

    for (name, prefix) in libraries {
        let Some(selected) = unique(needed.iter().filter(|entry| format.matches(name, entry)))
        else {
            continue;
        };
        let dirs = sdk_library_dirs(prefix, search);
        let expected = match format {
            Format::Pe => windows::reference(prefix, dirs, name),
            Format::Elf | Format::MachO => {
                let suffix = if format == Format::Elf { "so" } else { "dylib" };
                let stem = format!("lib{name}.{suffix}");
                let paths = dirs.map(|dir| dir.join(&stem));
                unique_file(paths).and_then(|path| identity(&path, format))
            }
        };
        if let Some(expected) = expected
            && format.matches(name, &expected)
            && *selected != expected
        {
            return Err(format!(
                "Shared library mismatch in {}. The SDK at {} supplies {expected}, but the linker selected {selected}. Check the include and library search paths.",
                output.display(),
                prefix.display()
            ));
        }
    }
    Ok(())
}

impl Format {
    fn matches(self, name: &str, entry: &str) -> bool {
        match self {
            Self::Elf => entry.starts_with(&format!("lib{name}.so.")),
            Self::MachO => entry
                .strip_suffix(".dylib")
                .and_then(|stem| stem.strip_prefix(&format!("lib{name}")))
                .is_some_and(version_suffix),
            Self::Pe => windows::matches(name, entry),
        }
    }
}

fn version_suffix(suffix: &str) -> bool {
    suffix.strip_prefix(['.', '-']).is_some_and(|version| {
        version
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|c| c.is_ascii_digit()))
    })
}

// Universal binaries can repeat an identity. Multiple distinct answers are ambiguous.
fn unique<T: Eq>(mut values: impl Iterator<Item = T>) -> Option<T> {
    let first = values.next()?;
    values.all(|value| value == first).then_some(first)
}

fn unique_file(paths: impl Iterator<Item = PathBuf>) -> Option<PathBuf> {
    unique(paths.filter_map(|path| path.canonicalize().ok()))
}

fn identity(path: &Path, format: Format) -> Option<String> {
    let file = generated::open_regular(path).ok()?;
    let (actual, names) = inspect(file, Names::Identity).ok()??;
    if actual != format {
        return None;
    }
    unique(names.into_iter())
}

/// Follow PE imports through the selected SDK and compiler directories.
/// Project DLLs are already installed. Leave Windows system DLLs to the OS.
pub fn runtime_dlls(
    mut binaries: Vec<PathBuf>,
    search: &[PathBuf],
) -> Result<Vec<PathBuf>, String> {
    let system = std::env::var_os("SystemRoot").map(|dir| PathBuf::from(dir).join("System32"));
    let mut seen: std::collections::HashSet<_> = binaries
        .iter()
        .filter_map(|path| path.file_name())
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .collect();
    let mut result = Vec::new();
    while let Some(path) = binaries.pop() {
        let file = generated::open_regular(&path)
            .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
        let Some((Format::Pe, imports)) = inspect(file, Names::Imports)
            .map_err(|e| format!("cannot inspect {}: {e}", path.display()))?
        else {
            continue;
        };
        for name in imports {
            if !name.ends_with(".dll")
                || name.contains(['/', '\\', ':'])
                || name.starts_with("api-ms-")
                || name.starts_with("ext-ms-")
                || !seen.insert(name.clone())
                || system.as_ref().is_some_and(|dir| dir.join(&name).is_file())
            {
                continue;
            }
            if let Some(dll) = search
                .iter()
                .map(|dir| dir.join(&name))
                .find(|p| p.is_file())
            {
                binaries.push(dll.clone());
                result.push(dll);
            } else {
                easypp_core::ui::warn(&format!(
                    "{} imports {name}, which was not found in the SDK or compiler directories",
                    path.display()
                ));
            }
        }
    }
    Ok(result)
}

fn inspect(file: File, names: Names) -> object::Result<Option<(Format, Vec<String>)>> {
    let data = ReadCache::new(file);
    let tag = if names == Names::Imports {
        elf::DT_NEEDED
    } else {
        elf::DT_SONAME
    };
    Ok(Some(match FileKind::parse(&data) {
        Ok(FileKind::Elf32) => (
            Format::Elf,
            entries::<elf::FileHeader32<Endianness>>(&data, tag)?,
        ),
        Ok(FileKind::Elf64) => (
            Format::Elf,
            entries::<elf::FileHeader64<Endianness>>(&data, tag)?,
        ),
        Ok(
            kind @ (FileKind::MachO32
            | FileKind::MachO64
            | FileKind::MachOFat32
            | FileKind::MachOFat64),
        ) => (Format::MachO, darwin::entries(&data, kind, names)?),
        Ok(FileKind::Pe32) => (
            Format::Pe,
            windows::entries::<object::pe::ImageNtHeaders32>(&data, names)?,
        ),
        Ok(FileKind::Pe64) => (
            Format::Pe,
            windows::entries::<object::pe::ImageNtHeaders64>(&data, names)?,
        ),
        _ => return Ok(None),
    }))
}

fn entries<Elf: FileHeader>(data: &ReadCache<File>, tag: i64) -> object::Result<Vec<String>> {
    let header = Elf::parse(data)?;
    let endian = header.endian()?;
    let sections = header.sections(endian, data)?;
    let dynamic = sections.dynamic_table(endian, data)?;
    let mut names = Vec::new();
    for entry in &dynamic {
        if entry.tag == tag
            && let Ok(name) = std::str::from_utf8(dynamic.string(entry)?)
        {
            names.push(name.to_owned());
        }
    }
    Ok(names)
}

#[cfg(all(test, target_os = "linux", not(miri)))]
mod tests;
