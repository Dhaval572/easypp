// Build from the repository root: typst compile paper/main.typ paper/easypp.pdf
// Blockfall data: eval/results.txt. KMines: eval/kmines-lines.txt. HPC: eval/hpc/.

#set document(
  title: "From the Classroom to MPI: Evaluating Convention-Based C++ Builds with easypp",
  author: "Tomaz Canabrava",
)
#set page(paper: "a4", margin: (x: 2.2cm, y: 2.5cm), numbering: "1")
#set text(font: "Libertinus Serif", size: 11pt, lang: "en")
#set par(justify: true)
#set heading(numbering: "1.1")
#show "C++": it => box(it)
#show link: set text(fill: rgb("#1a5fb4"))
#show table: set text(size: 9.5pt)
#show table: set par(justify: false)
#show raw.where(block: true): set text(size: 8.5pt)
#show raw.where(block: true): block.with(fill: luma(246), inset: 7pt, radius: 2pt, width: 100%)
#set table(stroke: 0.5pt + luma(180), inset: 5pt)

#let easypp = [_easypp_]

#align(center)[
  #text(17pt, weight: "bold")[From the Classroom to MPI]
  #v(0.2em)
  #text(13pt)[Evaluating Convention-Based C++ Builds with #easypp]
  #v(0.8em)
  Tomaz Canabrava
  #v(0.2em)
  #text(10pt, style: "italic")[Draft, December 2026]
]

#v(1em)

#block(inset: (x: 1.5em))[
  *Abstract.* How much build configuration can C++ projects omit when
  their directory layout identifies targets and their includes identify
  dependencies? We evaluate #easypp on a 12-target SDL2 game, two
  MPI solvers, a sampler and a compression test. The conventions replace
  25–38 lines of Make, CMake or Meson code for the game. After a library extraction, only
  #easypp passes the tests without a build-file edit.

  On one Linux host, two-rank MPI runs produced matching numerical output
  across #easypp, Make with `mpicxx` and CMake with Ninja. For the MPI
  program using FFTW and HDF5, median fresh builds took 1224 ms with
  #easypp, 865 ms with Make and 1915 ms with CMake including configuration.
  Ninja had the lowest median time on unchanged trees. In 12 paired
  trials per package, reducing repeated discovery in #easypp saved a
  median 298 ms for Random123 and 323 ms for zlib on new checkouts
  reusing EasyBuild installations. The compression
  test passed with two zlib versions. Restoring the module at launch
  selected the requested version in both workflows.

  In an offline Slurm experiment, eight revisions sharing a 16 MiB file
  occupied 41.4 MiB with #easypp, 128.1 MiB with full copies and 16.0 MiB
  with hard-linked rsync snapshots. The #easypp total includes a frozen
  worker. These measurements concern build and submission costs. Learning
  outcomes and multi-node performance remain open questions.
]

= Introduction <sec-intro>

A C++ course must choose a compiler, editor and build workflow before
students can compile their first program @canabrava2026. Some courses
use an IDE project format, such as Code::Blocks with a bundled compiler
@mimuw-pk @wroclaw-cpp @kielce-po1. A course using CMake introduces a
second language with its own vocabulary of targets, visibility keywords
and generators @cmake-docs.

Rust shows that another path exists. `cargo new` creates a project, and Cargo
discovers binaries in `src/bin/` and tests in `tests/` without being told
@cargo-targets @rust-book. How far can C++ courses take this approach?
An MPI assignment provides a demanding test. Students need a compatible
library stack and a way to launch ranks. For queued work, they also need
to know which revision ran if they edited the program after submission.

We examine three questions. How much configuration does a fixed layout
replace? What do dependency discovery and installation cost? What does it
cost to preserve the inputs of queued experiments? We contribute

+ #easypp, a Linux build tool that derives targets and dependencies from
  folders, includes and imports. It supplies defaults for compilation,
  testing and framework code generation (@sec-design).
+ A comparison of project tools (@sec-landscape) and a controlled change
  to a game built with CMake, Meson, Make and #easypp (@sec-eval).
+ Paired measurements of MPI builds (@sec-mpi), package installation
  and reuse (@sec-hpc-modules, @sec-zlib), and a change to dependency
  discovery (@sec-replay). We compare four input retention policies (@sec-retention).
  We publish the baselines, scripts and individual observations.

= The C++ build landscape <sec-landscape>

C++ has no build tool defined by the standard, so the ecosystem offers several
families. @tab-landscape summarises them from the point of view of someone
writing their first program with more than one file.

#figure({
  set text(size: 8.5pt)
  show raw: set text(size: 7.5pt)
  table(
    columns: (2.3cm, 1.1fr, 0.95fr, 0.85fr, 1.7fr, 0.95fr),
    align: left,
    table.header[*Tool*][*How the build is described*][*Warnings by default*][*Tests*][*Internal deps*][*New project*],
    [Make], [Makefile: rules, recipes, variables], [None (compiler default)], [By hand], [Listed by hand, link order too], [—],
    [CMake @cmake-docs], [CMake language; generates Make, Ninja or IDE projects], [None (measured, @sec-defaults)], [CTest], [`target_link_libraries`], [— (IDEs generate one)],
    [Meson @meson-options], [`meson.build`, a non-Turing-complete DSL], [`-Wall` (warning level 1)], [`meson test`], [`dependencies:` objects], [`meson init` @meson-commands],
    [Bazel @bazel-cc], [`BUILD` files in Starlark], [Toolchain-defined], [`bazel test`], [`deps = [...]`], [—],
    [xmake @xmake], [`xmake.lua` (Lua)], [Configurable per project], [Test targets], [`add_deps(...)`], [`xmake create`],
    [build2 @build2], [`buildfile` + package manifest], [Configurable], [`b test`], [`import` + `lib{}` prerequisites], [`bdep new`],
    [IDE projects (Code::Blocks, VS)], [XML project file edited through dialogs], [IDE template], [—/plug-ins], [Dialogs], [Wizard],
    [vcpkg @vcpkg, Conan @conan], [Package acquisition only; used together with a build system], [n/a], [n/a], [n/a], [Manifest],
    [Cargo (Rust) @cargo-targets], [`Cargo.toml` + folder conventions], [Lints on], [`cargo test`], [Modules: none; crates: `Cargo.toml`], [`cargo new`],
    [*#easypp*], [*Folder conventions only*], [*`-Wall`* \ *`-Wextra`* \ *`-pedantic`* \ *`-Werror`*, *sanitizers in debug*], [*`easypp test`* (parallel, time limit)], [*Found from `#include`s*], [*`easypp new`*],
  )},
  caption: [Build and project tools from a beginner's point of view. CMake, Meson and Make were measured
  (@sec-eval); the other rows come from each tool's documentation.],
) <tab-landscape>

In our baselines the source names a header and the build description
names the library providing its symbols. The two declarations carry
different information. Explicit build graphs can select between providers,
encode visibility and enforce architectural boundaries. #easypp trades
some of that flexibility for a fixed layout and a set of resolution rules.

= Design of easypp <sec-design>

== One fixed layout

#easypp derives build targets from the project tree. An optional
`conanfile.txt` records external package requirements. The hosted layout
uses the following directories. Kernel modules and firmware add separate
entry points (@sec-targets).

```text
project/
  src/
    libs/<name>/       project library <name>: every .c/.cpp inside it
    bin/<name>.cpp     executable <name>  (or a folder bin/<name>/ for several files)
    tests/<name>.cpp   test <name>: passes when it exits with status 0
    thirdparty/<name>/ third-party code: headers (-isystem), sources compiled
                       without warnings into a library
  build/               created by easypp; never edited
```

A library folder with no source files is a header-only library. Libraries
build as static archives by default. On Linux, `--linkage shared` builds
shared objects from the same folders and includes, and uses a separate build
directory. `easypp new` writes this layout with one library, one program and
one test, plus `.clang-format` and `.clang-tidy` files so the editor agrees
with the tool. Commands include `build`, `run`, `test`, `debug`, `info` (what was discovered),
`clean`, `fmt`, `lint`, `watch` (keeps the editor's compilation database current)
`install` and `export-cmake`. Use `easypp help` for the full command list.

== Discovering dependencies from includes

The tool scans each library, executable and test for `#include` directives. It
resolves each include the way the compiler will, given the include paths #easypp
passes:

+ relative to the including file;
+ under `src/libs`, so a library's header is always written with its folder,
  `#include "board/board.hpp"`;
+ inside `src/thirdparty`.

Only `src/libs` is on the include path, never a library's own folder. A header is
therefore always named together with the library it belongs to, and two
libraries can both have a `utils.hpp` without ambiguity. Including a library's
header by its bare name gets a warning that names the include to write.

If the header belongs to library _L_, the component depends on _L_. Headers that
belong to no library, such as one next to an executable or in `thirdparty`, are
scanned in turn. So a dependency reached through a helper header is still found.
The library graph is sorted topologically. An executable links every library it
reaches, in dependents-first order, which is the order static linking requires.
A cycle between libraries is reported as an error that names the cycle.
#easypp treats it as a layering mistake to fix, not something to work around.

The scan is a line-based reading of `#include` directives, not a full
preprocessor. It does evaluate `#if`, `#ifdef` and `#elif` with three-valued
logic: macros known to be defined with clang on Linux are true, those of other
platforms and compilers (`_WIN32`, `__APPLE__`, `_MSC_VER`) are false, and
everything else is unknown. Only blocks that are certainly off are skipped, so
header guards and feature macros keep working. Macro-expanded includes
trigger a compiler dependency probe with the component's include paths.
Conditional compilation and ambiguous header providers can still lead to
unnecessary or missing dependencies.

== System libraries

On Linux, an include that is not found in the project is looked up in the
compiler's own search path. #easypp obtains that path by asking clang (`clang -v`,
`-print-search-dirs`), so `/usr/include`, `/usr/local/include`, `/usr/lib`,
`/usr/lib64` and multiarch folders are covered without a fixed list. The header
is then mapped to a library by three rules, tried in order:

+ A pkg-config package @pkg-config named like the header: `<SDL2/SDL.h>` maps to
  `sdl2`, `<curl/curl.h>` to `libcurl`, `<zlib.h>` to `zlib`.
+ A package whose private include folder contains the header. For example, `<SDL.h>`
  lives in `/usr/include/SDL2`. When several system packages match, #easypp ranks include directory
  specificity and version. It reads the version from the directory name
  (for example, `gtk-4.0`) rather than interpreting digits in a package name.
+ A `lib<name>.so` or `.a` with the header's name in the library folders, trying
  `lib<prefix>_<module>` first for `<prefix/module...>`. This covers Boost's
  compiled libraries, which ship no pkg-config files (`<boost/json.hpp>` links
  `-lboost_json`). A library outside the linker's defaults also gets `-L` and an
  rpath.

C++ standard library headers and compiler built-ins are excluded. `<math.h>` is
mapped to `-lm`, and `<omp.h>` or any `#pragma omp` line adds `-fopenmp`. A test
that includes GoogleTest or Catch2 without defining `main()` is linked with the
framework's `main` (`gtest_main`, `catch2-with-main`). Flags come from `pkg-config`, which also follows `Requires:`.
Its `-I` flags are turned into `-isystem`, so warnings inside system headers
cannot break a `-Werror` build. Each component gets only the flags of the system
libraries it uses, directly or through internal libraries. System libraries are
linked with `-Wl,--as-needed`, so a wrong guess is dropped by the linker at no cost.
Repeated libraries keep their last position on the link line, which static
linking requires.

*Qt 6.* `<QtWidgets/...>` and bare `<QPushButton>` map to the right Qt module, and
code using Qt is compiled with `-fPIC`, which Qt requires. Qt's code generators
run without configuration: a header or source with `Q_OBJECT` goes through moc, a
`.ui` form through uic, and a `.qrc` resource file through rcc. A library's
resources are linked straight into the programs that use it, because inside a
static archive the linker would drop them. Qt 5 is not supported.

*Qt Quick with C++.* A C++ executable can ship its QML and JavaScript through
Qt resources. If it declares a module URI in `qml/qmldir`, #easypp runs moc and
`qmltyperegistrar` for types annotated with `QML_ELEMENT` or
`QML_NAMED_ELEMENT` @qt-qml-types. The generated registration and
`.qmltypes` metadata connect the C++ declarations to runtime imports and
`qmllint`. Explicit `.qrc` files retain their resource paths. If Qt reports
a missing import and the application fails, `easypp run` preserves the Qt
diagnostic and points to the missing module's package or import path.

*KDE Frameworks 6.* Some KDE libraries publish their dependency metadata only
as installed CMake target exports. #easypp reads their literal include paths,
compile definitions, library locations and public dependencies into the same
header index used for pkg-config. It does not execute project CMake files.
A `.kcfgc` file selects a KConfig schema through `File=`; the tool runs
`kconfig_compiler_kf6` before moc and compilation, tracking both generated
`.h` and `.cpp` outputs. This also covers generated classes requiring moc.
For runtime assets, `data/<application>/` mirrors a shared-data installation;
`run` and `debug` prepend `data/` to `XDG_DATA_DIRS`.

*GLib resources.* When a component contains a `.gresource.xml` manifest,
#easypp runs `glib-compile-resources` to produce C source. Listed assets are
tracked as inputs. The resource object is linked directly into programs so
its startup registration runs, including when the manifest belongs to an
internal static library. GtkBuilder forms remain resource inputs.

== Package acquisition with Conan <sec-conan>

An include identifies an API. It cannot express which package version an
assignment requires. Projects that need reproducible direct requirements can
record those versions in `conanfile.txt`. The manifest declares packages and
options. The source tree still determines which targets use them.

`easypp deps add zlib/1.3.1` records a package after a successful install.
On a fresh checkout, `build`, `run`, `test` and `debug` install missing or
stale dependency metadata for the selected build profile and can build
missing package binaries. #easypp uses Conan 2 on PATH or installs it in a
user-local environment through pipx or uv. It uses the default Conan
profile when available and detects a project-local Clang profile otherwise.
Network access and package build tools may be required on the first run.

Conan's `PkgConfigDeps` generator supplies package and component metadata
@conan-pkgconfig. #easypp reads the resulting `.pc` files from
`build/conan/debug/` or `build/conan/release/`. When a selected Conan package
owns a header, it takes precedence over the system copy. The `info`
command reports that choice. A Conan lockfile can additionally pin the
resolved recipe graph. A change to the lockfile invalidates the installation
metadata. An interrupted dependency installation can be retried on the next
build.

== Scheduling C++ modules <sec-modules>

A named import adds both a compile dependency and, when its provider belongs
to a different library, a link dependency. For example, a program importing
`report` links its owning library and the library that supplies `arithmetic`,
which `report` imports. #easypp compiles providers before their importers.
Clang produces the object and compiled module interface in one invocation
@clang-modules. Each subsequent wave can compile independent sources in parallel.

Source declarations identify module projects. When `clang-scan-deps` is
available, its P1689 output refines named imports using active preprocessor
branches and can find imports in included headers. A source-text pass remains
the fallback for translation units the scanner cannot process before code
generation. Edits to a compiled interface invalidate its users. Changing
the Clang executable invalidates cached interfaces and header units.

Quoted and angle-bracket header imports create Clang PCMs without separate
objects. Imports written inside header units are outside the current
discovery scope. With compatible toolchain sources and a module manifest,
`import std;` and `import std.compat;` build the required interfaces on
demand. The CMake exporter uses module file sets for project-local modules.
Exporting standard-library modules requires CMake 4.5 or newer and Ninja.
The exporter rejects header units @cmake-modules.

== Mixed host and device compilation <sec-cuda>

A `.cu` source selects NVIDIA's `nvcc` and CUDA C++20. C and C++ sources
continue through Clang, so ordinary host code retains the Debug sanitizers.
CUDA sources produce relocatable device code. After compilation and
archiving, the device linker resolves calls across CUDA translation units
and static project libraries. The host link combines the resulting object
with the program and CUDA runtime @nvcc-docs. CMake exports enable CUDA
separate compilation and device linking for the corresponding targets.

The first CUDA build prompts for a target architecture in a terminal. The
recommendation uses the first detected visible NVIDIA GPU and the targets
supported by the installed compiler. Noninteractive builds accept that
recommendation. With no visible GPU they use the toolkit default, so a
build server can compile the project. The selected target is stored in the
project database and passed to both CUDA compilation and device linking.
Changing it through `easypp cuda-arch` invalidates those outputs through their
command stamps. Unchanged C and C++ objects are reused.

== Cross-compilation, kernel modules and firmware <sec-targets>

The ARM64 Linux profile compiles hosted C and C++ programs against a target
sysroot. The same sysroot provides the guest loader prefix when `run` and
`test` use QEMU user mode. Each sysroot has its own output directory and
discovery database.

Kernel modules live in `src/kernel-module/`. A source file that contains
`module_init`, `module_exit` and `MODULE_LICENSE` identifies an entry
point. Separate source files or named subdirectories can define multiple
modules in one project. #easypp delegates compilation and linking to
Kbuild from the selected kernel tree. `test --kernel-build` boots the matching
ARM64 kernel in QEMU and can run a project client after loading its modules.
The dice example keeps the kernel module, a C++ library and a userspace
client in one tree.

Bare-metal images live in `src/firmware/<board>/`. The current Cortex-M3
profile targets QEMU's MPS2 AN385. Its reset handler initializes RAM, calls
the C++ initialization arrays and transfers control to `main()`. A
board-local `startup/` directory can supply the startup sources and a
custom linker script. This lets a course expose the reset sequence and the
memory map when students reach firmware.

== Building and running on a Slurm cluster <sec-hpc>

On a cluster, Lmod selects the active software stack, EasyBuild installs
packages from recipes and Slurm allocates resources @lmod-user
@easybuild-usage @slurm-quickstart. #easypp uses all three. It inherits
`CC`, `CXX` and pkg-config search paths, probes visible modules for
missing dependencies and rejects candidates that unload an active module.
With provisioning enabled it can also request a compatible EasyBuild
recipe. Projects can pin modules and recipes in `easypp.conf`. Automatic
discovery records its choices in `easypp.lock`.
Installed packages remain in the site or user prefix across submissions.

Slurm provides the allocation @slurm-quickstart. Inside an existing
allocation, the first native `easypp run` creates `run.slurm` in the
project root. Subsequent runs reuse the script, including local edits. It
asks `srun` for the allocation's task count when the project includes
`mpi.h`, and otherwise starts one task. OpenMP defaults to the CPUs per
task. A process already in a Slurm step runs its program directly, so MPI
ranks can share the build and avoid launching nested steps.

Batch submission raises a separate question. Slurm transfers the batch
script, while files named by the script ordinarily remain in place
@sbatch. A queued compilation can therefore see a later source revision.
`easypp jobs submit` captures the project inputs and a copy of the running
worker. The first copy of each file goes into a private store indexed by
its SHA-256 digest and executable permission. Subsequent snapshots link
to matching objects. Each task has a private working directory.

For an array, #easypp submits a preparation job and an array with an
`afterok` dependency @sbatch @ulhpc-arrays. Compatible tasks can reuse
the prepared executable. A different CPU or toolchain can require another
build. The history records the source digest, launch files, attempts and
available accounting data. External libraries and the inherited shell
environment can still change between submission and execution.

== A per-project cache <sec-cache>

Compiler and package discovery incur work even for a small project.
#easypp keeps a cache in
`build/easypp.db`, an embedded SQLite-compatible database (Turso). It stores the
system description, which library each system header maps to, each package's
flags, and the `#include` list of each scanned source file. Native builds
can also reuse host discovery across projects. A fingerprint covers the
compiler environment, search paths and package metadata. A mismatch
triggers rediscovery. Checksums on individual records allow the tool to
discard damaged entries.

The first build pays to populate the cache. Later builds reuse the cached
metadata while its fingerprint remains current. If the cache cannot be
opened, #easypp reports the problem and continues by rediscovering the
project. CUDA architecture selection uses the same database even when
discovery caching is bypassed. `easypp clean` removes the saved architecture
with the rest of `build/`.

The discovery cache tracks project metadata. The compilation path can
also reuse compiler outputs through `ccache` or `sccache` when either
tool is available on `PATH`. With both present, ordinary compilation uses
`ccache` and module or header-unit commands use `sccache`.

== Fixed, strict defaults

#figure(
  table(
    columns: (auto, 1fr),
    align: left,
    table.header[*Setting*][*Value*],
    [Compilers], [Clang preferred for C and C++, GCC fallback, and `nvcc` for CUDA translation units. Native C and C++ builds honor `CC` and `CXX`.],
    [Language], [C17, C++23 and CUDA C++20 for project sources],
    [Diagnostics], [`-Wall -Wextra -pedantic -Werror` for project C and C++ sources; CUDA forwards `-Wall -Wextra -Werror` to its host compiler],
    [Profiles], [debug `-O0 -g` with AddressSanitizer and UBSan, undefined behaviour fatal (default); `--release` gives `-O2 -DNDEBUG`],
    [Third-party and system headers], [`-isystem`, so their warnings are not the student's problem],
    [Tests], [in parallel, 60 s limit each, output shown only for failures],
    [Editor support], [`compile_commands.json` @clang-cdb at the project root, kept current by `easypp watch`; `.clang-format` and `.clang-tidy` matching `easypp fmt` and `lint`],
    [Incrementality], [clang depfiles, a command stamp per output, parallel compilation, removal of stale outputs, a per-project discovery cache (@sec-cache)],
  ),
  caption: [Default policies for #easypp projects.],
) <tab-defaults>

Projects share the policies in @tab-defaults. The command line selects the
profile and can disable sanitizers for a Debug build. CUDA architecture
selection records a property of the target hardware (@sec-cuda).

Debug executables also get a small generated file with LeakSanitizer
suppressions for libraries that keep memory until exit on purpose (GTK, GLib,
fontconfig, Qt, SDL, Mesa). A leak report blamed on them would teach students to
ignore the sanitizer.

== Help around the build <sec-help>

*Checking the environment.* `easypp info --check` checks Clang, the C++23 standard
library, the linker and the Debug sanitizer runtime before a student creates
a project. Inside a project it uses dependency discovery to check requirements
such as Qt tools, CUDA development files, OpenMP and Conan setup. It reports
missing requirements and remedies. It leaves the project tree untouched and
installs no packages.

*Errors explained.* After a failed compile or link, the tool's message is kept
and #easypp adds `help:` lines computed from the project. A missing header gets
the right `"library/header"` form, a note that Qt 5 is unsupported, or the
distribution's command for finding the package that provides it. An undefined
reference is matched against the project's files. It may be declared in a header
but defined nowhere, defined with a different signature, or a class member or
destructor without a body. It may be a C function called from C++ without
`extern "C"`, or a function from a library whose header is not included.

*Debugging, formatting, linting.* `easypp debug` starts a program under lldb,
LLVM's debugger, with sanitizer errors set to abort, so the debugger stops at the faulty
access. `easypp fmt` formats with clang-format, and `easypp lint` runs clang-tidy
with checks that find real bugs (use after move, unchecked conversions,
exceptions escaping) without style nagging.

*Moving on.* `easypp export-cmake` writes a `CMakeLists.txt` in which every
folder is the target it was: libraries with their links, programs, CTest tests,
pkg-config packages, OpenMP, Qt with AUTOMOC, AUTOUIC and AUTORCC, the same
warnings and the debug sanitizers. The regression suite checks exported
builds for ordinary projects and selected examples with generated code,
modules or CUDA.

*Installing.* `easypp install` places executables, library artifacts and
XDG data under `/usr/local` or falls back to `~/easypp` when permissions
block the system prefix. The user prefix gets a launcher with the runtime
environment. Replacing an existing file in a directory owned by the user
requires `--override`. The install transaction backs up replaced files
and recovers interrupted updates.

== Implementation workspace <sec-workspace>

A Cargo workspace builds one `easypp` executable. The root crate owns
command dispatch and end-to-end tests. Its five library crates group the
shared project and toolchain conventions (`easypp-core`), library discovery
and framework generators (`easypp-deps`), project discovery and incremental
compilation (`easypp-build`), firmware and kernel targets
(`easypp-platforms`), and cluster modules and launches (`easypp-hpc`).
The repository's `CODEMAP.md` traces these dependencies and the command
paths. At revision `83b869f`, `cloc crates src` (v2.10) counts 28,371
Rust code lines, including unit tests in the implementation modules.

= Evaluation <sec-eval>

== Blockfall comparison

The test project is _Blockfall_, an original falling-block game written for this
evaluation and shipped with #easypp as an example. It has 7 internal libraries (2
of them header-only), 1 executable, 4 test programs and one system dependency, SDL2.
Its dependency structure is deliberately layered:
`render` → `game` → {`bag`, `board`} → `pieces`. The header-only `pixelfont` includes `<SDL2/SDL.h>` in its header, and `render.hpp` only forward-declares
SDL, so the tool must find the SDL dependency transitively.

For CMake, Meson and Make we wrote the shortest idiomatic build description we
could that reproduced #easypp's behaviour at the time. That means the same flags, C++23,
sanitizers in debug builds, tests registered with the tool's test runner, and
SDL2 through pkg-config. The CMake version uses modern target-based commands. All
files are in `eval/`. `eval/run.sh` reruns the Blockfall measurements from fresh
source copies. The archived output in `eval/results.txt` comes from 20 November
2026 and predates Conan support, module support and the addition of `-Wextra`. The versions were Clang 23.1.5, CMake 4.5.0 (Ninja
generator), Meson 1.12.1, Ninja 1.13.2 and GNU Make 4.4.1, on a 16-thread Linux machine.

== Build code a student must write <sec-size>

#figure(
  table(
    columns: (auto, auto, auto, 1fr),
    align: (left, right, right, left),
    table.header[*Tool*][*Lines*][*Words*][*Build-language vocabulary used*],
    [CMake], [38], [102], [17 commands, e.g. `add_library`, `target_link_libraries`, `target_include_directories`, `pkg_check_modules`, `enable_testing`, `add_test`; the `PUBLIC`/`PRIVATE`/`INTERFACE` keywords; imported targets (`PkgConfig::SDL2`)],
    [Meson], [25], [124], [9 functions (`static_library`, `declare_dependency`, `dependency`, `include_directories`, …) and 5 keyword arguments (`link_with:`, `dependencies:`, …)],
    [Make], [35], [171], [rules, pattern rules, automatic variables (`$@ $< $^`), `patsubst`/`call`/`shell`, depfile inclusion; library order written by hand],
    [#easypp], [0], [0], [the folder layout],
  ),
  caption: [Size of the build description for Blockfall (non-blank, non-comment lines).],
) <tab-size>

The build descriptions are short in absolute terms. What matters for teaching is
what each line asks the student to understand. The CMake file's 38 lines use 17
different commands, a three-way visibility system and, for the sanitizers,
generator expressions (`$<$<CONFIG:Debug>:...>`). Meson needs two objects per
library: the library itself and a `declare_dependency` that carries its include
path and link to users. The Makefile must list the libraries in a valid static
link order. Getting that wrong is a classic source of confusing errors. None of
these concepts is about C++.

== Adding a library <sec-change>

The most common structural change in a student project is extracting code into a
new library. We simulated it: a new library `score` (one header, one source file)
takes over the scoring table from `game`, and `game.cpp` includes
`"score/score.hpp"`. We then rebuilt with each tool *before* editing any build
file, as a student would.

#figure(
  table(
    columns: (auto, 1.6fr, auto, auto),
    align: (left, left, center, center),
    table.header[*Tool*][*Result before editing the build*][*Fix: lines added*][*changed*],
    [CMake], [link error: #raw("undefined reference to `blockfall::line_score(int, int)'")], [3], [1],
    [Meson], [same link error], [4], [2],
    [Make], [same link error], [2], [1],
    [#easypp], [builds; all tests pass], [0], [0],
  ),
  caption: [Extracting a new library without touching the build description.],
) <tab-change>

The failure is the same in all three tools, and it is the one that confuses
beginners most. The code compiles, because the header is found through an include
path the project already has, and then fails at link time with a message about an
undefined symbol in an object file. The student did nothing wrong in C++. They broke
a rule of a second language they may not know exists. The fix is small (three to
six lines) but needs the right words: the new library's name in the
`game` link line, in the correct position for Make. With #easypp, creating the
folder is the whole change. `easypp info` shows the new edge in the graph:
`game uses: bag, board, score`.

== What minimal set-up gives you <sec-defaults>

Most build tutorials start with the smallest possible build file. We built the
following program with the minimal set-up of each tool. That is a three-line
`CMakeLists.txt` (`cmake_minimum_required`, `project`, `add_executable`), a
two-line `meson.build`, and Make's built-in rule (`make main`, with `CXX=clang++`).

```cpp
int main(int argc, char*[]) {
    int total;                       // never initialised
    for (int i = 0; i < argc; ++i) total += i;
    int scores[argc];                // variable-length array: not standard C++
    scores[0] = total;
    std::printf("__cplusplus = %ld, score = %d\n", __cplusplus, scores[0]);
}
```

#figure(
  table(
    columns: (auto, auto, 1.3fr, auto),
    align: (left, center, left, center),
    table.header[*Set-up*][*Built?*][*Diagnostics*][*Standard used*],
    [CMake, 3 lines], [yes], [none], [C++17 + GNU extensions],
    [Make, built-in rule], [yes], [none], [C++17 + GNU extensions],
    [Meson, 2 lines], [yes], [2 warnings (`-Wuninitialized`, `-Wvla-cxx-extension`)], [C++17 + GNU extensions],
    [#easypp, file in `src/bin/`], [*no*], [2 errors, same checks], [C++23],
  ),
  caption: [Minimal projects compiling a program with two beginner mistakes. The standard
  is read from `__cplusplus` (201703 means C++17); without a flag, clang compiles
  `gnu++17` @clang16-notes.],
) <tab-minimal>

CMake and Make hand the compiler's defaults straight to the student. Those are no
warnings, and a C++ dialect two revisions behind the current standard, with GNU
extensions on, so the non-standard array compiles silently. Meson is better: its
default warning level shows both problems, but as warnings the program still
builds and runs. Each of these tools can be configured to behave like #easypp
(@sec-size shows how). The point is that the student, or the teacher on the
student's behalf, has to know to ask.

== Build time

#figure(
  table(
    columns: (auto, 1.6fr, auto, auto),
    align: (left, left, right, right),
    table.header[*Tool*][*Commands from a clean checkout to tested*][*Clean (s)*][*No-op (s)*],
    [CMake], [`cmake -S . -B build -G Ninja`, `cmake --build build`, `ctest --test-dir build`], [1.82], [0.025],
    [Meson], [`meson setup build`, `meson test -C build`], [2.34], [0.244],
    [Make], [`make -j16 all`, `make test`], [1.33], [0.025],
    [#easypp], [`easypp build`, `easypp test` (or just `easypp test`)], [2.18], [0.024],
  ),
  caption: [Clean configure + build + test, and a no-op rebuild; median of three runs.],
) <tab-time>

All four tools are fast enough for a project of this size; with sanitizers on,
every clean build takes 1.3–2.3 s. #easypp is slower than CMake and Make on the
first build and also fills its discovery cache in that run (@sec-cache).
Its no-op rebuild is close to CMake and Make in this measurement. These
timings cover the Blockfall workflow. First-time package acquisition and
module compilation are separate workloads.

== An existing KDE application: KMines <sec-kmines>

Blockfall was written for this evaluation. To test an existing application's
requirements, we imported KDE's KMines at revision
`dbb447ca171469a55a5efbadbcbb480331dc7a38` into `examples/kmines`.
Its build exposed two missing capabilities: KDE library discovery without
pkg-config metadata and KConfig code generation. Both were added to #easypp;
there is no preparation script or replacement project build file.

The source adaptation moves the executable into `src/bin/kmines` and themes into
`data/kmines/themes`. Theme entries refer to the original SVG files instead of
compressed build outputs. Version and logging declarations become ordinary
source files; explicit header-moc includes are removed because #easypp compiles
those outputs separately. A deprecated spinbox in the UI is replaced by
`QSpinBox`; the form uses no plural suffix formatting.

#figure(
  table(
    columns: (1fr, auto, auto),
    align: (left, right, right),
    table.header[*Project build description*][*Physical lines*][*Non-blank, non-comment*],
    [Upstream: six CMake files], [258], [210],
    [Adapted KMines: build files], [0], [0],
    [Difference], [−258], [−210],
  ),
  caption: [KMines project build-file count at the pinned revision. Presets, CI and
    packaging files are excluded. Counts and reproduction instructions:
    `eval/kmines-lines.py` and `eval/kmines-lines.txt`.],
) <tab-kmines-size>

These lines move responsibility into the shared tool. The KDE implementation
adds 465 and deletes 13 physical lines across seven Rust files: a net increase
of 452, including unit tests. A further 41 lines add an end-to-end KConfig test.
These implementation counts include blanks and comments and exclude pre-existing
debugger edits; they use a different denominator from the effective build-file
count in @tab-kmines-size.

From a clean build directory, `easypp build` generates KConfig, moc, uic and rcc
outputs and links KMines with the normal debug sanitizers. `easypp run` launches
the game with its local themes. The KConfig regression test checks schema edits,
no-op builds, recovery when either generated output is deleted, and a generated
class requiring moc. An exported CMake project also builds.

This is a build-and-launch case study, not an installation-equivalence claim.
The upstream CMake files also handle installation, translations and
documentation. Those features are not reproduced here, and the source changes
above are part of the adaptation cost. The installed metadata reader supports
literal properties, not arbitrary CMake code or generator expressions. One
application demonstrates this path; it does not establish compatibility with
KDE software in general.

== Further capability checks <sec-capabilities>

These examples check specific behaviours alongside the controlled Blockfall
comparison. They have different inputs and success criteria.

#figure(
  table(
    columns: (1fr, 1.35fr, 2fr),
    align: left,
    table.header[*Example*][*What was exercised*][*Observed result*],
    [GNOME VTE GTK 4 demo], [Upstream demo and GLib resource generation],
    [Clean build, desktop launch and CMake export succeeded. The demo links an installed VTE widget library.],
    [Compressed JSON], [Pinned zlib, nlohmann/json and GoogleTest via Conan],
    [Build and tests passed. Clang depfiles and linker tracing showed that the selected headers and archives came from Conan even with system copies installed.],
    [C++ named modules and header units], [Partitions, imports between libraries, and reuse of compiled headers],
    [Build and incremental regression tests passed. An interface edit rebuilt importers, and a compiler change invalidated cached module interfaces.],
    [Standard library modules], [`import std` and `import std.compat` on Clang 23.1.5 and libstdc++ 16],
    [The demo printed 42 and the test passed. CMake export also built and passed its test with CMake 4.5 and Ninja.],
    [Qt Quick counter], [Named QML module exposing a C++ type],
    [The native and exported CMake applications loaded the module. Linting detected an invalid reference to a C++ property.],
    [CUDA Game of Life], [CUDA evolution, GTK 4 display and an OpenMP reference],
    [The GTK window opened and advanced. On an RTX A500, the CUDA board matched the CPU reference cell for cell over 24 generations. A separate cross-library kernel wrote 42 in both native and CMake builds.],
  ),
  caption: [Capability demonstrations. These checks did not measure cross-tool build performance or learning outcomes.],
) <tab-capabilities>

The repository test suite builds fresh copies of projects from the
pinned example catalog. It runs the available userspace targets when optional kernel
headers or the bare-metal toolchain are absent. CI needs the CUDA Toolkit
for compilation and device linking. GPU execution and graphical launch
were checked separately.

The VTE demo is from revision `f2223e45d7f04c5383c59e76772501f0ed4215bc`.
It exposed two needs shared by GTK applications: generating resources and
selecting the GTK 4 library when both generations provide the same header.
The adaptation builds the demo with the installed widget library and retains
its original UI resources. The example records its source changes and
toolchain requirements in `desktop/gtk/vte/README.md` in the example catalog.

== Earlier cluster demonstrations <sec-hpc-checks>

The Mandelbrot example divides image rows over MPI ranks, computes escape
iterations on CUDA and uses OpenMP to color pixels on the host. On Iris,
the automatic launcher ran two MPI ranks and four OpenMP threads on a
single Tesla V100. A second run reused an edited `run.slurm` and produced
a byte-identical image. This check preceded the workspace split.

After the split, a locally built static executable compiled and ran the
MPI/OpenMP fixture on Aion with two ranks and four OpenMP threads inside
an existing Slurm step. It also wrote the launcher. The post-split Iris
allocation timed out before the GPU check started.

The cluster checks were functional demonstrations. Local tests used
one Linux host and #easypp `83b869f` except where noted.

#include "hpc.typ"

== Rebuilding easypp itself <sec-tool-rebuild>

#block(breakable: false)[
  On one development machine, the median of three warm
  `cargo build --offline --locked` runs after equivalent edits to a CLI
  diagnostic fell from 1.16 s to 0.87 s after the workspace split. The runs
  used Rust 1.100.1 with the compiler wrapper disabled. Cargo rebuilt only
  the CLI crate after the split. These timings cover incremental builds of
  #easypp itself. The Blockfall results measure builds of a C++ project.
]

= Implications for teaching <sec-teaching>

*Teaching the build graph.* Sweller distinguishes the cognitive load
inherent to a task from the load imposed by its presentation @sweller1988.
A C++ course can introduce libraries, headers, translation units and
linking before introducing the syntax of a build language. Students can
examine the compiler and linker commands from `easypp build -v` and relate
each archive to a folder in their project. The following exercises are
teaching proposals. We have yet to test their effects on learning.

*Making dependencies visible.* In Spectral, students can trace the
dependency on FFTW from the solver's include to the final executable.
Changing only the solver offers a concrete exercise. Students predict
which compilation and link commands will run, then compare their
predictions with the verbose build log and the CMake baseline in @tab-mpi.
The same example separates a build choice (which MPI library to link)
from a launch choice (how many ranks to request).

*Feedback during compilation.* The two examples in @tab-minimal show
how warning policies affect which errors reach the student at compile
time. Students can compare the diagnostics under the compiler defaults
and under the course's C++23 settings, then identify the uninitialised
read and the language extension. For link errors, #easypp can point to
a declaration with no matching definition (@sec-help).

*Runtime diagnostics.* Debug builds enable sanitizers that can report
out-of-bounds accesses, use after free, leaks and signed overflow on
executed paths. A student can inspect a failing access in `easypp debug`.

*Editor integration.* An editor using clangd can read the compiler flags
and include paths from the generated `compile_commands.json`. This lets
students inspect the same translation units from the editor and terminal.

*Tests are a folder.* A test is a program in `src/tests` that exits with 0. This
needs no framework and no registration step, so testing can be introduced in the
first weeks. Blockfall's four test programs check its rules without linking SDL,
which also shows students why separating logic from presentation pays off.

*Moving to CMake.* Students can generate a build description for a
familiar project with `easypp export-cmake`. They can then match each
library folder to its `add_library` declaration and trace the discovered
dependencies in `target_link_libraries`.

= Limitations and threats to validity <sec-limits>

*Scope of the tool.* The experiments use Linux and Clang. Basic Windows
and macOS support is experimental. CUDA
builds also require NVIDIA's toolkit and select one architecture per project.
Running CUDA code requires a compatible GPU and driver. System
dependencies can come from the host, a package manager or a site stack. Conan adds
a recoverable package setup path, with a first-run cost and a dependency on
package and recipe availability. The fixed layout exposes build-wide linkage
and a conventional installation layout. Per-target flags and arbitrary
installation rules remain outside its scope. The cross-target examples
in @sec-targets cover ARM64 Linux and a Cortex-M3 board. Cluster
autodiscovery depends on a compatible site stack.
Module support covers
project-local imports and standard library manifests supplied by the
toolchain. External named C++ modules require additional integration.
Named QML support currently covers one module at version 1.0 per executable.
The Qt runtime modules must be available when the application runs.

*Heuristics.* Include discovery uses compiler probes for macro includes and skips only
preprocessor branches that it can prove inactive. Dependency scanning gives
named-module projects a compiler view of imports when available. Installed
package variants can expose the same headers, so automated ownership
resolution can be ambiguous. `easypp info` shows which packages were chosen.
The discovery cache uses metadata timestamps. Adding headers inside an
existing include subtree can require a clean rebuild to refresh discovery.

*Measurements.* The controlled comparisons use Blockfall, two MPI
programs, a sampler, a compression test and a local array of short tasks.
KMines is a separate build-and-launch case study with source
adaptation and a narrower scope than its upstream installation build.
The same project supplied #easypp and the baselines. This creates a risk
of author bias, so we publish the build files for independent review. Line
counts describe the supplied implementations. Alternative scripts, imported
targets and site templates could change the counts. Blockfall timings
are historical medians of three runs. The HPC comparisons use a different
revision, workloads and protocols, so we report the series separately.

*External validity of the HPC results.* Both MPI programs fit on one
host. The paired observations share a machine and its caches. No inference
about parallel speedup, energy use or queue delays follows from them.
Each module experiment used one package with local sources. Hierarchical
module trees, network transfers and larger dependency graphs could change
the results. The zlib version difference depends on the host library
and loader configuration. Equal version strings alone cannot establish
binary identity. The submission recorder checks arguments and local files.
A live controller, parallel filesystem and site quotas could change costs.

*Learning outcomes.* Whether removing build notation improves learning
remains a hypothesis. A controlled study could assign the same exercises
to groups using CMake and #easypp. Outcomes could include time to the
first working multi-library program, error categories and the accuracy
of students' explanations of the linker's role.

= Conclusion <sec-conclusion>

For a small C++ project, a directory can identify a target and an include
or import can identify a dependency. In Blockfall, these conventions replace
25–38 lines of build code and let the library extraction pass without editing
a second description. Strict defaults reject both beginner mistakes in the
minimal compiler exercise. The framework, Conan, module, QEMU and cluster
examples show how the workflow can extend to later assignments.

For both MPI programs, #easypp eliminated project build files and took
less time on fresh builds than CMake with Ninja. Make had the lowest
median fresh time and Ninja the lowest unchanged time.

Both the shell workflow and #easypp reused EasyBuild installations
across projects. The shell workflow was faster in the original comparison.
#easypp recorded the discovered module and could restore the selection
at launch. The zlib experiment shows why a
reproducibility check should record loaded library versions alongside results.

The rsync workflow achieved the lowest storage cost among policies that
retained every revision. #easypp also retained the worker executable and
experiment records. A follow-up on a shared cluster should measure metadata
traffic, provisioning and time from allocation to the first application step.

The educational hypothesis is that students can learn translation units,
libraries and linking before learning build-language syntax. CMake export
gives them a way to inspect the corresponding targets in a project they
already know. Testing that teaching sequence with students is the next step.

#v(1em)
*Availability.* The implementation is MIT-licensed. Find it in `src/` and
`crates/`, with a navigation guide in `CODEMAP.md`. Tests and evaluation
artifacts are in `tests/` and `paper/eval/`. The HPC baselines, raw
measurements and reproduction instructions are in `paper/eval/hpc/`.
The examples are in the
#link("https://github.com/tcanabrava/easypp-examples")[example catalog].
The presentation is in `slides/main.typ`.

#bibliography("refs.yml", style: "ieee")
