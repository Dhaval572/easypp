//! Build independent static archives after compiling their member objects.

use super::{BuildPlan, Step, archive_path, object_path, path_str, run_step, up_to_date};
use easypp_core::{parallel, process, ui};
use std::sync::Mutex;

pub(super) fn build(plan: &BuildPlan<'_>, libraries: &[&str]) -> Result<(), String> {
    let opts = plan.opts;
    let ar = if process::in_path("llvm-ar") {
        "llvm-ar"
    } else {
        "ar"
    };
    // An archive only reads its own objects, even when the library depends
    // on other libraries. Dependency order matters when consumers link.
    let jobs: Vec<_> = libraries
        .iter()
        .filter_map(|&name| {
            let library = &plan.libs[name];
            if !library.produces_library(opts) {
                return None;
            }
            let output = archive_path(opts, name);
            let objects: Vec<_> = library
                .sources
                .iter()
                .map(|src| object_path(opts, src))
                .collect();
            let mut command = vec![ar.to_owned(), "rcs".into(), path_str(&output)];
            command.extend(objects.iter().map(|path| path_str(path)));
            (!up_to_date(&output, &command, &objects)).then_some((name, output, command))
        })
        .collect();
    let failure = Mutex::new(None);
    parallel::for_each_while(
        jobs.into_iter(),
        opts.jobs,
        || failure.lock().unwrap().is_none(),
        |(name, output, command)| {
            ui::status("Archiving", &format!("lib{name}.a"));
            if let Err(error) = run_step(&output, &[], &command, opts, Step::Archive) {
                failure.lock().unwrap().get_or_insert(error);
            }
        },
    );
    failure.into_inner().unwrap().map_or(Ok(()), Err)
}
