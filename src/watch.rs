//! `easypp watch`: keeps `compile_commands.json` at the project root in step
//! with `src/`, so the editor's language server always knows every file and
//! its flags (new libraries, new files, new system libraries). For Qt
//! projects it also runs moc, uic and rcc, so generated headers such as
//! `ui_form.h` exist as soon as the `.ui` file is saved. It also builds the
//! compiled interfaces needed by C++ module imports.
//!
//! It polls: every half second it lists `src/` with modification times and
//! sizes, and when anything was added, removed or edited it rediscovers the
//! project and rewrites the file, but only if its content changed. Polling
//! needs no platform-specific API and is cheap for projects this size.

use easypp_build::{builder, project};
use easypp_core::{layout::walk_all, options::Options, process, project_config, ui};
use easypp_deps::dependency::{self, sources};
use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::sync::mpsc;
use std::time::{Duration, SystemTime};

const INTERVAL: Duration = Duration::from_millis(500);

type Listing = Vec<(PathBuf, Option<SystemTime>, u64)>;

/// Toolchain discovery caches process-wide settings. Start each profile from
/// the original shell so dropping an assignment also removes its effect.
pub fn supervise(explicit: Option<&Path>) -> Result<ExitCode, String> {
    let current = std::env::current_dir().map_err(|e| e.to_string())?;
    let root = easypp_core::layout::find_root(&current)?;
    let default = root.join(".env");
    let stamps = || [Some(default.as_path()), explicit].map(process::file_stamp);
    let mut first = true;
    loop {
        let before = stamps();
        let mut worker = match crate::invocation_env::watch_command(&root, explicit) {
            Ok(mut command) => Some(
                command
                    .stdin(Stdio::piped())
                    .spawn()
                    .map_err(|e| format!("cannot start watch: {e}"))?,
            ),
            Err(error) if !first => {
                ui::error(&error);
                None
            }
            Err(error) => return Err(error),
        };
        while stamps() == before {
            if let Some(child) = &mut worker
                && let Some(status) = child.try_wait().map_err(|e| e.to_string())?
            {
                // A valid assignment may still contain invalid compiler flags.
                if first || status.code() != Some(1) {
                    return Ok(process::exit_code(status));
                }
                ui::status("Waiting", "edit the environment files to retry");
                worker = None;
            }
            std::thread::sleep(INTERVAL);
        }
        if let Some(mut child) = worker {
            // wait closes stdin first. Finish any active refresh before starting another.
            child.wait().map_err(|e| e.to_string())?;
        }
        first = false;
    }
}

pub fn run(root: &Path, opts: &mut Options, requested: Option<&str>) {
    // EOF also stops us if an editor terminates the supervisor.
    let (shutdown, stopped) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = std::io::stdin().read(&mut [0]);
        let _ = shutdown.send(());
    });
    ui::status(
        "Watching",
        &format!("{}/src (Ctrl+C to stop)", root.display()),
    );
    let mut last: Option<Listing> = None;
    let mut inputs = BTreeSet::from([PathBuf::from(project::GENERATOR_SCRIPT)]);
    loop {
        let mut now = listing(Path::new("src"));
        for path in inputs
            .iter()
            .cloned()
            .chain([PathBuf::from(project_config::FILE)])
            .chain(dependency::watch_inputs(root, opts))
            .chain(easypp_deps::system::watched_packages(opts.cross.as_ref()))
        {
            if let Ok((meta, changed)) = process::input_metadata(&path) {
                now.push((path, Some(changed), meta.len()));
            }
        }
        if last.as_ref() != Some(&now) {
            match opts.lock_project(root) {
                Ok(()) => {
                    if let Err(e) = project_config::select_environment(root, requested, false)
                        .and_then(|name| {
                            opts.environment = name;
                            regenerate(root, opts, last.is_none(), &mut inputs)
                        })
                    {
                        ui::error(&e);
                    }
                    opts.release_project();
                }
                Err(e) => ui::error(&e),
            }
            last = Some(now);
        }
        if stopped.recv_timeout(INTERVAL).is_ok() {
            return;
        }
    }
}

fn regenerate(
    root: &Path,
    opts: &Options,
    first: bool,
    inputs: &mut BTreeSet<PathBuf>,
) -> Result<(), String> {
    dependency::configure(root, opts, false)?;
    // Do not mix new compile rules with an old copy of a source dependency.
    sources::prepare(
        root,
        project_config::Sources::new(root)?,
        sources::Mode::Check,
    )?;
    let project = project::load_selected(
        root,
        opts,
        &project::BuildSelection::USERSPACE,
        project::Generation::Watch(inputs),
    )?;
    inputs.extend(project.response_files(opts, project.targets()).into_keys());
    for binding in project.codegen_inputs().flat_map(|inputs| &inputs.soap) {
        let files =
            std::iter::once(binding.path()).chain(binding.imports().iter().map(PathBuf::as_path));
        inputs.extend(
            files
                .filter(|path| !path.starts_with("src"))
                .map(Path::to_owned),
        );
    }
    // Generated files go to build/, outside src/, so this cannot retrigger us.
    let plan = builder::BuildPlan::new(&project, opts);
    if let Err(e) = plan.generate() {
        ui::error(&e);
    }
    match plan.write_compile_commands()? {
        Some(entries) => ui::status(
            if first { "Wrote" } else { "Updated" },
            &format!("{} ({entries} files)", builder::COMPILE_DB),
        ),
        None if first => ui::status("Up to date", builder::COMPILE_DB),
        None => {}
    }
    Ok(())
}

/// Every file under `dir` with its modification time and size, sorted.
fn listing(dir: &Path) -> Listing {
    let mut files = Vec::new();
    walk_all(dir, |path, meta| {
        files.push((path, process::input_time(&meta).ok(), meta.len()));
    });
    files
}
