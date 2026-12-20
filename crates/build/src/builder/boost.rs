//! Check the version the native linker actually recorded. Search paths alone
//! cannot tell us which library survived --as-needed, or whether it was static.

use easypp_core::generated;
use easypp_deps::system::{SysDep, boost_header_version};
use object::{Endianness, FileKind, ReadCache, elf, read::elf::FileHeader};
use std::fs::File;
use std::path::Path;

pub(super) fn check(output: &Path, deps: &[SysDep]) -> Result<(), String> {
    let mut components = deps
        .iter()
        .filter_map(|dep| match dep {
            SysDep::Boost {
                component,
                include_dir,
                library: Some(_),
            } => Some((component, include_dir)),
            _ => None,
        })
        .peekable();
    if components.peek().is_none() {
        return Ok(());
    }

    let file = generated::open_generated(output)
        .map_err(|error| format!("cannot inspect {}: {error}", output.display()))?;
    let data = ReadCache::new(file);
    let needed = match FileKind::parse(&data) {
        Ok(FileKind::Elf32) => libraries::<elf::FileHeader32<Endianness>>(&data),
        Ok(FileKind::Elf64) => libraries::<elf::FileHeader64<Endianness>>(&data),
        _ => return Ok(()),
    }
    .map_err(|error| format!("cannot read dependencies of {}: {error}", output.display()))?;

    for (component, dir) in components {
        let prefix = format!("libboost_{component}.so.");
        for name in &needed {
            if let Some(version) = name.strip_prefix(&prefix)
                && let Some(linked) = release(version)
                && let Some(header) = boost_header_version(dir)
                && release(&header) != Some(linked)
            {
                return Err(format!(
                    "Boost version mismatch in {}. The headers in {} report {header}, but the linker selected {name}. Check CPLUS_INCLUDE_PATH and the -L paths in LDFLAGS.",
                    output.display(),
                    dir.display()
                ));
            }
        }
    }
    Ok(())
}

// Only interpret conventional Boost X.Y.Z names. A lone ABI number or a
// vendor suffix does not identify a Boost release. Allow patch differences.
fn release(version: &str) -> Option<(u32, u32)> {
    let mut parts = version.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    parts.next()?.parse::<u32>().ok()?;
    parts.next().is_none().then_some((major, minor))
}

#[test]
fn only_compare_major_and_minor_from_full_boost_versions() {
    assert_eq!(release("1.81.0"), Some((1, 81)));
    assert_eq!(release("1.81.1"), release("1.81.0"));
    for unknown in ["", "1", "1.81", "1.81.0.1", "1.81.0-custom", "1.81.x"] {
        assert_eq!(release(unknown), None);
    }
}

fn libraries<Elf: FileHeader>(data: &ReadCache<File>) -> object::Result<Vec<&str>> {
    let header = Elf::parse(data)?;
    let endian = header.endian()?;
    let sections = header.sections(endian, data)?;
    let dynamic = sections.dynamic_table(endian, data)?;
    let mut names = Vec::new();
    for entry in &dynamic {
        if entry.tag == elf::DT_NEEDED
            && let Ok(name) = std::str::from_utf8(dynamic.string(entry)?)
            && name.starts_with("libboost_")
        {
            names.push(name);
        }
    }
    Ok(names)
}
