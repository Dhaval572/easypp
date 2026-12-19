use clap::{Args, CommandFactory, Parser, Subcommand, error::ErrorKind, value_parser};
use easypp_core::{cross, options::Options};
use std::ffi::OsString;
use std::num::NonZeroUsize;
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    version,
    infer_subcommands = true,
    about = "Build, run, and test C and C++ projects from their folder layout",
    after_help = "Start here:\n  easypp new hello\n  cd hello\n  easypp run\n\nFind more help with `easypp help <command>` or `easypp help deps add`."
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Actions>,
    /// List projects in the example catalog.
    #[arg(long, conflicts_with = "new_template")]
    pub search: bool,
    /// Create a project from the example catalog.
    #[arg(long = "new", num_args = 0..=1, default_missing_value = crate::template_catalog::DEFAULT_PROJECT, value_name = "TYPE/LIBRARY/PROJECT")]
    pub new_template: Option<String>,
    #[command(flatten)]
    pub build: BuildArgs,
    /// Load additional environment assignments from a file.
    #[arg(long, global = true, value_name = "FILE")]
    pub env: Option<PathBuf>,
    #[arg(long, hide = true)]
    pub watch: bool,
}

#[derive(Args)]
pub struct BuildArgs {
    /// Select a named project environment or use local for the defaults.
    #[arg(long, global = true, value_name = "NAME")]
    pub environment: Option<String>,
    /// Select the optimized Release profile. Debug is the default.
    #[arg(short, long, global = true)]
    release: bool,
    /// Set the number of parallel build and test jobs (default: available CPUs).
    #[arg(short, long, global = true, value_name = "N")]
    pub(crate) jobs: Option<NonZeroUsize>,
    /// Print compiler and linker commands.
    #[arg(short, long, global = true)]
    verbose: bool,
    /// Ignore the discovery cache for this invocation.
    #[arg(long, global = true)]
    no_cache: bool,
    /// Use installed dependencies and modules without provisioning packages or EasyBuild modules.
    #[arg(long, global = true)]
    pub(crate) no_provision: bool,
    /// Disable AddressSanitizer and UBSan in Debug builds.
    #[arg(long, global = true)]
    no_sanitize: bool,
    /// Build project libraries as static archives or shared objects.
    #[arg(long, global = true, default_value = "static", value_enum)]
    linkage: Linkage,
    /// Cross-compile for a target triple (for example aarch64-linux-gnu,
    /// x86_64-windows-gnu, or aarch64-apple-darwin); the selected compiler
    /// validates it. Linux targets run and test under QEMU.
    #[arg(long, global = true, value_name = "TRIPLE")]
    pub(crate) target: Option<String>,
    /// Override the automatically detected target SDK and QEMU runtime root.
    #[arg(long, global = true, value_name = "DIR")]
    sysroot: Option<PathBuf>,
    /// Configured build tree for the target Linux kernel.
    #[arg(long, global = true, value_name = "DIR")]
    kernel_build: Option<PathBuf>,
    /// Select a bare-metal firmware board: a built-in board such as mps2-an385,
    /// or one defined in src/firmware/<board>/board.toml.
    #[arg(long, global = true, value_name = "BOARD")]
    board: Option<String>,
}

impl BuildArgs {
    // Clap checks argument relationships separately on each side of the
    // subcommand. Validate global flags once their values have been merged.
    pub fn validate_targets(&self, action: Option<&Actions>) -> Result<(), clap::Error> {
        if self.target.is_none() {
            for (name, value) in [
                ("--sysroot", &self.sysroot),
                ("--kernel-build", &self.kernel_build),
            ] {
                if value.is_some() {
                    return Err(Cli::command().error(
                        ErrorKind::MissingRequiredArgument,
                        format!("{name} requires --target <TRIPLE>"),
                    ));
                }
            }
        }
        if self.board.is_some() {
            if self.target.is_some() {
                return Err(Cli::command().error(
                    ErrorKind::ArgumentConflict,
                    "--board cannot be used with --target",
                ));
            }
            if !matches!(
                action,
                Some(Actions::Build { .. } | Actions::Run { .. } | Actions::Doctor { .. })
            ) {
                return Err(Cli::command().error(
                    ErrorKind::ArgumentConflict,
                    "--board selects firmware for easypp build, run, or doctor",
                ));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum Linkage {
    Static,
    Shared,
}

#[cfg(target_os = "linux")]
impl BuildArgs {
    // Reconstruct from parsed values so flags before the subcommand and
    // arguments containing "submit" or "--" survive the batch boundary.
    pub fn submission(
        self,
        backend: Option<Backend>,
        array: Option<String>,
        program: ProgramArgs,
        env_file: Option<PathBuf>,
    ) -> Result<easypp_experiments::Submission, String> {
        use easypp_experiments::{Backend as Runner, Submission};
        if self.target.is_some() || self.board.is_some() {
            return Err("submit supports native user-space executables only".into());
        }
        let mut args = Vec::<OsString>::new();
        for (enabled, flag) in [
            (self.release, "--release"),
            (self.verbose, "--verbose"),
            (self.no_cache, "--no-cache"),
            (self.no_provision, "--no-provision"),
            (self.no_sanitize, "--no-sanitize"),
        ] {
            if enabled {
                args.push(flag.into());
            }
        }
        if let Some(jobs) = self.jobs {
            args.extend(["--jobs".into(), jobs.to_string().into()]);
        }
        if matches!(self.linkage, Linkage::Shared) {
            args.extend(["--linkage".into(), "shared".into()]);
        }
        args.extend(program.name.iter().map(OsString::from));
        args.push("--".into());
        args.extend(program.args);
        Ok(Submission {
            environment: self.environment,
            backend: match backend {
                None => Runner::Auto,
                Some(Backend::Local) => Runner::Local,
                Some(Backend::Slurm) => Runner::Slurm,
            },
            array,
            target: program.name,
            jobs: self.jobs,
            provision: !self.no_provision,
            args,
            env_file,
        })
    }
}

impl TryFrom<BuildArgs> for Options {
    type Error = String;

    fn try_from(args: BuildArgs) -> Result<Self, String> {
        let mut options = Self::default();
        options.cross = args
            .target
            .map(|triple| cross::Target::new(triple, args.sysroot, args.kernel_build.is_some()))
            .transpose()?;
        options.release = args.release;
        if let Some(jobs) = args.jobs {
            options.jobs = jobs.get();
        }
        #[cfg(target_os = "linux")]
        easypp_hpc::slurm::limit_jobs(&mut options.jobs, args.jobs.is_some());
        options.verbose = args.verbose;
        options.cache &= !args.no_cache;
        options.provision = !args.no_provision;
        options.sanitize &= !args.no_sanitize;
        options.shared = matches!(args.linkage, Linkage::Shared);
        options.board = args.board;
        options.kernel_build = args
            .kernel_build
            .map(|path| {
                path.canonicalize()
                    .map_err(|e| format!("cannot open kernel build tree {}: {e}", path.display()))
            })
            .transpose()?;
        Ok(options)
    }
}

#[derive(Subcommand)]
pub enum Actions {
    #[command(hide = true)]
    HpcProbe {
        #[arg(long)]
        managed: bool,
        #[arg(long)]
        link: bool,
        #[arg(long)]
        diagnose: Option<String>,
        headers: Vec<String>,
    },
    /// Create a new project with an example program and test.
    #[command(after_help = "Example: easypp new hello")]
    New {
        /// Directory to create.
        name: String,
    },
    /// Create the easypp folder layout in the current directory.
    Init,
    /// Compile the project's libraries and executables.
    #[command(
        after_help = "Example: easypp build --release -j4\n\nMissing or stale managed dependencies are installed automatically except with --no-provision or --frozen."
    )]
    Build {
        #[command(flatten)]
        environment: ReportArgs,
        /// Explain why each stale output needs rebuilding.
        #[arg(long)]
        explain: bool,
        /// Build project libraries.
        #[arg(long)]
        libs: bool,
        /// Build program executables.
        #[arg(long)]
        binaries: bool,
        /// Build test executables without running them.
        #[arg(long, visible_alias = "tests")]
        test: bool,
    },
    /// Build and install programs, libraries, headers, package metadata, and XDG data.
    #[command(
        after_help = "Defaults to /usr/local, with a ~/easypp fallback when permissions block it.\nExample staging install: DESTDIR=/tmp/package easypp install --prefix /usr --release\nCross-target installs require DESTDIR."
    )]
    Install {
        /// Install under this absolute prefix. DESTDIR stages it for packaging.
        #[arg(long, value_name = "DIR")]
        prefix: Option<PathBuf>,
        /// Replace existing files in directories you own. Also prune obsolete files in managed installations.
        #[arg(long = "override")]
        overwrite: bool,
    },
    /// Remove files installed from this checkout.
    Uninstall {
        /// Use the same explicit installation prefix as easypp install.
        #[arg(long, value_name = "DIR")]
        prefix: Option<PathBuf>,
    },
    /// Build and run an executable from src/bin.
    #[command(after_help = "Example: easypp run hello -- --greeting Alice")]
    Run {
        /// Select the execution backend. Defaults to local outside Slurm unless the project requests it.
        #[cfg(target_os = "linux")]
        #[arg(long)]
        backend: Option<Backend>,
        #[command(flatten)]
        program: ProgramArgs,
    },
    /// Queue a local or Slurm job that builds and runs a native executable.
    #[cfg(target_os = "linux")]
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
    #[cfg(target_os = "linux")]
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
    #[cfg(target_os = "linux")]
    Restore { archive: PathBuf },
    /// List experiments or inspect a job or array task.
    #[cfg(target_os = "linux")]
    Status {
        job: Option<String>,
        /// Measure experiment storage, counting hard-linked files only once.
        #[arg(long, conflicts_with = "job")]
        storage: bool,
        /// Show each recorded build once per submission, including incremental work.
        #[arg(long, conflicts_with = "storage")]
        builds: bool,
        /// Print storage statistics, build reports or detailed job provenance as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Print the project's latest log or a specific job's log.
    #[cfg(target_os = "linux")]
    Logs {
        job: Option<String>,
        /// Select the submission directory name when a Slurm job ID is ambiguous.
        #[arg(long, requires = "job", value_name = "NAME")]
        submission: Option<String>,
    },
    /// Cancel a local or Slurm job, array or array task by ID.
    #[cfg(target_os = "linux")]
    Cancel { job: String },
    /// Build and debug a program or test with LLDB or GDB.
    #[command(after_help = "Example: easypp debug hello")]
    Debug(ProgramArgs),
    /// Build and run tests from src/tests.
    #[command(after_help = "Example: easypp test zipjson -- --gtest_filter=ZipJson.*")]
    Test(TestArgs),
    /// Boot the target kernel in QEMU and load and unload the project modules.
    KernelTest {
        /// Run this src/bin executable in the guest while the modules are loaded.
        #[arg(long, value_name = "NAME")]
        program: Option<String>,
        /// Time limit for the guest in seconds.
        #[arg(long, default_value_t = 120, value_parser = value_parser!(u64).range(1..))]
        timeout: u64,
    },
    /// Manage project dependencies.
    #[command(
        infer_subcommands = true,
        after_help = "Find more help with `easypp help deps add` or `easypp help deps install`."
    )]
    Deps {
        #[command(subcommand)]
        action: DependencyAction,
    },
    /// Show discovered targets, dependencies, and code generators.
    Info,
    /// Check the local toolchain and this project's build dependencies.
    Doctor {
        /// Explain how external headers are matched to installed dependencies.
        #[arg(long)]
        explain: bool,
    },
    /// Change the CUDA architecture saved for this project.
    #[command(after_help = "Example: easypp cuda-arch sm_86")]
    CudaArch {
        /// nvcc target such as sm_86, or default. Omit to choose the detected recommendation.
        #[arg(value_name = "ARCHITECTURE")]
        architecture: Option<String>,
    },
    /// Format the project's code with clang-format.
    Fmt {
        /// Report formatting differences without editing files.
        #[arg(long)]
        check: bool,
    },
    /// Check the project's code with clang-tidy.
    Lint,
    /// Generate CMake build files for the discovered project.
    ExportCmake {
        /// Replace existing files at the generated CMake paths.
        #[arg(long)]
        force: bool,
    },
    /// Update compile_commands.json and generated sources as files change.
    Watch,
    /// Print shell completion code for easypp.
    #[command(
        after_help = "Example: easypp completions bash > ~/.local/share/bash-completion/completions/easypp"
    )]
    Completions {
        /// Shell to generate completions for.
        #[arg(value_enum)]
        shell: clap_complete::Shell,
    },

    /// Remove build artifacts and generated dependency metadata.
    Clean {
        /// Reclaim idle experiment build caches and unreferenced frozen files only.
        #[cfg(target_os = "linux")]
        #[arg(long)]
        unused: bool,
        /// Preview experiment cleanup without removing files.
        #[cfg(target_os = "linux")]
        #[arg(long, requires = "unused")]
        dry_run: bool,
    },
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, PartialEq, clap::ValueEnum)]
pub enum Backend {
    Local,
    Slurm,
}

#[derive(Args)]
pub struct ProgramArgs {
    /// Target name. Optional if the project has a single executable.
    pub name: Option<String>,
    /// Arguments passed to the program after --.
    #[arg(last = true, value_name = "ARGS")]
    pub args: Vec<OsString>,
}

#[derive(Args)]
pub struct TestArgs {
    /// Override the selected environment's test runner.
    #[arg(long, value_parser = ["native", "reframe"])]
    pub backend: Option<String>,
    #[command(flatten)]
    pub environment: ReportArgs,
    /// Select matching test executables and skip project ReFrame checks.
    pub filter: Option<String>,
    /// List matching executables and ReFrame check paths without building.
    #[arg(long, conflicts_with_all = ["report", "frozen", "timeout", "results", "args"])]
    pub list: bool,
    /// Time limit per test executable in seconds. ReFrame checks set their own.
    #[arg(long, default_value_t = 60, value_name = "SECS", value_parser = value_parser!(u64).range(1..))]
    pub timeout: u64,
    /// Write test outcomes to a new file. Use .md for Markdown or .json for JSON.
    #[arg(long, value_name = "FILE")]
    pub results: Option<PathBuf>,
    /// Arguments passed to each test executable after --.
    #[arg(last = true, value_name = "ARGS")]
    pub args: Vec<String>,
}

impl TestArgs {
    /// None selects the native runner. A filtered invocation runs only portable tests.
    pub fn reframe(
        &self,
        root: &std::path::Path,
        opts: &Options,
    ) -> Result<Option<Vec<PathBuf>>, String> {
        use easypp_core::{layout, project_config};
        let enabled = match (&self.backend, opts.named_environment()) {
            (Some(backend), _) => backend == "reframe",
            (None, Some(name)) => {
                project_config::read(root)?
                    .environment
                    .get(name)
                    .and_then(|profile| profile.test_runner)
                    == Some(project_config::TestRunner::Reframe)
            }
            _ => false,
        };
        if !enabled {
            return Ok(None);
        }
        if opts.cross.is_some() || opts.board.is_some() {
            return Err(
                "ReFrame requires a native host build. Use --backend native for cross targets."
                    .into(),
            );
        }
        let mut checks = Vec::new();
        let dir = root.join("easypp/reframe");
        if self.filter.is_none() && dir.is_dir() {
            for path in layout::walk_checked(&dir) {
                let path = path.map_err(|e| format!("cannot list ReFrame checks: {e}"))?;
                if path.extension().is_some_and(|ext| ext == "py") {
                    checks.push(path);
                }
            }
        }
        Ok(Some(checks))
    }

    pub fn matches(&self, name: &str) -> bool {
        self.filter
            .as_deref()
            .is_none_or(|filter| name.contains(filter))
    }

    pub fn no_matches(&self) -> String {
        match &self.filter {
            Some(filter) => format!("no tests found matching '{filter}'"),
            None => "no tests found".to_owned(),
        }
    }
}

#[derive(Args)]
pub struct ReportArgs {
    /// Write a JSON report of the build environment and selected dependencies.
    #[arg(long)]
    pub report: bool,
    /// Check the build environment against a saved report before compiling.
    #[arg(long, value_name = "REPORT", conflicts_with = "report")]
    pub frozen: Option<PathBuf>,
}

#[derive(Subcommand)]
pub enum DependencyAction {
    /// Add packages to easypp.conf with a provider flag, or to conanfile.txt by default.
    #[command(
        after_help = "Examples\n  easypp deps add zlib/1.3.1 --release\n  easypp deps add --vcpkg fmt\n  easypp deps add --mxe zlib --target x86_64-w64-mingw32.static"
    )]
    Add {
        #[command(flatten)]
        provider: PackageProvider,
        /// Provider-specific package specifications, such as zlib/1.3.1 for Conan.
        #[arg(required = true, value_name = "PACKAGE")]
        references: Vec<String>,
        #[command(flatten)]
        install: ConanArgs,
    },
    /// Install source dependencies from easypp.conf and any selected package manifest.
    #[command(after_help = "Example: easypp deps install --release")]
    Install(ConanArgs),
}

#[derive(Args)]
#[group(multiple = false)]
pub struct PackageProvider {
    /// Record Conan references such as fmt/11.0.2.
    #[arg(long)]
    conan: bool,
    /// Record vcpkg port names such as fmt.
    #[arg(long)]
    vcpkg: bool,
    /// Record Spack specs such as hdf5+mpi.
    #[arg(long)]
    spack: bool,
    /// Record MXE recipe names for the selected --target.
    #[arg(long)]
    mxe: bool,
}

impl PackageProvider {
    pub fn selected(&self) -> Option<easypp_core::project_config::DependencyManagerKind> {
        use easypp_core::project_config::DependencyManagerKind::*;
        [
            (self.conan, Conan),
            (self.vcpkg, Vcpkg),
            (self.spack, Spack),
            (self.mxe, Mxe),
        ]
        .into_iter()
        .find_map(|(on, provider)| on.then_some(provider))
    }
}

#[derive(Args)]
pub struct ConanArgs {
    /// Ask Conan to build package binaries that are unavailable.
    #[arg(long)]
    build_missing: bool,
    #[arg(last = true, hide = true, value_parser = ["--build=missing"])]
    args: Vec<String>,
}

impl ConanArgs {
    pub fn into_flags(mut self) -> Vec<String> {
        if self.build_missing && self.args.is_empty() {
            self.args.push("--build=missing".into());
        }
        self.args
    }
}
