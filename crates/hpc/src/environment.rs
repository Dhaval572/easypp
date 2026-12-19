//! An isolated environment for probing Lmod changes before adopting them.

use std::collections::BTreeMap;
use std::env;
use std::ffi::{OsStr, OsString};
use std::os::unix::{ffi::OsStrExt, process::CommandExt};
use std::path::Path;
use std::process::Command;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Environment(BTreeMap<OsString, OsString>);

impl Environment {
    pub fn current() -> Self {
        Self(env::vars_os().collect())
    }

    pub fn get(&self, key: &str) -> Option<&OsStr> {
        self.0.get(OsStr::new(key)).map(OsString::as_os_str)
    }

    pub fn text(&self, key: &str) -> &str {
        self.get(key).and_then(OsStr::to_str).unwrap_or_default()
    }

    pub fn set(&mut self, key: &str, value: impl AsRef<OsStr>) {
        self.0.insert(key.into(), value.as_ref().to_owned());
    }

    pub fn loaded(&self) -> impl Iterator<Item = &str> {
        self.text("LOADEDMODULES")
            .split(':')
            .filter(|name| !name.is_empty())
    }

    pub fn lmod(&self) -> Option<OsString> {
        self.get("LMOD_CMD")
            .filter(|p| Path::new(p).is_absolute())
            .map(OsStr::to_owned)
    }

    pub fn command(&self, program: impl AsRef<OsStr>) -> Command {
        let mut command = Command::new(program);
        command.env_clear().envs(&self.0);
        command
    }

    pub fn use_first(self, lmod: &OsStr, path: &Path) -> Result<Self, String> {
        // A later entry still needs to move ahead of site packages with the same name.
        if self
            .get("MODULEPATH")
            .is_some_and(|paths| env::split_paths(paths).next().as_deref() == Some(path))
        {
            return Ok(self);
        }
        self.apply(lmod, [OsStr::new("use"), path.as_os_str()], false)
    }

    fn apply(
        &self,
        lmod: &OsStr,
        args: impl IntoIterator<Item = impl AsRef<OsStr>>,
        quiet: bool,
    ) -> Result<Self, String> {
        let args: Vec<OsString> = args
            .into_iter()
            .map(|arg| arg.as_ref().to_owned())
            .collect();
        let operation = args
            .iter()
            .map(|arg| arg.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ");
        let mut command = self.command("bash");
        command
            .env_remove("BASH_ENV")
            .args([
                "--noprofile",
                "--norc",
                "-c",
                include_str!("lmod-env.sh"),
                "easypp-lmod",
            ])
            .arg(lmod)
            .args(&args);
        let output = crate::progress::output(&mut command, &format!("Lmod to {operation}"))
            .map_err(|e| format!("cannot read Lmod environment: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "Lmod exited with {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        if !quiet && !output.stderr.is_empty() {
            eprint!("{}", String::from_utf8_lossy(&output.stderr));
        }
        let mut values = BTreeMap::new();
        for entry in output
            .stdout
            .strip_suffix(&[0])
            .ok_or("incomplete Lmod environment")?
            .split(|byte| *byte == 0)
        {
            let index = entry
                .iter()
                .position(|byte| *byte == b'=')
                .filter(|index| *index != 0)
                .ok_or("invalid entry in Lmod environment")?;
            values.insert(
                OsStr::from_bytes(&entry[..index]).to_owned(),
                OsStr::from_bytes(&entry[index + 1..]).to_owned(),
            );
        }
        let next = Self(values);
        if let Some(old) = self
            .loaded()
            .find(|old| !next.loaded().any(|name| name == *old))
        {
            return Err(format!("Lmod {operation} would unload active module {old}"));
        }
        Ok(next)
    }

    // A failed load can also mean a conflict or a broken modulefile. Only
    // Lmod's negative is-avail response justifies an EasyBuild dry run.
    pub fn missing(&self, lmod: &OsStr, name: &str) -> bool {
        crate::progress::output(
            self.command(lmod).args(["bash", "is-avail", name]),
            &format!("Lmod to check {name}"),
        )
        .is_ok_and(|out| {
            out.status.code() == Some(1)
                && out.stderr.is_empty()
                // Lmod may print module-table exports before the shell status.
                && out.stdout.trim_ascii().rsplit(|b| *b == b'\n').next() == Some(b"false")
        })
    }

    pub fn load(&self, lmod: &OsStr, names: &[&str], quiet: bool) -> Result<Self, String> {
        let args = std::iter::once("load").chain(names.iter().copied());
        let next = self.apply(lmod, args, quiet)?;
        for &name in names {
            if !next.loaded().any(|item| item == name) {
                return Err(format!("{name} is not active after Lmod load"));
            }
        }
        Ok(next)
    }

    pub fn reexec(&self, from: impl AsRef<Path>) -> Result<(), String> {
        let program = env::current_exe().map_err(|e| format!("cannot locate easypp: {e}"))?;
        let error = self
            .command(program)
            .current_dir(from)
            .args(env::args_os().skip(1))
            .exec();
        Err(format!("cannot prepare the HPC environment: {error}"))
    }
}
