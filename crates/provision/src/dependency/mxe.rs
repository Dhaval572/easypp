//! MXE owns its package graph and shares one SDK across projects.
use easypp_core::{cross::Target, generated, options::Options};
use std::path::PathBuf;

pub(super) fn markers(target: &Target, specs: &[String]) -> Vec<PathBuf> {
    let dir = target.sysroot.as_ref().unwrap().join("installed");
    specs.iter().map(|name| dir.join(name)).collect()
}

pub(super) fn install(opts: &Options, specs: &[String]) -> Result<(), String> {
    let target = opts.cross.as_ref().unwrap();
    if markers(target, specs).iter().all(|p| p.is_file()) {
        return Ok(());
    }
    let root = target.mxe.as_ref().unwrap().checkout.as_ref()
        .ok_or("Set MXE_ROOT to the MXE checkout to build missing packages, or prepare the selected SDK separately.")?;
    let lock = generated::open_lockfile(&root.join(".easypp-mxe.lock"))
        .map_err(|e| format!("cannot open MXE lock: {e}"))?;
    lock.lock().map_err(|e| format!("cannot lock MXE: {e}"))?;
    let markers = markers(target, specs);
    if markers.iter().all(|p| p.is_file()) {
        return Ok(());
    }
    // Only request qualified package targets, never arbitrary Make goals.
    let status = opts
        .build_command("make")
        .current_dir(root)
        .arg(format!("MXE_TARGETS={}", target.triple))
        .arg(format!("JOBS={}", opts.jobs))
        .arg("--")
        .args(specs.iter().map(|s| format!("{s}~{}", target.triple)))
        .status()
        .map_err(|e| format!("cannot run MXE make: {e}"))?;
    if !status.success() {
        return Err(format!("MXE installation failed ({status})"));
    }
    if let Some(path) = markers.iter().find(|p| !p.is_file()) {
        return Err(format!("MXE did not install {}", path.display()));
    }
    Ok(())
}
