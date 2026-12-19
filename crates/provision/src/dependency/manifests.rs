use super::ProviderDirs;
use easypp_core::{generated, options::Options, process};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

pub(super) const VCPKG: &str = "vcpkg.json";
pub(super) const SPACK: &str = "spack.yaml";
const SPACK_LOCK: &str = "spack.lock";
const VCPKG_CONFIG: &str = "vcpkg-configuration.json";
const VCPKG_STATUS: &str = "vcpkg/status";
// deps/vcpkg.json belongs to the generated manifest for inline packages.
const VCPKG_STATE: &str = "deps/vcpkg-installed.json";
const SPACK_STATE: &str = "deps/spack.json";

pub fn vcpkg_program() -> Option<PathBuf> {
    process::executable_in_path("vcpkg").or_else(|| {
        std::env::var_os("VCPKG_ROOT")
            .map(PathBuf::from)
            .map(|dir| dir.join(format!("vcpkg{}", std::env::consts::EXE_SUFFIX)))
            .filter(|file| file.is_file())
    })
}

pub(super) fn vcpkg_dirs(dirs: &ProviderDirs, release: bool) -> Result<Vec<PathBuf>, String> {
    let [lib, debug_lib, debug_share, share] = vcpkg_metadata_dirs(dirs, &triplet()?);
    Ok(if release {
        vec![lib, share]
    } else {
        vec![debug_lib, debug_share, share]
    })
}

pub(super) fn install_vcpkg(
    dirs: &ProviderDirs,
    opts: &Options,
    packages: &[String],
    flags: &[String],
) -> Result<(), String> {
    let root = &dirs.manifests;
    check_install("vcpkg", VCPKG, root, packages, flags)?;
    let program = vcpkg_program().ok_or("vcpkg is required. Put it on PATH or set VCPKG_ROOT.")?;
    let selection = triplet()?;
    let install_root = vcpkg_install_root(dirs);
    generated::ensure_directory(&install_root)
        .map_err(|e| format!("cannot prepare {}: {e}", install_root.display()))?;
    install(
        dirs,
        "vcpkg",
        VCPKG_STATE,
        &[VCPKG, VCPKG_CONFIG],
        opts.build_command(program)
            .arg("install")
            .arg(format!("--triplet={selection}"))
            .arg(path_option("--x-install-root=", &install_root)),
        || vcpkg_snapshot(dirs, &selection),
    )
}

pub(super) fn spack_dirs(root: &Path) -> Vec<PathBuf> {
    let view = spack_view(root);
    ["lib/pkgconfig", "lib64/pkgconfig", "share/pkgconfig"]
        .map(|suffix| view.join(suffix))
        .into()
}

pub(super) fn spack_current(dirs: &ProviderDirs, request: Option<&str>) -> Result<bool, String> {
    let Some(record) = read(&dirs.build.join(SPACK_STATE))? else {
        return Ok(false);
    };
    Ok(record == spack_snapshot(&dirs.manifests, request)?.as_bytes())
}

pub(super) fn install_spack(
    dirs: &ProviderDirs,
    opts: &Options,
    packages: &[String],
    flags: &[String],
    request: Option<&str>,
) -> Result<(), String> {
    let root = &dirs.manifests;
    check_install("Spack", SPACK, root, packages, flags)?;
    let program =
        process::executable_in_path("spack").ok_or("Spack is required. Put spack on PATH.")?;
    install(
        dirs,
        "Spack",
        SPACK_STATE,
        // Spack can add detected compilers to a generated environment.
        // Track the original specs and the resulting file separately.
        if request.is_some() { &[] } else { &[SPACK] },
        opts.build_command(&program)
            .args(["-e", ".", "install", "-j"])
            .arg(opts.jobs.to_string()),
        || {
            if !spack_view(root).is_dir() && !spack_is_empty(&program, root, opts)? {
                return Err("Spack did not produce .spack-env/view. Enable the default view in spack.yaml (view: true).".into());
            }
            spack_snapshot(root, request)
        },
    )
}

fn vcpkg_install_root(dirs: &ProviderDirs) -> PathBuf {
    dirs.build.join("vcpkg")
}

fn vcpkg_metadata_dirs(dirs: &ProviderDirs, triplet: &str) -> [PathBuf; 4] {
    let prefix = vcpkg_install_root(dirs).join(triplet);
    [
        "lib/pkgconfig",
        "debug/lib/pkgconfig",
        "debug/share/pkgconfig",
        "share/pkgconfig",
    ]
    .map(|dir| prefix.join(dir))
}

fn vcpkg_snapshot(dirs: &ProviderDirs, triplet: &str) -> Result<String, String> {
    let root = &dirs.manifests;
    let mut inputs = read_inputs(root, &[VCPKG, VCPKG_CONFIG])?;
    inputs.push(read(&vcpkg_install_root(dirs).join(VCPKG_STATUS))?);
    Ok(snapshot(
        inputs,
        &vcpkg_metadata_dirs(dirs, triplet),
        triplet,
    ))
}

pub(super) fn vcpkg_current(dirs: &ProviderDirs) -> Result<bool, String> {
    let selection = triplet()?;
    let Some(record) = read(&dirs.build.join(VCPKG_STATE))? else {
        return Ok(false);
    };
    Ok(record == vcpkg_snapshot(dirs, &selection)?.as_bytes())
}

fn spack_view(root: &Path) -> PathBuf {
    root.join(".spack-env/view")
}

fn spack_snapshot(root: &Path, request: Option<&str>) -> Result<String, String> {
    let view = if spack_view(root).is_dir() {
        "view"
    } else {
        "empty"
    };
    Ok(snapshot(
        read_inputs(root, &[SPACK, SPACK_LOCK])?,
        &spack_dirs(root),
        &format!("{view}{}", request.unwrap_or_default()),
    ))
}

fn spack_is_empty(program: &Path, root: &Path, opts: &Options) -> Result<bool, String> {
    let output = opts
        .build_command(program)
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

pub(super) fn watch_vcpkg(dirs: &ProviderDirs) -> [PathBuf; 3] {
    let root = &dirs.manifests;
    [
        dirs.build.join(VCPKG_STATE),
        root.join(VCPKG_CONFIG),
        vcpkg_install_root(dirs).join(VCPKG_STATUS),
    ]
}

pub(super) fn watch_spack(dirs: &ProviderDirs) -> [PathBuf; 3] {
    let root = &dirs.manifests;
    [
        dirs.build.join(SPACK_STATE),
        root.join(SPACK_LOCK),
        spack_view(root),
    ]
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

fn snapshot(inputs: Vec<Option<Vec<u8>>>, dirs: &[PathBuf], selector: &str) -> String {
    let metadata: std::collections::BTreeSet<_> = dirs
        .iter()
        .flat_map(|dir| super::pc_files(dir))
        .map(|path| path.as_os_str().as_encoded_bytes().to_vec())
        .collect();
    serde_json::json!({ "inputs": inputs, "selector": selector, "metadata": metadata }).to_string()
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

fn install(
    dirs: &ProviderDirs,
    name: &str,
    state: &str,
    inputs: &[&str],
    command: &mut Command,
    snapshot: impl FnOnce() -> Result<String, String>,
) -> Result<(), String> {
    let root = &dirs.manifests;
    let before = read_inputs(root, inputs)?;
    let path = dirs.build.join(state);
    invalidate(&path)?;
    let status = command
        .current_dir(root)
        .status()
        .map_err(|e| format!("cannot run {name}: {e}"))?;
    if !status.success() {
        return Err(format!("{name} install failed ({status})"));
    }
    let snapshot = snapshot()?;
    if read_inputs(root, inputs)? != before {
        return Err(
            "Dependency inputs changed during installation. Run easypp deps install again.".into(),
        );
    }
    generated::write_if_changed(&path, &snapshot)
        .map_err(|e| format!("cannot record {}: {e}", path.display()))?;
    Ok(())
}
