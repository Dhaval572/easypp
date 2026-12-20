//! PE files import DLL names, while the link command generally names an
//! import library. Read the mapping from the SDK without loading the DLL.

use super::{Format, Names, identity, unique_file, version_suffix};
use easypp_core::generated;
use object::read::{
    archive::ArchiveFile,
    coff::{CoffFile, ImportFile},
    pe::{ImageNtHeaders, PeFile},
};
use object::{FileKind, LittleEndian as LE, Object, ObjectSection, ReadCache};
use std::fs::File;
use std::path::{Path, PathBuf};

pub(super) fn entries<Pe: ImageNtHeaders>(
    data: &ReadCache<File>,
    names: Names,
) -> object::Result<Vec<String>> {
    let file = PeFile::<Pe, _>::parse(data)?;
    let mut result = Vec::new();
    let mut push = |bytes: &[u8]| {
        if let Ok(name) = std::str::from_utf8(bytes) {
            result.push(name.to_ascii_lowercase());
        }
    };
    if names == Names::Identity {
        if let Some(exports) = file.export_table()? {
            push(exports.name_from_pointer(exports.directory().name.get(LE))?);
        }
    } else {
        if let Some(imports) = file.import_table()? {
            for desc in imports.descriptors()? {
                push(imports.name(desc?.name.get(LE))?);
            }
        }
        if let Some(imports) = file
            .data_directories()
            .delay_load_import_table(data, &file.section_table())?
        {
            for desc in imports.descriptors()? {
                let desc = desc?;
                if desc.attributes.get(LE) & 1 != 0 {
                    push(imports.name(desc.dll_name_rva.get(LE))?);
                }
            }
        }
    }
    Ok(result)
}

pub(super) fn matches(name: &str, entry: &str) -> bool {
    let Some(stem) = entry.strip_suffix(".dll") else {
        return false;
    };
    let name = name.to_ascii_lowercase();
    let versioned = |stem: &str| stem.strip_prefix(&name).is_some_and(version_suffix);
    versioned(stem) || stem.strip_prefix("lib").is_some_and(versioned)
}

pub(super) fn reference(
    prefix: &Path,
    dirs: impl Iterator<Item = PathBuf>,
    name: &str,
) -> Option<String> {
    let dirs: Vec<_> = dirs.collect();
    let mut archives = dirs
        .iter()
        .flat_map(|dir| {
            [
                format!("lib{name}.dll.a"),
                format!("{name}.dll.a"),
                format!("{name}.lib"),
                format!("lib{name}.lib"),
            ]
            .map(|file| dir.join(file))
        })
        .filter(|path| path.is_file())
        .peekable();
    if archives.peek().is_some() {
        let path = unique_file(archives)?;
        return import_name(generated::open_regular(&path).ok()?).ok()?;
    }

    // Some SDKs link a DLL directly. Require a unique candidate and use
    // its embedded export name, even if the DLL was renamed on disk.
    let files = dirs
        .iter()
        .cloned()
        .chain([prefix.join("bin")])
        .filter_map(|dir| std::fs::read_dir(dir).ok())
        .flatten()
        .flatten()
        .filter(|entry| {
            let file = entry.file_name().to_string_lossy().to_ascii_lowercase();
            matches(name, &file)
                || file.eq_ignore_ascii_case(&format!("{name}.dll"))
                || file.eq_ignore_ascii_case(&format!("lib{name}.dll"))
        })
        .map(|entry| entry.path());
    identity(&unique_file(files)?, Format::Pe)
}

fn import_name(file: File) -> object::Result<Option<String>> {
    let data = ReadCache::new(file);
    let mut name = None;
    for member in ArchiveFile::parse(&data)?.members() {
        let (offset, size) = member?.file_range();
        let bytes = data.range(offset, size);
        let dll = match FileKind::parse(bytes) {
            Ok(FileKind::CoffImport) => ImportFile::parse(bytes)?.dll(),
            // GNU dlltool places the null-terminated DLL name in .idata$7.
            Ok(FileKind::Coff) => {
                let obj: CoffFile<'_, _> = CoffFile::parse(bytes)?;
                let Some(section) = obj.section_by_name(".idata$7") else {
                    continue;
                };
                section
                    .data()?
                    .split(|b| *b == 0)
                    .next()
                    .unwrap_or_default()
            }
            _ => continue,
        };
        if let Ok(dll) = std::str::from_utf8(dll) {
            let dll = dll.to_ascii_lowercase();
            if dll.ends_with(".dll") {
                if name.as_ref().is_some_and(|previous| previous != &dll) {
                    return Ok(None);
                }
                name = Some(dll);
            }
        }
    }
    Ok(name)
}
