//! Compare ELF library identities without interpreting an ABI number as a
//! package release. Only check libraries retained by the linker.

use easypp_core::generated;
use easypp_deps::system::{SysDep, sdk_library_dirs};
use object::{Endianness, FileKind, ReadCache, elf, read::elf::FileHeader};
use std::fs::File;
use std::path::{Path, PathBuf};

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

    let file = generated::open_generated(output)
        .map_err(|error| format!("cannot inspect {}: {error}", output.display()))?;
    let needed = dynamic_names(file, elf::DT_NEEDED)
        .map_err(|error| format!("cannot read dependencies of {}: {error}", output.display()))?;

    for (name, prefix) in libraries {
        let stem = format!("lib{name}.so");
        let versioned = format!("{stem}.");
        if let Some(selected) = needed.iter().find(|entry| entry.starts_with(&versioned))
            && let Some(path) = companion(prefix, &stem, search)
            && let Ok(file) = generated::open_regular(&path)
            && let Ok(names) = dynamic_names(file, elf::DT_SONAME)
            && let [expected] = names.as_slice()
            && expected.starts_with(&versioned)
            && selected != expected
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

// Multiple architectures can share a prefix. Never pick one arbitrarily.
fn companion(prefix: &Path, stem: &str, search: &[PathBuf]) -> Option<PathBuf> {
    let mut candidates =
        sdk_library_dirs(prefix, search).filter_map(|dir| dir.join(stem).canonicalize().ok());
    let first = candidates.next()?;
    candidates.all(|path| path == first).then_some(first)
}

fn dynamic_names(file: File, tag: i64) -> object::Result<Vec<String>> {
    let data = ReadCache::new(file);
    match FileKind::parse(&data) {
        Ok(FileKind::Elf32) => entries::<elf::FileHeader32<Endianness>>(&data, tag),
        Ok(FileKind::Elf64) => entries::<elf::FileHeader64<Endianness>>(&data, tag),
        _ => Ok(Vec::new()),
    }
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
