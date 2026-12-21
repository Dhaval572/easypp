//! ABI options have to agree even when the SDK that supplied them is private.
use super::{Discovery, Library};
use easypp_core::{project_config, source::Lang, toolchain};
use easypp_deps::system::{SysDep, System};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

// These exact spellings also appear in generated CMake targets and .pc files.
const OPTIONS: &[(&str, &[&str])] = &[
    ("enum size", &["-fshort-enums", "-fno-short-enums"]),
    ("wchar_t size", &["-fshort-wchar", "-fno-short-wchar"]),
    (
        "struct packing",
        &[
            "-fpack-struct",
            "-fno-pack-struct",
            "-fpack-struct=1",
            "-fpack-struct=2",
            "-fpack-struct=4",
            "-fpack-struct=8",
            "-fpack-struct=16",
        ],
    ),
    (
        "libstdc++ ABI",
        &["-D_GLIBCXX_USE_CXX11_ABI=0", "-D_GLIBCXX_USE_CXX11_ABI=1"],
    ),
];

fn option(flag: &str) -> Option<&'static str> {
    OPTIONS
        .iter()
        .find_map(|(key, flags)| flags.contains(&flag).then_some(*key))
}

/// Keep installed consumer checks in sync with native discovery.
pub fn recognized_abi_flags() -> impl Iterator<Item = &'static str> {
    OPTIONS.iter().flat_map(|(_, flags)| flags.iter().copied())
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
    fn check(&self, key: &str, flag: &str, origin: &str) -> Result<(), String> {
        if let Some((previous, provider)) = self.0.get(key)
            && previous != flag
        {
            return Err(format!(
                "incompatible ABI settings for {key}: {provider} uses {previous}, but {origin} uses {flag}"
            ));
        }
        Ok(())
    }

    fn check_overrides<'a>(
        &self,
        flags: impl IntoIterator<Item = &'a String>,
        origin: &str,
    ) -> Result<(), String> {
        let flags: Vec<_> = flags.into_iter().cloned().collect();
        let expanded = toolchain::expanded_compile_flags(&flags);
        let mut flags = expanded.iter();
        while let Some(flag) = flags.next() {
            let joined;
            let flag = match flag.as_str() {
                "-D" | "-U" => {
                    let Some(value) = flags.next() else { break };
                    joined = format!("{flag}{value}");
                    joined.as_str()
                }
                other => other,
            };
            // A bare definition means 1. Undefining the macro delegates the ABI
            // choice to the local libstdc++ headers, invalidating the guarantee.
            let flag = match flag {
                "-D_GLIBCXX_USE_CXX11_ABI" => "-D_GLIBCXX_USE_CXX11_ABI=1",
                "-U_GLIBCXX_USE_CXX11_ABI" => {
                    self.check("libstdc++ ABI", flag, origin)?;
                    continue;
                }
                other => other,
            };
            if let Some(key) = option(flag) {
                self.check(key, flag, origin)?;
            }
        }
        Ok(())
    }

    fn add(&mut self, flag: &str, origin: &str) -> Result<(), String> {
        let Some(key) = option(flag) else {
            return Ok(());
        };
        self.check(key, flag, origin)?;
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
            abi.check_overrides(
                toolchain::driver(self.opts, lang).args(),
                "compiler arguments",
            )?;
            if self.opts.cross.is_none() {
                abi.check_overrides(toolchain::compile_flags(lang), "environment")?;
            }
        }
        for source in sources {
            abi.check_overrides(
                project_config::compile_options(&self.config.compile, source),
                &source.display().to_string(),
            )?;
        }
        Ok(abi.0.into_values().map(|(flag, _)| flag).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn libstdcxx_overrides_respect_split_arguments_and_macro_defaults() {
        let mut abi = Requirements::default();
        abi.add("-D_GLIBCXX_USE_CXX11_ABI=1", "sdk").unwrap();
        let check = |flags: &[&str]| {
            let args = flags.iter().map(|s| s.to_string()).collect::<Vec<_>>();
            abi.check_overrides(&args, "environment")
        };
        check(&["-D", "_GLIBCXX_USE_CXX11_ABI", "-UUNRELATED"]).unwrap();
        check(&["-D_GLIBCXX_USE_CXX11_ABI=1"]).unwrap();
        check(&["-Wp,-D,_GLIBCXX_USE_CXX11_ABI=1"]).unwrap();
        for args in [
            &["-D", "_GLIBCXX_USE_CXX11_ABI=0"][..],
            &["-U", "_GLIBCXX_USE_CXX11_ABI"],
            &["-U_GLIBCXX_USE_CXX11_ABI"],
            &["-Wp,-U_GLIBCXX_USE_CXX11_ABI"],
            &["-Wp,-D,_GLIBCXX_USE_CXX11_ABI=0"],
            &[
                "-Xpreprocessor",
                "-U",
                "-Xpreprocessor",
                "_GLIBCXX_USE_CXX11_ABI",
            ],
        ] {
            let error = check(args).unwrap_err();
            assert!(
                error.contains("sdk") && error.contains("environment"),
                "{error}"
            );
        }
    }
}
