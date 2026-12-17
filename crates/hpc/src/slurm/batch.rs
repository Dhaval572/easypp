//! Submit the normal Slurm run workflow from a login node.
use super::{Config, current_program};
use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::process::Command;

// Slurm spools the script. Keep all user inputs in argv, never shell source.
const SCRIPT: &str = r#"#!/bin/bash -l
set -e
: "${SLURM_JOB_ID:?missing Slurm job ID}"
cd -- "$1"
shift
exec "$@"
"#;

pub fn submit(root: &Path, cwd: &Path, args: &[OsString]) -> Result<u64, String> {
    let profile = Config::read(root)?
        .and_then(|config| config.slurm)
        .unwrap_or_default();
    let mut command = Command::new("sbatch");
    profile.resources(&mut command)?;
    let mut script = tempfile::NamedTempFile::new().map_err(|e| e.to_string())?;
    script
        .write_all(SCRIPT.as_bytes())
        .map_err(|e| e.to_string())?;
    let output = command
        .args([
            "--parsable",
            "--export=ALL",
            "--job-name=easypp",
            "--output=slurm-%j.out",
            "--chdir",
        ])
        .arg(root)
        .arg(script.path())
        .arg(cwd)
        .arg(current_program()?)
        .args(args)
        .stderr(std::process::Stdio::inherit())
        .output()
        .map_err(|e| format!("cannot run sbatch: {e}"))?;
    if !output.status.success() {
        return Err(format!("sbatch exited with {}", output.status));
    }
    let response = String::from_utf8_lossy(&output.stdout);
    response.trim().split(';').next().unwrap_or_default().parse()
        .map_err(|_| format!("sbatch succeeded but returned an unexpected job ID {response:?}. Check squeue before resubmitting."))
}
