//! ABI options have to agree even when the SDK that supplied them is private.
use super::{Discovery, Library};
use easypp_core::{project_config, source::Lang, toolchain};
use easypp_deps::system::{SysDep, System};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

// Undefining the macro delegates the ABI choice to the local libstdc++ headers.
// Check for conflicts, but do not undefine a downstream client's macro.
const UNDEFINE_ABI: &str = "-U_GLIBCXX_USE_CXX11_ABI";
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
        &[
            "-D_GLIBCXX_USE_CXX11_ABI=0",
            "-D_GLIBCXX_USE_CXX11_ABI=1",
            UNDEFINE_ABI,
        ],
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

/// Extract the same canonical options from SDK declarations and local overrides.
/// Keep the original arguments for compilation, including unrelated -Wp flags.
fn abi_options(flags: &[String]) -> Vec<String> {
    let expanded = toolchain::expanded_compile_flags(flags);
    let mut args = expanded.iter().map(String::as_str);
    let mut options = Vec::new();
    while let Some(mut arg) = args.next() {
        let joined;
        if matches!(arg, "-D" | "-U") {
            let Some(value) = args.next() else { break };
            joined = format!("{arg}{value}");
            arg = &joined;
        }
        if arg == "-D_GLIBCXX_USE_CXX11_ABI" {
            arg = "-D_GLIBCXX_USE_CXX11_ABI=1";
        }
        if option(arg).is_some() {
            options.push(arg.to_owned());
        }
    }
    options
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
            let flags = system.compile_flags(&BTreeSet::from([dep.clone()]));
            let flags = abi_options(&flags);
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
        for flag in abi_options(&flags) {
            if let Some(key) = option(&flag) {
                self.check(key, &flag, origin)?;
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
        Ok(abi
            .0
            .into_values()
            .map(|(flag, _)| flag)
            .filter(|flag| flag != UNDEFINE_ABI)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_options_keep_only_the_abi_definition_from_forwarded_flags() {
        for flags in [
            &["-D", "_GLIBCXX_USE_CXX11_ABI"][..],
            &["-Wp,-DPRIVATE_SETTING=1,-D,_GLIBCXX_USE_CXX11_ABI=1"],
            &["-Xpreprocessor", "-D_GLIBCXX_USE_CXX11_ABI=1"],
        ] {
            let args = flags.iter().map(|s| s.to_string()).collect::<Vec<_>>();
            assert_eq!(abi_options(&args), ["-D_GLIBCXX_USE_CXX11_ABI=1"]);
        }
    }

    #[test]
    fn packing_options_that_differ_under_gcc_are_incompatible() {
        // With GCC, -fpack-struct ignores #pragma pack while =1 respects it.
        let mut abi = Requirements::default();
        abi.add("-fpack-struct", "sdk").unwrap();
        let error = abi.add("-fpack-struct=1", "other").unwrap_err();
        assert!(error.contains("struct packing"), "{error}");
    }

    #[test]
    fn package_cannot_cancel_its_own_abi_requirement() {
        let flags = [
            "-D_GLIBCXX_USE_CXX11_ABI=0",
            "-Wp,-U,_GLIBCXX_USE_CXX11_ABI",
        ];
        let mut abi = Requirements::default();
        let error = abi_options(&flags.map(str::to_owned))
            .iter()
            .try_for_each(|flag| abi.add(flag, "sdk"))
            .unwrap_err();
        assert!(
            error.contains("sdk") && error.contains(UNDEFINE_ABI),
            "{error}"
        );
    }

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
