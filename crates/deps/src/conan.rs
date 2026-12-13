//! Conan installs dependencies explicitly. Discovery reads the generated .pc files.
use easypp_core::{
    generated, layout::BUILD_DIR, options::Options, process, source::Lang, toolchain, ui,
};
use std::collections::BTreeMap;
#[cfg(unix)]
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::sync::OnceLock;

static PACKAGE_DIR: OnceLock<PathBuf> = OnceLock::new();

fn wait_for_conan(command: &mut Command, operation: &str) -> io::Result<ExitStatus> {
    let mut child = command.spawn()?;
    process::wait_with_progress(&mut child, process::PROGRESS_INTERVAL, |elapsed| {
        eprintln!(
            "Conan: still waiting for {operation} ({} s elapsed).",
            elapsed.as_secs()
        );
    })
}

pub fn configure(root: &Path, opts: &Options) {
    let _ = PACKAGE_DIR.set(root.join(BUILD_DIR).join("conan").join(opts.profile()));
}

pub fn package_dir() -> Option<&'static Path> {
    PACKAGE_DIR.get().map(PathBuf::as_path)
}

pub fn provides(name: &str) -> bool {
    package_dir().is_some_and(|dir| dir.join(format!("{name}.pc")).is_file())
}

pub fn metadata_files() -> Vec<PathBuf> {
    package_dir().map_or_else(Vec::new, package_metadata)
}

fn package_metadata(directory: &Path) -> Vec<PathBuf> {
    let mut files: Vec<_> = fs::read_dir(directory)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "pc") && path.is_file())
        .collect();
    files.sort();
    files
}

const MANIFEST: &str = "conanfile.txt";
const LOCKFILE: &str = "conan.lock";
const INSTALL_CONTEXT: &str = ".easypp-install-context.json";

fn install_context(directory: &Path) -> Vec<u8> {
    let home = std::env::var_os("CONAN_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".conan2")));
    let profile = |variable: &str| {
        let name = std::env::var_os(variable).unwrap_or_else(|| "default".into());
        let path = home.as_ref().map(|home| home.join("profiles").join(&name));
        let bytes = path.and_then(|path| fs::read(path).ok());
        serde_json::json!([name.as_encoded_bytes(), bytes])
    };
    let files: Vec<_> = package_metadata(directory)
        .into_iter()
        .map(|path| path.file_name().unwrap().as_encoded_bytes().to_vec())
        .collect();
    serde_json::json!({
        "home": home.as_ref().map(|path| path.as_os_str().as_encoded_bytes().to_vec()),
        "cc": toolchain::host(Lang::C).identity(),
        "cxx": toolchain::host(Lang::Cpp).identity(),
        "host_profile": profile("CONAN_DEFAULT_PROFILE"),
        "build_profile": profile("CONAN_DEFAULT_BUILD_PROFILE"),
        "metadata": files,
    })
    .to_string()
    .into_bytes()
}

fn read_input(path: &Path) -> Result<Option<Vec<u8>>, String> {
    let error = |e| format!("cannot read {}: {e}", path.display());
    let mut file = match easypp_core::generated::open_regular(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(error(e)),
    };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(error)?;
    Ok(Some(bytes))
}

fn needs_install(root: &Path) -> Result<bool, String> {
    let Some(manifest) = read_input(&root.join(MANIFEST))? else {
        return Ok(false);
    };
    let installed = package_dir().unwrap();
    if !metadata_directory(installed)? {
        return Ok(true);
    }
    let lockfile = read_input(&root.join(LOCKFILE))?;
    Ok(Some(manifest) != read_input(&installed.join(MANIFEST))?
        || lockfile != read_input(&installed.join(LOCKFILE))?
        || Some(install_context(installed)) != read_input(&installed.join(INSTALL_CONTEXT))?)
}

pub fn ensure_installed(root: &Path, opts: &Options) -> Result<(), String> {
    if !opts.provision {
        return require_installed(root, opts);
    }
    if needs_install(root)? {
        ui::status(
            "Installing",
            &format!("Conan dependencies for {}", opts.profile()),
        );
        install(&[], &["--build=missing".into()], opts)?;
    }
    Ok(())
}

pub fn require_installed(root: &Path, opts: &Options) -> Result<(), String> {
    if needs_install(root)? {
        let release = if opts.release { " --release" } else { "" };
        let disabled = if opts.provision {
            ""
        } else {
            "Provisioning is disabled by --no-provision. "
        };
        return Err(format!(
            "{disabled}Conan metadata is missing or out of date. Run `easypp deps install{release}`."
        ));
    }
    Ok(())
}

pub fn install(requested: &[String], flags: &[String], opts: &Options) -> Result<(), String> {
    if !opts.provision {
        return Err(
            "The deps command installs packages and cannot be used with --no-provision.".into(),
        );
    }
    if requested.iter().any(|r| {
        r.split_once('/')
            .is_none_or(|(name, version)| name.is_empty() || version.is_empty())
            || r.starts_with('-')
            || r.chars().any(char::is_whitespace)
    }) {
        return Err("usage: easypp deps add <name/version>... [--release]".into());
    }
    if flags.iter().any(|flag| flag != "--build=missing") {
        return Err("supported Conan option after --: --build=missing".into());
    }
    if !process::in_path("pkg-config") {
        return Err("Conan dependencies require pkg-config".into());
    }

    let dir = package_dir().expect("configured project root");
    let parent = dir.parent().unwrap();
    generated::ensure_directory(parent)
        .map_err(|e| format!("cannot prepare Conan directory {}: {e}", parent.display()))?;
    // The OS releases this lock even if the installer is interrupted.
    let lock_path = parent.join(".install.lock");
    let lock = generated::open_lockfile(&lock_path)
        .map_err(|e| format!("cannot open {}: {e}", lock_path.display()))?;
    lock.try_lock()
        .map_err(|e| format!("cannot lock Conan dependency installation: {e}"))?;
    let staging = parent.join(".install");
    if metadata_directory(&staging)? {
        recover_metadata(parent, &staging)?;
        fs::remove_dir_all(&staging).map_err(|e| {
            format!(
                "cannot remove interrupted Conan installation at {}: {e}",
                staging.display()
            )
        })?;
    }
    metadata_directory(dir)?;
    generated::create_directory(&staging)
        .map_err(|e| format!("cannot create {}: {e}", staging.display()))?;
    let result = install_into(dir, &staging, requested, flags, opts);
    // Keep the backup if rollback itself failed.
    if result.is_ok() || !staging.join("previous").exists() {
        let _ = fs::remove_dir_all(&staging);
    }
    result
}

fn metadata_directory(path: &Path) -> Result<bool, String> {
    generated::directory_exists(path)
        .map_err(|error| format!("invalid Conan directory {}: {error}", path.display()))
}

fn recover_metadata(parent: &Path, staging: &Path) -> Result<(), String> {
    let previous = staging.join("previous");
    if !metadata_directory(&previous)? {
        return Ok(());
    }
    let profile = fs::read_to_string(staging.join("profile")).unwrap_or_default();
    if !matches!(profile.as_str(), "debug" | "release") {
        return Err(format!(
            "cannot identify the profile for Conan metadata at {}",
            previous.display()
        ));
    }
    let target = parent.join(profile);
    if metadata_directory(&target)? {
        fs::remove_dir_all(&target).map_err(|e| {
            format!(
                "cannot remove interrupted Conan metadata at {}: {e}",
                target.display()
            )
        })?;
    }
    fs::rename(&previous, &target).map_err(|e| {
        format!(
            "cannot restore Conan metadata from {}: {e}",
            previous.display()
        )
    })
}

pub fn check_version(program: &Path) -> Result<String, String> {
    let output = Command::new(program)
        .arg("--version")
        .output()
        .map_err(|e| {
            format!(
                "cannot check the Conan version at {}: {e}",
                program.display()
            )
        })?;
    let version = String::from_utf8_lossy(&output.stdout);
    let version = version.trim();
    if output.status.success() && version.starts_with("Conan version 2.") {
        return Ok(version.to_owned());
    }
    let reported = if version.is_empty() {
        output.status.to_string()
    } else {
        version.to_owned()
    };
    Err(format!(
        "Conan 2 is required, but {} reported {reported}",
        program.display()
    ))
}

/// Find or install an isolated user-local Conan without changing PATH.
fn conan_program() -> Result<PathBuf, String> {
    if let Some(path) = process::executable_in_path("conan") {
        check_version(&path)?;
        return Ok(path);
    }

    let (installer, bin_args, install_args): (_, &[_], &[_]) = if let Some(path) =
        process::executable_in_path("pipx")
    {
        (
            path,
            &["environment", "--value", "PIPX_BIN_DIR"],
            &["install"],
        )
    } else if let Some(path) = process::executable_in_path("uv") {
        (path, &["tool", "dir", "--bin"], &["tool", "install"])
    } else {
        return Err("Conan 2 is required. Install pipx or uv so easypp can set up Conan, or put Conan 2 on PATH.".into());
    };
    let tool = installer.file_name().unwrap().to_string_lossy();
    let bootstrap = || {
        let mut command = Command::new(&installer);
        // Provision the tool independently of the project's Python configuration.
        #[cfg(unix)]
        command.current_dir("/");
        #[cfg(windows)]
        command.current_dir(std::env::temp_dir());
        command
    };

    let bin = bootstrap()
        .args(bin_args)
        .output()
        .map_err(|e| format!("cannot find the {tool} executable directory: {e}"))?;
    if !bin.status.success() {
        return Err(format!(
            "cannot find the {tool} executable directory: {}",
            String::from_utf8_lossy(&bin.stderr).trim()
        ));
    }
    #[cfg(unix)]
    let bin_path = OsStr::from_bytes(bin.stdout.strip_suffix(b"\n").unwrap_or(&bin.stdout));
    #[cfg(windows)]
    let bin_path = std::str::from_utf8(&bin.stdout)
        .map_err(|error| format!("{tool} executable directory is not UTF-8: {error}"))?
        .trim_end_matches(['\r', '\n']);
    let directory = Path::new(bin_path);
    if !directory.is_absolute() {
        return Err(format!(
            "{tool} did not report an absolute executable directory: {directory:?}"
        ));
    }
    let path = directory.join(if cfg!(windows) { "conan.exe" } else { "conan" });
    if !path.is_file() {
        ui::status("Installing", &format!("Conan 2 with {tool}"));
        let status = wait_for_conan(
            bootstrap().args(install_args).arg("conan>=2,<3"),
            &format!("{tool} to install Conan 2"),
        )
        .map_err(|e| format!("cannot run {tool}: {e}"))?;
        if !status.success() || !path.is_file() {
            return Err(format!(
                "{tool} could not install Conan 2 at {} ({status})",
                path.display()
            ));
        }
    }
    check_version(&path)?;
    Ok(path)
}

/// Use the configured default profile when available. Bootstrap a project-local
/// Clang profile on a fresh Conan installation.
fn fallback_profile(
    conan: &Path,
    staging: &Path,
    opts: &Options,
) -> Result<Option<PathBuf>, String> {
    let default = Command::new(conan)
        .args(["profile", "path", "default"])
        .output()
        .map_err(|e| format!("cannot run Conan 2: {e}"))?;
    if default.status.success() {
        return Ok(None);
    }

    let profile = staging.join("easypp.profile");
    ui::status("Detecting", "a Conan profile for the selected compilers");
    let status = wait_for_conan(
        opts.build_command(conan)
            .args(["profile", "detect", "--name"])
            .arg(&profile)
            .env("CC", toolchain::host(Lang::C).environment_value())
            .env("CXX", toolchain::host(Lang::Cpp).environment_value()),
        "profile detection for the selected compilers",
    )
    .map_err(|e| format!("cannot detect the Conan profile: {e}"))?;
    if !status.success() {
        return Err(format!("cannot detect the Conan profile ({status})"));
    }
    Ok(Some(profile))
}

fn install_into(
    dir: &Path,
    staging: &Path,
    requested: &[String],
    flags: &[String],
    opts: &Options,
) -> Result<(), String> {
    let project_recipe = Path::new(MANIFEST);
    let project_lockfile = Path::new(LOCKFILE);
    let previous = read_input(project_recipe)?;
    let lockfile = read_input(project_lockfile)?;
    let recipe = match &previous {
        Some(bytes) => std::str::from_utf8(bytes)
            .map_err(|e| format!("cannot read {MANIFEST}: {e}"))?
            .to_owned(),
        None if !requested.is_empty() => {
            // Import the selected profile's dependency list from older easypp builds.
            let legacy = dir.join("requirements.txt");
            match fs::read_to_string(&legacy) {
                Ok(text) => format!("[requires]\n{text}\n[generators]\nPkgConfigDeps\n"),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    "[generators]\nPkgConfigDeps\n".into()
                }
                Err(e) => return Err(format!("cannot read {}: {e}", legacy.display())),
            }
        }
        None => return Err(format!("missing {MANIFEST}")),
    };

    let candidate = staging.join(MANIFEST);
    let recipe = if requested.is_empty() {
        recipe
    } else {
        update_requires(&recipe, requested)
    };
    generated::publish(&candidate, &recipe, false)
        .map_err(|e| format!("cannot stage {MANIFEST}: {e}"))?;

    let output = staging.join("packages");
    let build_type = if opts.release { "Release" } else { "Debug" };
    let conan = conan_program()?;
    let mut command = opts.build_command(&conan);
    command.arg("install").arg(&candidate);
    if let Some(bytes) = &lockfile {
        let staged_lockfile = staging.join(LOCKFILE);
        generated::publish_bytes(&staged_lockfile, bytes, false)
            .map_err(|e| format!("cannot stage {LOCKFILE}: {e}"))?;
        command.arg("--lockfile").arg(staged_lockfile);
    } else {
        command.arg("--lockfile=");
    }
    if let Some(profile) = fallback_profile(&conan, staging, opts)? {
        let compilers: BTreeMap<_, _> = [("c", Lang::C), ("cpp", Lang::Cpp)]
            .into_iter()
            .filter_map(|(key, lang)| {
                let compiler = toolchain::host(lang);
                compiler
                    .args()
                    .is_empty()
                    .then_some((key, compiler.program()))
            })
            .collect();
        command
            .arg("--profile:host")
            .arg(&profile)
            .arg("--profile:build")
            .arg(&profile)
            .args(["-s:h", "compiler.cppstd=23"])
            .env("CC", toolchain::host(Lang::C).environment_value())
            .env("CXX", toolchain::host(Lang::Cpp).environment_value());
        if !compilers.is_empty() {
            command.args([
                "-c:a",
                &format!(
                    "tools.build:compiler_executables={}",
                    serde_json::json!(compilers)
                ),
            ]);
        }
    }
    if !section_lines(&recipe, "generators").any(|line| line.trim() == "PkgConfigDeps") {
        command.args(["-g", "PkgConfigDeps"]);
    }
    let status = wait_for_conan(
        command
            .args([
                "-s:h",
                &format!("build_type={build_type}"),
                "--output-folder",
            ])
            .arg(&output)
            .args(flags),
        &format!("dependency installation for {}", opts.profile()),
    )
    .map_err(|e| format!("cannot run Conan 2: {e}"))?;
    if !status.success() {
        return Err(format!("conan install failed ({status})"));
    }
    if read_input(project_recipe)? != previous || read_input(project_lockfile)? != lockfile {
        return Err(format!(
            "{MANIFEST} or {LOCKFILE} changed during installation. Retry the command."
        ));
    }
    generated::publish(&output.join(MANIFEST), &recipe, true)
        .map_err(|e| format!("cannot record installed Conan manifest: {e}"))?;
    if let Some(bytes) = lockfile {
        generated::publish_bytes(&output.join(LOCKFILE), &bytes, true)
            .map_err(|e| format!("cannot record installed Conan lockfile: {e}"))?;
    }
    generated::publish_bytes(
        &output.join(INSTALL_CONTEXT),
        &install_context(&output),
        true,
    )
    .map_err(|e| format!("cannot record Conan installation context: {e}"))?;

    let old = staging.join("previous");
    let replacing = metadata_directory(dir)?;
    if replacing {
        generated::publish(&staging.join("profile"), opts.profile(), false)
            .map_err(|e| format!("cannot record the Conan installation profile: {e}"))?;
        fs::rename(dir, &old).map_err(|e| format!("cannot replace Conan metadata: {e}"))?;
    }
    if let Err(e) = fs::rename(&output, dir) {
        return Err(restore_metadata(dir, &old, replacing, e));
    }
    if !requested.is_empty()
        && let Err(e) = fs::rename(candidate, project_recipe)
    {
        if let Err(rollback) = fs::rename(dir, &output) {
            return Err(format!(
                "cannot write {MANIFEST}: {e}. Cannot move new metadata aside: {rollback}"
            ));
        }
        return Err(restore_metadata(dir, &old, replacing, e));
    }
    ui::status(
        "Installed",
        &format!("Conan packages for {}", opts.profile()),
    );
    Ok(())
}

fn restore_metadata(dir: &Path, old: &Path, replacing: bool, error: std::io::Error) -> String {
    if replacing && let Err(e) = fs::rename(old, dir) {
        return format!(
            "cannot publish Conan changes: {error}. Previous metadata is at {}: {e}",
            old.display()
        );
    }
    format!("cannot publish Conan changes: {error}")
}

fn section_lines<'a>(text: &'a str, section: &str) -> impl Iterator<Item = &'a str> {
    let header = format!("[{section}]");
    text.lines()
        .skip_while(move |line| line.trim() != header)
        .skip(1)
        .take_while(|line| !line.trim_start().starts_with('['))
}

fn update_requires(text: &str, requested: &[String]) -> String {
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let start = if let Some(index) = lines.iter().position(|line| line.trim() == "[requires]") {
        index + 1
    } else {
        lines.splice(0..0, ["[requires]".to_string(), String::new()]);
        1
    };
    for reference in requested {
        let name = reference.split_once('/').unwrap().0;
        let section = lines[start..]
            .iter()
            .take_while(|line| !line.trim_start().starts_with('['));
        if let Some(index) = section.enumerate().find_map(|(i, line)| {
            let line = line.trim();
            (!line.starts_with('#') && line.split_once('/').is_some_and(|(n, _)| n == name))
                .then_some(start + i)
        }) {
            lines[index] = reference.clone();
        } else {
            let count = lines[start..]
                .iter()
                .take_while(|line| !line.trim_start().starts_with('['))
                .count();
            let end = start + count;
            let insert = lines[start..end]
                .iter()
                .rposition(|line| !line.trim().is_empty())
                .map_or(start, |index| start + index + 1);
            lines.insert(insert, reference.clone());
        }
    }
    lines.join("\n") + "\n"
}

#[cfg(test)]
mod tests {
    use super::update_requires;

    #[test]
    fn updates_only_direct_requirements() {
        let before = "[requires]\n# compression\nzlib/1.3\n\n[tool_requires]\nzlib/1.2\n\n[options]\nzlib/*:shared=True\n";
        let after = update_requires(before, &["zlib/1.3.1".into(), "gtest/1.17.0".into()]);
        assert_eq!(
            after,
            "[requires]\n# compression\nzlib/1.3.1\ngtest/1.17.0\n\n[tool_requires]\nzlib/1.2\n\n[options]\nzlib/*:shared=True\n"
        );
    }
}
