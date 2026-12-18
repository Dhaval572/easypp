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
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const INTERVAL: Duration = Duration::from_millis(500);

type Listing = Vec<(PathBuf, Option<SystemTime>, u64)>;

/// Runs until interrupted (Ctrl+C).
pub fn run(root: &Path, opts: &mut Options) -> ! {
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
                    if let Err(e) = regenerate(root, opts, last.is_none(), &mut inputs) {
                        ui::error(&e);
                    }
                    opts.release_project();
                }
                Err(e) => ui::error(&e),
            }
            last = Some(now);
        }
        std::thread::sleep(INTERVAL);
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
