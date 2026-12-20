//! ABI options have to agree even when the SDK that supplied them is private.
use super::{Discovery, Library};
use easypp_core::{project_config, source::Lang, toolchain};
use easypp_deps::system::{SysDep, System};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

/// Only accept known spellings and values. These flags also appear verbatim
/// in generated CMake targets and pkg-config files.
fn option(flag: &str) -> Option<&'static str> {
    match flag {
        "-fshort-enums" | "-fno-short-enums" => Some("enum size"),
        "-fshort-wchar" | "-fno-short-wchar" => Some("wchar_t size"),
        "-fpack-struct" | "-fno-pack-struct" => Some("struct packing"),
        "-D_GLIBCXX_USE_CXX11_ABI=0" | "-D_GLIBCXX_USE_CXX11_ABI=1" => Some("libstdc++ ABI"),
        _ => flag
            .strip_prefix("-fpack-struct=")
            .filter(|n| matches!(*n, "1" | "2" | "4" | "8" | "16"))
            .map(|_| "struct packing"),
    }
}

/// Keep the declared ABI settings with the package that supplied them.
/// A CMake consumer may find a different installation of the same package.
pub(super) fn package_flags<'a>(
    system: &System,
    deps: impl Iterator<Item = &'a SysDep>,
) -> BTreeMap<String, Vec<String>> {
    let mut packages = BTreeMap::new();
    for dep in deps.collect::<BTreeSet<_>>() {
        if let SysDep::Pkg(name) = dep {
            let mut flags = system.compile_flags(&BTreeSet::from([dep.clone()]));
            flags.retain(|flag| option(flag).is_some());
            if !flags.is_empty() {
                packages.insert(name.clone(), flags);
            }
        }
    }
    packages
}

#[derive(Default)]
struct Requirements(BTreeMap<&'static str, (String, String)>);

impl Requirements {
    fn check(&self, flag: &str, origin: &str) -> Result<(), String> {
        if let Some(key) = option(flag)
            && let Some((previous, provider)) = self.0.get(key)
            && previous != flag
        {
            return Err(format!(
                "incompatible ABI settings for {key}: {provider} uses {previous}, but {origin} uses {flag}"
            ));
        }
        Ok(())
    }

    fn add(&mut self, flag: &str, origin: &str) -> Result<(), String> {
        let Some(key) = option(flag) else {
            return Ok(());
        };
        self.check(flag, origin)?;
        self.0
            .entry(key)
            .or_insert_with(|| (flag.to_owned(), origin.to_owned()));
        Ok(())
    }
}

impl Discovery<'_> {
    pub(super) fn abi_flags(
        &self,
        sources: &[PathBuf],
        deps: &[SysDep],
        libraries: &[String],
        libs: &BTreeMap<String, Library>,
        packages: &BTreeMap<String, Vec<String>>,
    ) -> Result<Vec<String>, String> {
        let mut abi = Requirements::default();
        for name in libraries {
            for flag in &libs[name].abi_flags {
                abi.add(flag, name)?;
            }
        }
        for dep in deps {
            if let SysDep::Pkg(name) = dep
                && let Some(flags) = packages.get(name)
            {
                for flag in flags {
                    abi.add(flag, &dep.label())?;
                }
            }
        }
        // Environment and file-specific options can override package flags.
        // Check them for conflicts without turning arbitrary local flags into
        // new interface requirements.
        if abi.0.is_empty() {
            return Ok(Vec::new());
        }
        for lang in [Lang::C, Lang::Cpp] {
            if !sources.iter().any(|src| Lang::of(src) == Some(lang)) {
                continue;
            }
            for flag in toolchain::driver(self.opts, lang).args() {
                abi.check(flag, "compiler arguments")?;
            }
            if self.opts.cross.is_none() {
                for flag in toolchain::compile_flags(lang) {
                    abi.check(flag, "environment")?;
                }
            }
        }
        for source in sources {
            for flag in project_config::compile_options(&self.config.compile, source) {
                abi.check(flag, &source.display().to_string())?;
            }
        }
        Ok(abi.0.into_values().map(|(flag, _)| flag).collect())
    }
}
