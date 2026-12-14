use super::DependencyManager;
use easypp_core::{generated, layout::BUILD_DIR, options::Options, process};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

pub(super) struct Vcpkg;
pub(super) struct Spack;

impl DependencyManager for Vcpkg {
    fn manifest(&self) -> &'static str {
        "vcpkg.json"
    }

    fn metadata_dirs(&self, root: &Path, opts: &Options) -> Result<Vec<PathBuf>, String> {
        Ok(vcpkg_metadata_dirs(root, &triplet()?, opts.release))
    }

    fn ready(&self, root: &Path, _: &Options) -> Result<bool, String> {
        let selection = triplet()?;
        vcpkg_current(root, &selection)
    }

    fn install(
        &self,
        root: &Path,
        _: &Options,
        packages: &[String],
        flags: &[String],
    ) -> Result<(), String> {
        check_install("vcpkg", self.manifest(), root, packages, flags)?;
        let program = process::executable_in_path("vcpkg")
            .or_else(|| {
                std::env::var_os("VCPKG_ROOT")
                    .map(PathBuf::from)
                    .map(|dir| dir.join(format!("vcpkg{}", std::env::consts::EXE_SUFFIX)))
                    .filter(|file| file.is_file())
            })
            .ok_or("vcpkg is required. Put it on PATH or set VCPKG_ROOT.")?;
        let selection = triplet()?;
        let install_root = vcpkg_install_root(root);
        generated::ensure_directory(&install_root)
            .map_err(|e| format!("cannot prepare {}: {e}", install_root.display()))?;
        let inputs = [self.manifest(), "vcpkg-configuration.json"];
        let before = read_inputs(root, &inputs)?;
        let state = stamp(root, "vcpkg");
        invalidate(&state)?;
        run(
            Command::new(program)
                .current_dir(root)
                .arg("install")
                .arg(format!("--triplet={selection}"))
                .arg(path_option("--x-install-root=", &install_root)),
            "vcpkg",
        )?;
        let installed = vcpkg_snapshot(root, &selection)?;
        record_install(root, &inputs, before, &state, installed)
    }
}

impl DependencyManager for Spack {
    fn manifest(&self) -> &'static str {
        "spack.yaml"
    }

    fn metadata_dirs(&self, root: &Path, _: &Options) -> Result<Vec<PathBuf>, String> {
        let view = spack_view(root);
        Ok(["lib/pkgconfig", "lib64/pkgconfig", "share/pkgconfig"]
            .map(|suffix| view.join(suffix))
            .into())
    }

    fn ready(&self, root: &Path, opts: &Options) -> Result<bool, String> {
        let Some(record) = read(&stamp(root, "spack"))? else {
            return Ok(false);
        };
        Ok(record == spack_snapshot(root, &self.metadata_dirs(root, opts)?)?.as_bytes())
    }

    fn install(
        &self,
        root: &Path,
        opts: &Options,
        packages: &[String],
        flags: &[String],
    ) -> Result<(), String> {
        check_install("Spack", self.manifest(), root, packages, flags)?;
        let program =
            process::executable_in_path("spack").ok_or("Spack is required. Put spack on PATH.")?;
        let inputs = [self.manifest()];
        let before = read_inputs(root, &inputs)?;
        let state = stamp(root, "spack");
        invalidate(&state)?;
        run(
            Command::new(&program)
                .current_dir(root)
                .args(["-e", ".", "install", "-j"])
                .arg(opts.jobs.to_string()),
            "Spack",
        )?;
        if !spack_view(root).is_dir() && !spack_is_empty(&program, root)? {
            return Err("Spack did not produce .spack-env/view. Enable the default view in spack.yaml (view: true).".into());
        }
        let installed = spack_snapshot(root, &self.metadata_dirs(root, opts)?)?;
        record_install(root, &inputs, before, &state, installed)
    }
}

fn vcpkg_install_root(root: &Path) -> PathBuf {
    root.join(BUILD_DIR).join("vcpkg")
}

fn vcpkg_metadata_dirs(root: &Path, triplet: &str, release: bool) -> Vec<PathBuf> {
    let prefix = vcpkg_install_root(root).join(triplet);
    let variant = if release {
        prefix.clone()
    } else {
        prefix.join("debug")
    };
    let mut dirs = vec![
        variant.join("lib/pkgconfig"),
        variant.join("share/pkgconfig"),
    ];
    if !release {
        dirs.push(prefix.join("share/pkgconfig"));
    }
    dirs
}

fn vcpkg_snapshot(root: &Path, triplet: &str) -> Result<String, String> {
    let mut dirs = vcpkg_metadata_dirs(root, triplet, true);
    dirs.extend(vcpkg_metadata_dirs(root, triplet, false));
    snapshot(
        root,
        &[
            "vcpkg.json",
            "vcpkg-configuration.json",
            "build/vcpkg/vcpkg/status",
        ],
        &dirs,
        triplet,
    )
}

fn vcpkg_current(root: &Path, triplet: &str) -> Result<bool, String> {
    let Some(record) = read(&stamp(root, "vcpkg"))? else {
        return Ok(false);
    };
    Ok(record == vcpkg_snapshot(root, triplet)?.as_bytes())
}

fn spack_view(root: &Path) -> PathBuf {
    root.join(".spack-env/view")
}

fn spack_snapshot(root: &Path, dirs: &[PathBuf]) -> Result<String, String> {
    let view = if spack_view(root).is_dir() {
        "view"
    } else {
        "empty"
    };
    snapshot(root, &["spack.yaml", "spack.lock"], dirs, view)
}

fn spack_is_empty(program: &Path, root: &Path) -> Result<bool, String> {
    let output = Command::new(program)
        .current_dir(root)
        .args(["-e", ".", "find", "--json"])
        .output()
        .map_err(|e| format!("cannot query the Spack environment: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "cannot query the Spack environment: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let packages: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout)
        .map_err(|e| format!("cannot read Spack's installed package list: {e}"))?;
    Ok(packages.is_empty())
}

fn triplet() -> Result<String, String> {
    let value = match std::env::var("VCPKG_DEFAULT_TRIPLET") {
        Ok(value) => value,
        Err(std::env::VarError::NotPresent) => match (std::env::consts::ARCH, std::env::consts::OS)
        {
            ("x86_64", "linux") => "x64-linux",
            ("aarch64", "linux") => "arm64-linux",
            ("x86_64", "macos") => "x64-osx",
            ("aarch64", "macos") => "arm64-osx",
            _ => {
                return Err(
                    "Set VCPKG_DEFAULT_TRIPLET to a triplet supported by your compiler.".into(),
                );
            }
        }
        .into(),
        Err(error) => return Err(format!("invalid VCPKG_DEFAULT_TRIPLET: {error}")),
    };
    if value.is_empty()
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err("VCPKG_DEFAULT_TRIPLET must be a single triplet name".into());
    }
    Ok(value)
}

fn path_option(option: &str, path: &Path) -> std::ffi::OsString {
    let mut argument = std::ffi::OsString::from(option);
    argument.push(path);
    argument
}

fn check_install(
    name: &str,
    manifest: &str,
    root: &Path,
    packages: &[String],
    flags: &[String],
) -> Result<(), String> {
    if !packages.is_empty() || !flags.is_empty() {
        return Err(format!(
            "Edit {manifest} to change {name} dependencies, then run easypp deps install. Conan-specific arguments are unavailable."
        ));
    }
    if !root.join(manifest).is_file() {
        return Err(format!("{name} requires {manifest} in the project root"));
    }
    if !process::in_path("pkg-config") {
        return Err(format!("{name} dependencies require pkg-config"));
    }
    Ok(())
}

fn run(command: &mut Command, name: &str) -> Result<(), String> {
    let status = command
        .status()
        .map_err(|e| format!("cannot run {name}: {e}"))?;
    if !status.success() {
        return Err(format!("{name} install failed ({status})"));
    }
    Ok(())
}

fn stamp(root: &Path, key: &str) -> PathBuf {
    root.join(BUILD_DIR)
        .join("deps")
        .join(format!("{key}.json"))
}

fn read(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("cannot read {}: {error}", path.display())),
    }
}

fn read_inputs(root: &Path, inputs: &[&str]) -> Result<Vec<Option<Vec<u8>>>, String> {
    inputs.iter().map(|name| read(&root.join(name))).collect()
}

fn snapshot(
    root: &Path,
    inputs: &[&str],
    dirs: &[PathBuf],
    selector: &str,
) -> Result<String, String> {
    let inputs = read_inputs(root, inputs)?;
    let metadata: std::collections::BTreeSet<_> = dirs
        .iter()
        .flat_map(|dir| super::pc_files(dir))
        .map(|path| path.as_os_str().as_encoded_bytes().to_vec())
        .collect();
    Ok(
        serde_json::json!({ "inputs": inputs, "selector": selector, "metadata": metadata })
            .to_string(),
    )
}

fn invalidate(path: &Path) -> Result<(), String> {
    generated::ensure_directory(path.parent().unwrap())
        .map_err(|e| format!("cannot prepare dependency state: {e}"))?;
    match generated::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("cannot clear {}: {e}", path.display())),
    }
}

fn record_install(
    root: &Path,
    inputs: &[&str],
    before: Vec<Option<Vec<u8>>>,
    path: &Path,
    snapshot: String,
) -> Result<(), String> {
    if read_inputs(root, inputs)? != before {
        return Err(
            "Dependency inputs changed during installation. Run easypp deps install again.".into(),
        );
    }
    generated::write_if_changed(path, &snapshot)
        .map_err(|e| format!("cannot record {}: {e}", path.display()))?;
    Ok(())
}
