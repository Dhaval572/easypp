//! PE files import DLL names, while the link command generally names an
//! import library. Read the mapping from the SDK without loading the DLL.

use super::{Format, Names, identity, unique_file, version_suffix};
use easypp_core::generated;
use object::read::{
    archive::ArchiveFile,
    coff::{CoffFile, ImportFile},
    pe::{ImageNtHeaders, Import, ImportThunkList, PeFile},
};
use object::{FileKind, LittleEndian as LE, Object, ObjectKind, ObjectSection, ReadCache, pe};
use std::collections::HashSet;
use std::fs::File;
use std::path::{Path, PathBuf};

pub(super) fn entries<Pe: ImageNtHeaders>(
    data: &ReadCache<File>,
    names: Names,
) -> object::Result<Vec<String>> {
    let file = PeFile::<Pe, _>::parse(data)?;
    if names == Names::Imports {
        return Ok(imports(data, &file, false)?
            .into_iter()
            .map(|dep| dep.name)
            .collect());
    }
    let mut result = Vec::new();
    if let Some(exports) = file.export_table()? {
        let name = exports.name_from_pointer(exports.directory().name.get(LE))?;
        if let Ok(name) = std::str::from_utf8(name) {
            result.push(name.to_ascii_lowercase());
        }
    }
    Ok(result)
}

// DLL names ignore case. Export names are exact byte strings and an
// import can ask for an ordinal without naming the symbol at all.
#[derive(PartialEq, Eq, Hash)]
enum Symbol {
    Name(Vec<u8>),
    Ordinal(u16),
}

pub(super) struct Dependency {
    pub name: String,
    symbols: Vec<Symbol>,
}

fn symbols<'a, Pe: ImageNtHeaders>(
    mut thunks: ImportThunkList<'a>,
    parse: impl Fn(Pe::ImageThunkData) -> object::Result<Import<'a>>,
) -> object::Result<Vec<Symbol>> {
    let mut result = Vec::new();
    while let Some(thunk) = thunks.next::<Pe>()? {
        result.push(match parse(thunk)? {
            Import::Name(_, name) => Symbol::Name(name.to_vec()),
            Import::Ordinal(number) => Symbol::Ordinal(number),
        });
    }
    Ok(result)
}

fn imports<'a, Pe: ImageNtHeaders>(
    data: &'a ReadCache<File>,
    file: &PeFile<'a, Pe, &'a ReadCache<File>>,
    with_symbols: bool,
) -> object::Result<Vec<Dependency>> {
    let mut result = Vec::new();
    let mut push = |bytes: &[u8], symbols| {
        if let Ok(name) = std::str::from_utf8(bytes) {
            result.push(Dependency {
                name: name.to_ascii_lowercase(),
                symbols,
            });
        }
    };
    if let Some(table) = file.import_table()? {
        for desc in table.descriptors()? {
            let desc = desc?;
            let mut address = desc.original_first_thunk.get(LE);
            if address == 0 {
                address = desc.first_thunk.get(LE);
            }
            let required = if with_symbols {
                symbols::<Pe>(table.thunks(address)?, |t| table.import::<Pe>(t))?
            } else {
                Vec::new()
            };
            push(table.name(desc.name.get(LE))?, required);
        }
    }
    if let Some(table) = file
        .data_directories()
        .delay_load_import_table(data, &file.section_table())?
    {
        for desc in table.descriptors()? {
            let desc = desc?;
            if desc.attributes.get(LE) & 1 != 0 {
                let required = if with_symbols {
                    symbols::<Pe>(table.thunks(desc.import_name_table_rva.get(LE))?, |t| {
                        table.import::<Pe>(t)
                    })?
                } else {
                    Vec::new()
                };
                push(table.name(desc.dll_name_rva.get(LE))?, required);
            }
        }
    }
    Ok(result)
}

pub(super) struct Image {
    machine: u16,
    is_64: bool,
    dll: bool,
    pub imports: Vec<Dependency>,
    exports: HashSet<Symbol>,
}

impl Image {
    pub fn read(path: &Path) -> Result<Self, String> {
        let data = ReadCache::new(generated::open_regular(path).map_err(|e| e.to_string())?);
        match FileKind::parse(&data) {
            Ok(FileKind::Pe32) => Self::parse::<pe::ImageNtHeaders32>(&data),
            Ok(FileKind::Pe64) => Self::parse::<pe::ImageNtHeaders64>(&data),
            _ => return Err("expected a Windows PE image".into()),
        }
        .map_err(|e| format!("invalid PE image: {e}"))
    }

    fn parse<Pe: ImageNtHeaders>(data: &ReadCache<File>) -> object::Result<Self> {
        let file = PeFile::<Pe, _>::parse(data)?;
        let mut exports = HashSet::new();
        if let Some(table) = file.export_table()? {
            // Forwarded exports are valid. Zero entries are gaps in the ordinal table.
            for (index, address) in table.addresses().iter().enumerate() {
                if address.get(LE) != 0
                    && let Ok(n) = u16::try_from(table.ordinal_base() as u64 + index as u64)
                {
                    exports.insert(Symbol::Ordinal(n));
                }
            }
            for (ptr, index) in table.name_iter() {
                if table.address_by_index(index.into())? != 0 {
                    exports.insert(Symbol::Name(table.name_from_pointer(ptr)?.to_vec()));
                }
            }
        }
        Ok(Self {
            machine: file.nt_headers().file_header().machine.get(LE),
            is_64: file.is_64(),
            dll: file.kind() == ObjectKind::Dynamic,
            imports: imports(data, &file, true)?,
            exports,
        })
    }

    pub fn check(&self, importer: &Self, dep: &Dependency) -> Result<(), String> {
        if !self.dll {
            return Err("expected a DLL".into());
        }
        if self.machine != importer.machine || self.is_64 != importer.is_64 {
            return Err(format!(
                "wrong architecture (PE machine {:#x}, expected {:#x})",
                self.machine, importer.machine
            ));
        }
        if let Some(missing) = dep.symbols.iter().find(|s| !self.exports.contains(s)) {
            return Err(match missing {
                Symbol::Name(name) => format!("missing export {}", String::from_utf8_lossy(name)),
                Symbol::Ordinal(number) => format!("missing export ordinal {number}"),
            });
        }
        Ok(())
    }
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
