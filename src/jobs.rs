//! Background jobs share one history across the local and Slurm backends.
use crate::cli::{Backend, BuildArgs, ProgramArgs};
use crate::invocation_env;
use clap::{Args, Subcommand};
use easypp_core::{layout, project_config};
use easypp_experiments as experiment;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Args)]
#[command(
    after_help = "Examples\n  easypp jobs submit --release\n  easypp jobs\n  easypp jobs 123 --json\n  easypp jobs logs 123"
)]
pub struct Jobs {
    /// Job or array task ID. Omit to list project history.
    job: Option<String>,
    /// Measure storage, counting hard-linked files only once.
    #[arg(long, conflicts_with = "job")]
    storage: bool,
    /// Show each recorded build once per submission, including incremental work.
    #[arg(long, conflicts_with = "storage")]
    builds: bool,
    /// Print storage statistics, build reports or detailed job provenance as JSON.
    #[arg(long)]
    json: bool,
    #[command(subcommand)]
    action: Option<Action>,
}

#[derive(Subcommand)]
enum Action {
    /// Queue a local or Slurm job that builds and runs a native executable.
    Submit {
        /// Override automatic local or Slurm selection.
        #[arg(long)]
        backend: Option<Backend>,
        /// Array indices, for example 0-15%4 for up to four concurrent tasks.
        #[arg(long, value_name = "INDICES")]
        array: Option<String>,
        #[command(flatten)]
        program: ProgramArgs,
    },
    /// Save a finished submission, including inputs, logs and results, as a private tar.zst.
    Archive {
        job: String,
        /// Select the submission directory name when a Slurm job ID is ambiguous.
        #[arg(long, value_name = "NAME")]
        submission: Option<String>,
        /// Write a new file here. Defaults to .easypp-experiments/archives/.
        #[arg(short, long, value_name = "FILE")]
        output: Option<PathBuf>,
        /// Remove the original after verification. Ensure Slurm will not requeue it.
        #[arg(long)]
        remove: bool,
    },
    /// Import an archived experiment into this project's offline history.
    Restore { archive: PathBuf },
    /// Print the project's latest log or a specific job's log.
    Logs {
        job: Option<String>,
        /// Select the submission directory name when a Slurm job ID is ambiguous.
        #[arg(long, requires = "job", value_name = "NAME")]
        submission: Option<String>,
    },
    /// Cancel a local or Slurm job, array or array task by ID.
    Cancel { job: String },
    /// Reclaim idle experiment build caches and unreferenced frozen files.
    Clean {
        /// Preview cleanup without removing files.
        #[arg(long)]
        dry_run: bool,
    },
}

impl Jobs {
    pub fn run(self, build: BuildArgs, env: Option<PathBuf>) -> Result<ExitCode, String> {
        let Some(action) = self.action else {
            return if self.storage {
                experiment::usage(self.json)
            } else {
                experiment::status(self.job.as_deref(), self.json, self.builds)
            };
        };
        if self.job.is_some() || self.json || self.storage || self.builds {
            return Err("Use a job ID, --json, --storage or --builds with `easypp jobs` alone. Put action arguments after the subcommand.".into());
        }
        match action {
            Action::Submit {
                backend,
                array,
                program,
            } => {
                let mut request = build.submission(backend, array, program, env)?;
                if request.environment.is_none() {
                    let current = std::env::current_dir().map_err(|e| e.to_string())?;
                    request.environment = invocation_env::assignments(
                        layout::find_root(&current).ok().as_deref(),
                        request.env_file.as_deref(),
                    )?
                    .remove(project_config::ENVIRONMENT);
                }
                let id = experiment::submit(request)?;
                println!("{id}");
                Ok(ExitCode::SUCCESS)
            }
            Action::Archive {
                job,
                submission,
                output,
                remove,
            } => {
                let path = experiment::archive(&job, submission.as_deref(), output, remove)
                    .map_err(|e| format!("cannot archive experiment: {e}"))?;
                println!("{}", path.display());
                Ok(ExitCode::SUCCESS)
            }
            Action::Restore { archive } => {
                let path = experiment::restore(&archive)
                    .map_err(|e| format!("cannot restore experiment: {e}"))?;
                println!("{}", path.display());
                Ok(ExitCode::SUCCESS)
            }
            Action::Logs { job, submission } => {
                experiment::logs(job.as_deref(), submission.as_deref())
            }
            Action::Cancel { job } => experiment::cancel(&job),
            Action::Clean { dry_run } => {
                if build.target.is_some() || build.environment.is_some() {
                    return Err(
                        "jobs clean applies to the whole project. Omit --target and --environment."
                            .into(),
                    );
                }
                experiment::clean(dry_run)
            }
        }
    }
}
