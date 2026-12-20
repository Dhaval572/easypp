//! Inspect Mach-O load commands without running the binary. Installation
//! needs full paths, while the SDK identity check compares only leaf names.

use super::Names;
use easypp_core::generated;
use object::read::macho::{FatArch, MachHeader, MachOFatFile};
use object::{Endianness, FileKind, ReadCache, ReadRef, macho};
use std::fs::File;
use std::path::{Path, PathBuf};

#[derive(Default)]
pub struct MachOPaths {
    pub imports: Vec<PathBuf>,
    pub ids: Vec<PathBuf>,
    pub rpaths: Vec<PathBuf>,
}

impl MachOPaths {
    pub fn read(path: &Path) -> Result<Self, String> {
        let file = generated::open_regular(path)
            .map_err(|error| format!("cannot open {}: {error}", path.display()))?;
        let data = ReadCache::new(file);
        FileKind::parse(&data)
            .and_then(|kind| Self::parse(&data, kind))
            .map_err(|error| format!("cannot inspect {}: {error}", path.display()))
    }

    fn parse(data: &ReadCache<File>, kind: FileKind) -> object::Result<Self> {
        let mut paths = Self::default();
        match kind {
            FileKind::MachOFat32 => paths.universal::<macho::FatArch32>(data)?,
            FileKind::MachOFat64 => paths.universal::<macho::FatArch64>(data)?,
            _ => paths.thin(data, kind)?,
        }
        Ok(paths)
    }

    fn universal<F: FatArch>(&mut self, data: &ReadCache<File>) -> object::Result<()> {
        for arch in MachOFatFile::<F>::parse(data)?.arches() {
            let (offset, size) = arch.file_range();
            let slice = data.range(offset, size);
            self.thin(slice, FileKind::parse(slice)?)?;
        }
        Ok(())
    }

    fn thin<'a>(&mut self, data: impl ReadRef<'a>, kind: FileKind) -> object::Result<()> {
        match kind {
            FileKind::MachO32 => self.commands::<macho::MachHeader32<Endianness>>(data),
            FileKind::MachO64 => self.commands::<macho::MachHeader64<Endianness>>(data),
            _ => Ok(()),
        }
    }

    fn commands<'a, H: MachHeader>(&mut self, data: impl ReadRef<'a>) -> object::Result<()> {
        let header = H::parse(data, 0)?;
        let endian = header.endian()?;
        let mut commands = header.load_commands(endian, data, 0)?;
        while let Some(command) = commands.next()? {
            let (list, offset) = match command.cmd() {
                macho::LC_RPATH => {
                    let rpath: &macho::RpathCommand<_> = command.data()?;
                    (&mut self.rpaths, rpath.path)
                }
                macho::LC_ID_DYLIB => {
                    let id: &macho::DylibCommand<_> = command.data()?;
                    (&mut self.ids, id.dylib.name)
                }
                _ => {
                    let Some(load) = command.dylib()? else {
                        continue;
                    };
                    (&mut self.imports, load.dylib.name)
                }
            };
            let bytes = command.string(endian, offset)?;
            #[cfg(unix)]
            let path =
                Path::new(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(bytes));
            #[cfg(windows)]
            let Ok(path) = std::str::from_utf8(bytes).map(Path::new) else {
                continue;
            };
            if !list.iter().any(|entry| entry == path) {
                list.push(path.to_owned());
            }
        }
        Ok(())
    }
}

pub(super) fn entries(
    data: &ReadCache<File>,
    kind: FileKind,
    names: Names,
) -> object::Result<Vec<String>> {
    let paths = MachOPaths::parse(data, kind)?;
    let names = match names {
        Names::Imports => paths.imports,
        Names::Identity => paths.ids,
    };
    Ok(names
        .iter()
        .filter_map(|p| Some(p.file_name()?.to_str()?.to_owned()))
        .collect())
}
