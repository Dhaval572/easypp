# easypp code map

The root `easypp` crate parses commands and chooses when to discover, build,
and launch a project. [Command definitions](src/cli.rs) · [Command dispatch](src/main.rs)

## Crate dependencies

Each arrow points from a crate to a direct workspace dependency.
Only Linux builds of the CLI depend on `easypp-hpc` and `easypp-experiments`.

```mermaid
flowchart TD
    cli["easypp · CLI"]
    build["easypp-build · discovery and compilation"]
    deps["easypp-deps · libraries and code generators"]
    provision["easypp-provision · package managers and source dependencies"]
    core["easypp-core · project and toolchain conventions"]
    experiments["easypp-experiments · batch jobs and provenance"]
    hpc["easypp-hpc · environment modules and Slurm"]
    packaging["easypp-packaging · CMake and installation"]
    platforms["easypp-platforms · firmware and kernel modules"]
    runner["easypp-runner · program and test execution"]
    cli --> build & deps & core & hpc & platforms & experiments & packaging & runner
    runner --> build & core & deps
    packaging --> build & core & deps
    experiments --> build & core & hpc & provision
    build --> deps & core
    deps --> core & provision
    provision --> core
    hpc --> core & deps
    platforms --> build & core
```

| Crate | Start here |
| --- | --- |
| `easypp-core` | `layout` finds and locks the project root. `source` classifies files and scans source text. `options` selects build directories, and `toolchain` chooses compilers and flags. [Crate modules](crates/core/src/lib.rs) |
| `easypp-provision` | `dependency` prepares Git and local sources alongside Conan, vcpkg, and Spack metadata. [Crate modules](crates/provision/src/lib.rs) |
| `easypp-deps` | `system` maps headers to libraries and flags. `qt` and `kde` recognize framework inputs and tools. [Crate modules](crates/deps/src/lib.rs) |
| `easypp-build` | `project` discovers targets and dependencies. `builder` creates and executes the build plan. `cache` stores discovery results. [Crate modules](crates/build/src/lib.rs) |
| `easypp-runner` | `Stage` keeps executables, libraries, and generated data available across rebuilds. `testrun` shares staging and reports between native tests and the [ReFrame adapter](crates/runner/src/testrun/reframe.rs). [Runtime and debugging](crates/runner/src/lib.rs) |
| `easypp-packaging` | CMake export and native installation use the same library metadata and header selection. [Crate modules](crates/packaging/src/lib.rs) |
| `easypp-platforms` | `firmware` builds board images. `kernel` delegates module builds to Kbuild and assembles the QEMU kernel-test guest. [Crate modules](crates/platforms/src/lib.rs) |
| `easypp-experiments` | `submit` freezes inputs and schedules work. The worker, history, and archive modules handle the job lifecycle. [Crate modules](crates/experiments/src/lib.rs) |
| `easypp-hpc` | `hpc` replays project environment settings and `easypp.lock`. `discovery` checks headers and tools against the active stack, then probes candidate modules. `slurm` manages allocations, builds on one task, and generates or reuses the project launcher. [Crate modules](crates/hpc/src/lib.rs) |

## From command to executable

1. **Dispatch.** For a hosted build, `run` parses build options, finds the
   project root, and selects the environment under the project lock. A native
   `run` releases the lock before starting Slurm so the build step can acquire
   it. Ranks with a prepared executable bypass the lock.
   `clean` and `fmt` take the same lock and skip compiler and dependency
   discovery. [CLI dispatch](src/main.rs)
2. **Discovery.** The CLI prepares Git and local source dependencies before
   HPC discovery so Lmod can see the project's vendored headers. Native HPC
   builds apply pinned modules first. The CLI then checks the selected native
   package manager and installs missing or stale dependencies when allowed.
   Lmod searches for remaining requirements using the same managed packages
   as the build. Without package overlays, the [header probe](crates/hpc/src/discovery.rs)
   and native build can share the [host snapshot](crates/deps/src/system/discovery.rs).
   `project::load_selected` opens the project cache when enabled
   and calls `discover`. The latter turns `src/libs`, `src/bin`, `src/tests`, and
   `src/thirdparty` into a `Project`, classifies includes as project or
   system dependencies, and computes library order. [Project discovery](crates/build/src/project.rs)
3. **Build.** `builder::build_targets` creates a `BuildPlan`, runs code
   generators, writes `compile_commands.json`, compiles out-of-date inputs,
   and produces libraries and executables. `up_to_date` compares the command
   stamp and input timestamps. Compiler depfiles supply header inputs.
   [Build engine](crates/build/src/builder.rs) · [Build plan](crates/build/src/builder/plan.rs) · [Incremental compilation](crates/build/src/builder/compile.rs) · [Depfile parser](crates/core/src/depfile.rs)
4. **Launch.** `run_bin` and `run_tests` stage local executables before
   releasing the project lock. The test runner keeps the stage alive while
   it runs tests in parallel, enforces timeouts, and captures output and exit status.
   Firmware runs use the same [temporary directory helper](crates/core/src/generated.rs)
   to keep private image copies available to QEMU or the flasher.
   [Run and test dispatch](src/main.rs) · [Test runner](crates/runner/src/testrun.rs)

The discovery cache lives at `<build-dir>/easypp.db`. Objects, generated
sources, and linked outputs live under the selected profile directory,
typically `build/debug` or `build/release`. The compilation database lives
at the project root. [Cache](crates/build/src/cache.rs) · [Build directories](crates/core/src/options.rs)

## Where to make changes

| Area | Entry points |
| --- | --- |
| CLI options, project creation, and diagnostics | [Clap arguments](src/cli.rs) · [Project templates](project-templates/default/) · [Template installation](src/project_templates.rs) · [Toolchain checks](src/doctor.rs) · [API documentation](src/documentation.rs) · [Job commands](src/jobs.rs) |
| Folder conventions and source scanning | [Layout and locking](crates/core/src/layout.rs) · [Source classification](crates/core/src/source.rs) · [Project include discovery](crates/build/src/project/includes.rs) · [Preprocessor conditions](crates/core/src/cond.rs) |
| Header-to-library resolution | [`System::resolve` and dependency flags](crates/deps/src/system.rs) · [Compiler and pkg-config discovery](crates/deps/src/system/discovery.rs) |
| Dependency provisioning | [Manager selection](crates/provision/src/dependency.rs) · [Git and local sources](crates/provision/src/dependency/sources.rs) · [Conan](crates/provision/src/conan.rs) · [vcpkg and Spack](crates/provision/src/dependency/manifests.rs) |
| Code generators (Qt, QML, KConfig, D-Bus, Wayland, translations, GResource, Flex/Bison, gettext) | [Steps, stages and output roles](crates/deps/src/codegen.rs) · [Per-component inputs, needs and plan](crates/deps/src/codegen/inputs.rs) · [Tool lookup and install hints](crates/deps/src/codegen/tools.rs) · [Running generators](crates/build/src/builder/plan.rs) · [Qt](crates/deps/src/qt.rs) · [KDE](crates/deps/src/kde.rs) |
| Compiler flags, linkage, and compiler caches | [Toolchain selection](crates/core/src/toolchain.rs) · [Compiler commands](crates/build/src/builder/compile.rs) · [Linking](crates/build/src/builder.rs) · [ccache and sccache selection](crates/core/src/compiler_cache.rs) |
| C++ modules, header units, and CUDA | [C++ module graph](crates/build/src/modules.rs) · [Module and header-unit compilation](crates/build/src/builder/compile.rs) · [CUDA toolkit and architecture selection](crates/build/src/cuda.rs) |
| Linux cross targets, firmware, and Linux kernel modules | [Linux sysroot and QEMU user mode](crates/core/src/cross.rs) ([target catalog](crates/core/src/targets.toml)) · [Firmware startup and linking](crates/platforms/src/firmware.rs) ([board catalog](crates/platforms/src/firmware/boards.toml), [board.toml resolution](crates/platforms/src/firmware/board.rs)) · [Kbuild and QEMU kernel tests](crates/platforms/src/kernel.rs) |
| Build reports and frozen builds | [Build environment and comparison](crates/build/src/report.rs) |
| Batch experiments | [Submission and worker](crates/experiments/src/lib.rs) · [Frozen inputs and workspace preparation](crates/experiments/src/snapshot.rs) · [Local supervisor](crates/experiments/src/local.rs) · [Array records](crates/experiments/src/records.rs) · [History](crates/experiments/src/history.rs) |
| Experiment storage | [Usage and cleanup](crates/experiments/src/storage.rs) · [Archive and restore](crates/experiments/src/archive.rs) |
| Slurm batch execution | [Scheduler commands](crates/hpc/src/slurm/batch.rs) · [Restarts and failed starts](crates/experiments/src/attempts.rs) · [Accounting](crates/experiments/src/accounting.rs) |
| HPC modules and Slurm | [Module discovery and replay](crates/hpc/src/hpc.rs) · [Slurm invocation](crates/hpc/src/slurm.rs) · [Launcher template](crates/hpc/src/run.slurm) |
| Package metadata | [Headers, CMake packages and pkg-config files](crates/packaging/src/package.rs) |
| Installation and rollback | [Prefix and XDG layout](crates/packaging/src/install.rs) · [Linux transaction](crates/packaging/src/install/transaction.rs) · [macOS and Windows folders](crates/packaging/src/install/folder.rs) · [macOS dylib relocation](crates/packaging/src/install/macos.rs) |
| Editor integration, linting, and CMake export | [Watch loop](src/watch.rs) · [Format and lint](src/tools.rs) · [CMake export](crates/packaging/src/export.rs) |

## Tests and examples

- Unit tests live beside their implementation. Run one crate’s tests with
  `cargo test -p easypp-build` or pick another package name from the
  [workspace manifest](Cargo.toml).
- The CLI integration suite runs the built `easypp` binary in temporary
  projects. `examples_build_and_pass_their_tests` copies each project under
  the [example catalog](https://github.com/tcanabrava/easypp-examples), builds it from scratch, and runs its tests. The
  [CLI integration suite](tests/cli/) groups tests by feature and keeps
  temporary project helpers in [support.rs](tests/cli/support.rs).
  To run one group, use a filter such as `cargo test --test cli doctor::`.
- The [CI workflow](.github/workflows/ci.yml) lists the toolchain and example
  dependencies and runs the workspace suite with `--include-ignored`.

Representative projects include [Conan JSON](https://github.com/tcanabrava/easypp-examples/tree/main/default/conan/conan-json),
[Qt QML modules](https://github.com/tcanabrava/easypp-examples/tree/main/desktop/qt/qt-qml-module), [KMines](https://github.com/tcanabrava/easypp-examples/tree/main/desktop/kf6/kmines),
[C++ header units](https://github.com/tcanabrava/easypp-examples/tree/main/default/cpp/header-units), [ARM64 userspace](https://github.com/tcanabrava/easypp-examples/tree/main/systems/qemu/qemu-cpp),
[firmware](https://github.com/tcanabrava/easypp-examples/tree/main/embedded/arm/firmware-ticker), [kernel dice](https://github.com/tcanabrava/easypp-examples/tree/main/systems/linux/kernel-dice),
and [HPC Mandelbrot](https://github.com/tcanabrava/easypp-examples/tree/main/hpc/cuda/hpc-fractal).
