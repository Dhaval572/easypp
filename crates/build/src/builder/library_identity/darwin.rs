//! Mach-O install names can be absolute, @rpath or @loader_path relative.
//! The leaf carries the library identity across SDK relocation.

use super::Names;
use object::read::macho::{FatArch, MachHeader, MachOFatFile};
use object::{Endianness, FileKind, ReadCache, ReadRef, macho};
use std::fs::File;

pub(super) fn entries(
    data: &ReadCache<File>,
    kind: FileKind,
    names: Names,
) -> object::Result<Vec<String>> {
    match kind {
        FileKind::MachOFat32 => universal::<macho::FatArch32>(data, names),
        FileKind::MachOFat64 => universal::<macho::FatArch64>(data, names),
        _ => thin(data, kind, names),
    }
}

fn universal<F: FatArch>(data: &ReadCache<File>, names: Names) -> object::Result<Vec<String>> {
    let mut result = Vec::new();
    for arch in MachOFatFile::<F>::parse(data)?.arches() {
        let (offset, size) = arch.file_range();
        let slice = data.range(offset, size);
        result.extend(thin(slice, FileKind::parse(slice)?, names)?);
    }
    Ok(result)
}

fn thin<'a>(data: impl ReadRef<'a>, kind: FileKind, names: Names) -> object::Result<Vec<String>> {
    match kind {
        FileKind::MachO32 => commands::<macho::MachHeader32<Endianness>>(data, names),
        FileKind::MachO64 => commands::<macho::MachHeader64<Endianness>>(data, names),
        _ => Ok(Vec::new()),
    }
}

fn commands<'a, H: MachHeader>(
    data: impl ReadRef<'a>,
    names: Names,
) -> object::Result<Vec<String>> {
    let header = H::parse(data, 0)?;
    let endian = header.endian()?;
    let mut commands = header.load_commands(endian, data, 0)?;
    let mut result = Vec::new();
    while let Some(command) = commands.next()? {
        let dylib = match names {
            Names::Imports => command.dylib()?,
            Names::Identity if command.cmd() == macho::LC_ID_DYLIB => Some(command.data()?),
            _ => None,
        };
        if let Some(dylib) = dylib
            && let Ok(path) = std::str::from_utf8(command.string(endian, dylib.dylib.name)?)
            && let Some(name) = path.rsplit('/').next()
        {
            result.push(name.to_owned());
        }
    }
    Ok(result)
}
