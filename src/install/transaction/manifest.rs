//! Ownership records for the files installed into one prefix.

use super::{Identity, READ_FILE, file_stat};
use rustix::fs::{FileType, Mode, Stat, fstat, openat};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::os::fd::OwnedFd;

pub(super) const NAME: &str = ".easypp-installed.json";

#[derive(Deserialize, Serialize, Default)]
pub(super) struct Manifest {
    pub(super) files: Vec<Installed>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Installed {
    pub(super) project: Vec<u8>,
    pub(super) path: Vec<u8>,
    pub(super) signature: Signature,
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
pub(in crate::install) struct Signature {
    digest: [u8; 32],
    mode: u32,
    owner: u32,
}

impl Manifest {
    pub(super) fn read(root: &File, owner: u32) -> io::Result<Option<(Self, Option<Identity>)>> {
        let Some(stat) = file_stat(root, OsStr::new(NAME))? else {
            return Ok(Some((Self::default(), None)));
        };
        let validate = |stat: &Stat| {
            if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile
                || stat.st_mode & 0o077 != 0
                || stat.st_nlink != 1
            {
                return Err(io::Error::other(
                    "installation manifest must be a private regular file",
                ));
            }
            Ok(())
        };
        validate(&stat)?;
        if stat.st_uid != owner {
            return Ok(None);
        }
        let file = File::from(openat(root, NAME, READ_FILE, Mode::empty())?);
        let opened = fstat(&file)?;
        validate(&opened)?;
        let identity = Identity::from(stat);
        if Identity::from(opened) != identity || opened.st_uid != owner {
            return Err(io::Error::other(
                "installation manifest changed while opening it",
            ));
        }
        Ok(Some((
            serde_json::from_reader(BufReader::new(file))?,
            Some(identity),
        )))
    }

    pub(super) fn record(&mut self, project: &[u8], path: &[u8], signature: Signature) {
        self.files.retain(|file| file.path != path);
        self.files.push(Installed {
            project: project.to_vec(),
            path: path.to_vec(),
            signature,
        });
    }
}

impl Signature {
    pub(super) fn read(dir: &OwnedFd, name: &OsStr, stat: Stat) -> io::Result<Option<Self>> {
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
            return Ok(None);
        }
        let mut file = File::from(openat(dir, name, READ_FILE, Mode::empty())?);
        let fingerprint = |s: Stat| {
            (
                Identity::from(s),
                s.st_size,
                s.st_mtime,
                s.st_mtime_nsec,
                s.st_ctime,
                s.st_ctime_nsec,
                s.st_mode,
                s.st_uid,
            )
        };
        let expected = fingerprint(stat);
        if fingerprint(fstat(&file)?) != expected {
            return Ok(None);
        }
        let mut digest = Sha256::new();
        io::copy(&mut file.by_ref().take(stat.st_size as u64), &mut digest)?;
        Ok((fingerprint(fstat(&file)?) == expected).then(|| Self {
            digest: digest.finalize().into(),
            mode: stat.st_mode,
            owner: stat.st_uid,
        }))
    }
}
