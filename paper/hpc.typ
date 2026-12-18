#import "storage.typ": storage-plot, series, size
#let easypp = [_easypp_]
#let builds = json("eval/hpc/builds.json").projects
#let samples(project, tool) = builds.at(project).samples.filter(r => r.tool == tool).sorted(key: r => r.block)
#let quantile(values, q) = {
  let xs = values.sorted()
  let h = (xs.len() - 1) * q
  let low = int(calc.floor(h))
  let high = int(calc.ceil(h))
  xs.at(low) + (h - low) * (xs.at(high) - xs.at(low))
}
#let paired(a, b, value) = {
  let delta = a.zip(b).map(pair => {
    assert(pair.first().block == pair.last().block)
    value(pair.first()) - value(pair.last())
  })
  calc.round(quantile(delta, 0.5))
}
#let median-delta(project, baseline, phase: "fresh") = paired(
  samples(project, "easypp"), samples(project, baseline), r => r.ms.at(phase))
#let interval(values, digits: 0) = {
  let point(q) = calc.round(quantile(values, q), digits: digits)
  [#point(0.5) #text(fill: luma(75), size: 8.5pt)[(#point(.25)–#point(.75))]]
}
#let row(name, project, label, tool) = {
  let runs = samples(project, tool)
  assert(runs.len() == 12)
  (name, label, str(builds.at(project).lines.at(tool)),
   interval(runs.map(r => r.ms.fresh)), interval(runs.map(r => r.ms.unchanged), digits: 1),
   interval(runs.map(r => r.ms.edit)))
}

== Local MPI build comparison <sec-mpi>

We used two heat diffusion programs from the example catalog. _Stencil_
exchanges boundary values at each of 100 steps over 1,027 cells. It has
one translation unit and needs MPI. _Spectral_ evolves a 103 × 257 grid,
uses FFTW in one static library and writes an HDF5 checkpoint with an
xxHash checksum in another. Both check the numerical solution against an
analytic reference. The second program tests whether include-based discovery
can resolve dependencies used inside libraries.

*Baselines.* GNU Make 4.4.1 uses the Open MPI `mpicxx` wrapper with
`OMPI_CXX=clang++` @mpi-wrapper. CMake 4.5.1 configures Ninja 1.13.2 using
`FindMPI` @findmpi. Both baselines obtain the three additional packages
through pkg-config. #easypp infers these dependencies from source.
All use Clang 23.1.7, C++23, `-O2 -DNDEBUG`, the same warning policy
and up to two concurrent build jobs. We count nonblank, noncomment
project build lines. This excludes the command line, installed tool
implementations, scheduler settings and application code. A single
`mpicxx` command would suffice for a one-off Stencil build. The baselines
also support incremental compilation and track header dependencies.

*Protocol.* On 18 December 2026 we tested #easypp `83b869f` and catalog
`2c3b92a` on a 16-thread Intel Core i7-1360P running Arch Linux. We
ran one warm-up pass per tool and program. For each program we then
shuffled two copies of all six tool orders, giving 12 blocks of three
builds. Each trial used a fresh source copy on tmpfs with compiler caching
disabled. Filesystem caches and the user-level discovery cache could persist.
We timed process launch through successful exit with a monotonic clock.
Fresh time includes CMake configuration. Later calls invoke Ninja directly.

#figure(
  table(
    columns: (auto, auto, auto, 1fr, 1fr, 1fr),
    align: (left, left, right, right, right, right),
    inset: (x: 4pt, y: 5pt),
    table.header[*Program*][*Workflow*][*Lines*][*Fresh*][*Unchanged*][*After edit*],
    ..row([Stencil], "stencil", [Make + mpicxx], "make"),
    ..row([], "stencil", [CMake + Ninja], "cmake"),
    ..row([], "stencil", easypp, "easypp"),
    table.hline(stroke: .8pt + luma(100)),
    ..row([Spectral], "spectral", [Make + mpicxx], "make"),
    ..row([], "spectral", [CMake + Ninja], "cmake"),
    ..row([], "spectral", easypp, "easypp"),
  ),
  caption: [Local build wall time in milliseconds. Each cell gives the
    median and the 25th–75th percentiles over 12 trials. The unchanged
    build left objects and executable untouched. Appending a comment to the
    stencil source or the spectral solver recompiled one object and relinked.],
) <tab-mpi>

*Results.* We paired times by block and took the median of the differences.
In all 12 blocks for each program, fresh #easypp builds finished faster
than CMake configuration plus compilation. The median savings were
#(-median-delta("stencil", "cmake")) ms for Stencil and
#(-median-delta("spectral", "cmake")) ms for Spectral. Relative to Make,
#easypp took #median-delta("stencil", "make") and
#median-delta("spectral", "make") ms longer, respectively. Make was faster
in 9 of 12 Stencil blocks and all 12 Spectral blocks.

Once configured, Ninja had the lowest median times both on unchanged
trees and after an edit (@tab-mpi). For Spectral the paired median cost
of #easypp over Ninja was #median-delta("spectral", "cmake", phase: "unchanged") ms
on an unchanged tree and #median-delta("spectral", "cmake", phase: "edit") ms
after an edit. These comparisons include all work performed by each tool.
They cannot isolate the cost of dependency discovery.

Outside the timed intervals we ran each binary with two Open MPI 5.0.11
ranks before and after the edit. All 144 runs from the 12 blocks per program passed
and agreed on standard output within each program. The maximum reported
errors were #raw("4.44089e-15") for Stencil and #raw("2.44249e-15") for
Spectral. Spectral also reported the same field checksum,
`2186db0fa90c57e4`, in every run. We checked that the checkpoint was
nonempty. We did not compare the HDF5 containers byte for byte.

#pagebreak(weak: true)
== Installing and reusing an Lmod module <sec-hpc-modules>

The MPI comparison assumes that all development packages are visible.
How does the workflow change when one is missing? We used EasyBuild
5.4.2 and Lmod 9.5.1 on the same host to install a header-only library
for a small C++ sampler. Its Philox generator @philox produces a fixed
sequence of integer coordinate pairs. The application counts how many
fall inside a quarter circle. The stock `random123-20250226.eb` recipe
installs the headers from a checksum-verified local archive. Download time
and compilation of the library itself are absent from this workload.

*First installation.* Two workflows began with separate empty prefixes.
The Bash baseline invoked `eb --robot random123-20250226.eb`, loaded
`random123/20250226` through Lmod and ran Make @easybuild-usage @lmod-user.
The #easypp project named the same module and recipe in `hpc.conf`.
On finding the module absent, #easypp checked the EasyBuild dry run
before installation, then loaded the resulting module and built the sampler.
Both workflows used Clang 23.1.7 with the release flags from @sec-mpi.
Make invoked the compiler driver once to compile and link. #easypp ran
separate compilation and link commands. Both workflows started with a
known recipe, so the experiment excludes searching the EasyBuild index.

*Reuse.* Each workflow retained its installation. In a new shell the
baseline loaded the module and ran Make. We tested #easypp twice against
its installed prefix with provisioning disabled. One project supplied
the module name in `hpc.conf`. The other began with source alone, so
#easypp had to identify a provider for `<Random123/philox.h>`, check it
with a compile and link probe, and write the selection to `hpc.conf`.

*Protocol.* We discarded one warm-up block and measured 12 blocks of
two installations followed by three reuse trials. Both installation
orders occurred six times and all six reuse orders occurred twice.
Every trial started with a fresh project, an empty user cache directory
and no loaded module. We timed the entire workflow through linking.
Outside the timer, all 60 binaries reported 51,381 hits in 65,536 samples.
We checked the generated module choice and verified that the installed
header and module file kept their inode numbers and change timestamps
throughout reuse.

#let module-data = json("eval/hpc/modules.json").samples
#let runs(tool, phase, data: module-data) = {
  let rows = data.filter(r => r.tool == tool and r.phase == phase).sorted(key: r => r.block)
  assert(rows.len() == 12)
  rows
}
#let times(tool, phase) = interval(runs(tool, phase).map(r => r.ms))
#let difference(tool, baseline, phase) = paired(runs(tool, phase), runs(baseline, phase), r => r.ms)
#let reuse-saving(tool) = paired(runs(tool, "install"), runs(tool, "reuse"), r => r.ms)
#figure(
  table(
    columns: (1fr, auto, auto),
    align: (left, right, right),
    table.header[*Workflow*][*Install and build*][*Reuse and build*],
    [Bash, Lmod and Make], times("shell", "install"), times("shell", "reuse"),
    [#easypp with pinned module], times("pinned", "install"), times("pinned", "reuse"),
    [#easypp with module discovery], [—], times("discover", "reuse"),
  ),
  caption: [Wall time in milliseconds, median (25th–75th percentiles)
    across 12 trials. The discovery variant requires an installed module.
    All reuse trials compile the application from scratch.],
) <tab-modules>

*Results.* The paired median cost of the pinned workflow relative to
Bash and Make was #difference("pinned", "shell", "install") ms on first
installation and #difference("pinned", "shell", "reuse") ms on reuse.
These differences include the build drivers and the additional plan
check on first installation. Within #easypp, discovery added a median
#difference("discover", "pinned", "reuse") ms over loading the recorded
module (@tab-modules). This comparison holds the installed package and
build driver fixed. It measures the combined cost of finding, validating
and recording the provider in a one-module search path. The pinned
variant was faster in all 12 blocks.

Reusing the installation reduced median paired workflow time by
#reuse-saving("shell") ms for the shell baseline and
#reuse-saving("pinned") ms for pinned #easypp. Installation always
preceded reuse, so these differences may include cache warming.
Sharing the prefix let independent projects reuse the package. Recording
the module let them also skip the provider search.

#pagebreak(weak: true)
== Compiled dependencies and runtime versions <sec-zlib>

The sampler uses a header-only library. For a shared library, two further
questions arise. How much time does compiling and installing the dependency
add to the first build? Does the executable load the requested version
when launched from a new shell?

*Workload.* We chose zlib because the host already provided a different
version. Both workflows requested the stock EasyBuild recipe for zlib
1.3.2. The system library was version 1.4. The test program compressed a
deterministic 64 KiB buffer, decompressed it and compared every byte with
the input. It reported the version in the header (`ZLIB_VERSION`) and
the version returned by the loaded library (`zlibVersion()`) @zlib-manual.

*Protocol.* We repeated the two explicit workflows from @sec-hpc-modules.
An unpinned search could legitimately use the host package. We therefore
specified the version in both workflows. EasyBuild used its system
toolchain with GCC 16.2.1 to build zlib with two jobs. Both workflows
compiled the application with Clang 23.1.7. We staged the source archive
and GNU `config.guess` before timing and checked their SHA-256 digests.
After one warm-up block, we ran 12 blocks of two fresh installations and
two reuse trials. Both orders occurred six times in each phase.

#let zlib = json("eval/hpc/roundtrip.json").samples
#let zrun(tool, phase) = runs(tool, phase, data: zlib)
#let zrow(name, tool) = {
  let fresh = zrun(tool, "install")
  let reuse = zrun(tool, "reuse")
  (name, interval(fresh.map(r => r.ms)), interval(fresh.map(r => 1000 * r.eb_build_s)),
   interval(reuse.map(r => r.ms)))
}
#figure(
  table(
    columns: (1fr, auto, auto, auto),
    align: (left, right, right, right),
    table.header[*Workflow*][*First build*][*Of which zlib*][*Reuse*],
    ..zrow([Bash, Lmod and Make], "shell"),
    ..zrow([#easypp with pinned module], "pinned"),
  ),
  caption: [Median wall times in milliseconds (25th–75th percentiles).
    First build includes the time EasyBuild reports for the zlib recipe.
    Reuse builds the application again using the same installed library.],
) <tab-zlib>

#let saving(tool) = paired(zrun(tool, "install"), zrun(tool, "reuse"), r => r.ms)
#let share(tool) = {
  let shares = zrun(tool, "install").map(r => 100 * (r.eb_build_s * 1000) / r.ms)
  calc.round(quantile(shares, .5))
}
*Installation cost.* The median share of first-build time spent inside
the zlib recipe was #share("shell")% for the shell workflow and
#share("pinned")% for #easypp. We computed the fraction per trial before
taking the median. Reuse shortened the workflows by a paired median of
#saving("shell") ms and #saving("pinned") ms, respectively (@tab-zlib).
The header, shared object and module file retained their inode numbers
and change timestamps in every reuse trial. The first-build interval
also includes starting EasyBuild and, for #easypp, checking its plan.

*Variation across blocks.* The middle half of the timings in @tab-zlib
omits a slowdown shared by both workflows. EasyBuild reported 5.05–5.32 s
for the recipe in the first ten blocks and 7.46–8.50 s in the final two.
We retained all observations. The measurements do not identify the cause
of the slowdown.

*Runtime check.* We verified the installed header path in all 48 compiler
dependency files. Outside the timer, we launched each executable twice.
Direct execution in a clean environment loaded the host's zlib 1.4.
For the second launch the baseline explicitly loaded `zlib/1.3.2`
through Lmod. `easypp run --no-provision --release` restored the module
from `hpc.conf`. Both procedures selected version 1.3.2 in every trial,
with no change to the executable's modification time.

All 96 executions recovered the original bytes. A test of the output
alone would have missed the version change. Here Lmod added the library
directory to `LD_LIBRARY_PATH`, which affects the dynamic loader's
search @ld-so. Recording both versions makes that difference observable
even when the two libraries agree on the result.

#pagebreak(weak: true)
== Reducing repeated discovery <sec-replay>

The measurements in @sec-hpc-modules and @sec-zlib include the cost of
identifying available headers. An execution trace of a pinned zlib build
showed that the same compiler and package queries ran on both sides of
a process restart. A fresh project could repeat those queries a third
time while constructing the build graph.

*Change.* We moved the initial header check after activation of the
pinned stack. The probe and the native build can then share a validated
host snapshot (@sec-cache). We also skipped `module use` when the
EasyBuild module directory already headed the search path. Candidate
modules still require fresh validation. Both revisions check the
EasyBuild plan before provisioning a missing module.

*Comparison.* We compared the original release binary (`83b869f`) with
revision `94bb577` on the same host. Both read identical project files
and selected the same module and recipe. Each used its own installation
prefix with the module directory first on `MODULEPATH`. For each package
we discarded a warm-up block and measured 12 blocks. Both execution
orders occurred six times each, shuffled separately for installation
and reuse. This comparison pairs the two revisions directly. The
earlier shell measurements were collected separately.

+ *Install* starts from an empty prefix, installs the dependency and
  builds the application.
+ *Reuse* builds a fresh checkout with the installed package, an empty
  discovery cache and provisioning disabled.
+ *Unchanged* repeats the reuse command in the same checkout with its
  caches intact. We verified that the executable timestamp did not change.

#let philox-pairs = json("eval/hpc/philox-paired.json").samples
#let zlib-pairs = json("eval/hpc/roundtrip-paired.json").samples
#let comparison(data, phase) = {
  let step = if phase == "unchanged" { "reuse" } else { phase }
  let key = if phase == "unchanged" { "unchanged_ms" } else { "ms" }
  let old = runs("baseline", step, data: data)
  let new = runs("pinned", step, data: data)
  let deltas = old.zip(new).map(pair => {
    let (a, b) = pair
    assert(a.block == b.block and a.output == b.output)
    assert(a.at("direct", default: none) == b.at("direct", default: none))
    a.at(key) - b.at(key)
  })
  let column(rows) = interval(rows.map(r => r.at(key)))
  (column(old), column(new), str(calc.round(quantile(deltas, .5))),
   [#deltas.filter(d => d > 0).len()/12])
}
#figure(
  table(
    columns: (auto, auto, 1fr, 1fr, auto, auto),
    align: (left, left, right, right, right, right),
    inset: (x: 4pt, y: 5pt),
    table.header[*Package*][*Phase*][*Original*][*Revised*][*Saved*][*Faster*],
    [Random123], [Install], ..comparison(philox-pairs, "install"),
    [], [Reuse], ..comparison(philox-pairs, "reuse"),
    [], [Unchanged], ..comparison(philox-pairs, "unchanged"),
    table.hline(stroke: .8pt + luma(100)),
    [zlib], [Install], ..comparison(zlib-pairs, "install"),
    [], [Reuse], ..comparison(zlib-pairs, "reuse"),
    [], [Unchanged], ..comparison(zlib-pairs, "unchanged"),
  ),
  caption: [Wall times in milliseconds, median (25th–75th percentiles).
    Saved is the median of the within-block time differences, original
    minus revised. Faster counts blocks in which the revised command
    took less time.],
) <tab-replay>

#let residual = paired(
  runs("baseline", "install", data: zlib-pairs),
  runs("pinned", "install", data: zlib-pairs),
  r => r.ms - 1000 * r.eb_build_s,
)
*Results.* The revised binary was faster in every reuse and unchanged
trial (@tab-replay). The median paired saving on first installation was
324 ms for Random123 and 148 ms for zlib. The latter was more variable.
In two blocks the revised zlib workflow took longer.

To examine the first zlib build, we subtracted
EasyBuild's reported recipe time from each observation before pairing
the revisions. The median reduction in the remaining time was #residual ms.
This estimate includes EasyBuild startup, plan validation, module loading,
dependency discovery and the application build. It cannot separate the
contribution of each change.

*Checks.* Both revisions produced the same sampler counts and recovered
the original bytes after decompression. The zlib applications again
reported 1.3.2 at launch through #easypp. Installed files retained their
identities and change timestamps across reuse. These results apply to
pinned modules on one host. The benchmark excludes interactive module
selection, source downloads and shared filesystem contention.

#pagebreak(weak: true)
== Queued revisions and storage <sec-retention>

We compared `easypp submit` with three ways to stage Spectral for Slurm.
A Bash script used a live link to the checkout, a full copy with reflinks
disabled, or `rsync -ac --link-dest` to hard-link unchanged files to the
previous snapshot @rsync. The script used the CMake baseline. #easypp
used a five-line `hpc.conf` resource profile.

*Submission protocol.* Each policy staged eight revisions differing by
one comment. A local `sbatch` recorder returned synthetic IDs. Both
drivers issued 16 requests per sequence. For each submission we verified
a single-task build and a dependent array of eight elements, limited to
two concurrent elements with two ranks and two CPUs per rank each.
We measured files before execution. No scheduler ran the
jobs. We repeated the sequence with an unchanged 16 MiB file to model a
shared input. The solver does not read it.

*Version retention.* After a final edit we compared queued inputs with
their SHA-256 digests at submission. All snapshots retained all eight
versions. Every live link resolved to the edited checkout. Sites that
stage inputs or check out a specific Git commit can also preserve revisions.

*Storage cost.* We summed regular-file lengths once per device and inode
in the submission directories. Hard links count once and separate copies
count individually. We excluded the checkout, recorder, scheduler spool,
directory metadata and filesystem block rounding.

#let retained(name, policy) = {
  let small = series(policy, mib: 0)
  let large = series(policy)
  let matches(rows) = rows.filter(r => r.retained).len()
  assert(matches(small) == matches(large))
  (name, [#matches(large)/8], str(calc.round(size(small.last()), digits: 3)),
   str(calc.round(size(large.last()), digits: 2)), str(large.last().paths), str(large.last().files))
}
#figure(
  table(
    columns: (1fr, auto, auto, auto, auto, auto),
    align: (left, right, right, right, right, right),
    table.header[*Policy*][*Retained*][*Source only*][*+16 MiB*][*Paths*][*Inodes*],
    ..retained([Live checkout], "live"),
    ..retained([Full copies], "copy"),
    ..retained([rsync + hard links], "link"),
    ..retained(easypp, "easypp"),
  ),
  caption: [After eight submissions, revisions retained in each sequence,
    total MiB without and with the extra file, and counts of regular-file
    paths and distinct regular-file inodes for the 16 MiB sequence.],
) <tab-storage>

#figure(
  storage-plot,
  caption: [Cumulative storage before execution with an unchanged 16 MiB file.
    The live policy references the editable checkout.],
) <fig-retention>

Without the extra file, full copies took only 0.068 MiB (@tab-storage).
The frozen #easypp executable alone occupies 25.32 MiB and is shared
across submissions. The shell baselines rely on installed tools and
omit the #easypp worker, manifests and job records. With the shared
16 MiB file, #easypp used less space than full copies from the third
submission onward (@fig-retention). The rsync policy used the fewest
bytes and inodes among policies retaining every revision in this test.

== Completion time for short local arrays <sec-local-arrays>

#let arrays = json("eval/hpc/arrays.json")
#let array-runs(tool) = {
  let rows = arrays.samples.filter(r => r.tool == tool)
  assert(rows.len() == 12)
  rows
}
#let polling = array-runs("before")
#let notified = array-runs("after")
#let completion(rows) = interval(rows.map(r => r.total_ms))
#let saving = paired(polling, notified, r => r.total_ms)
#let submit-saving = paired(polling, notified, r => r.submit_ms)

A local supervisor that checks for completion every 100 ms can leave a
CPU idle between short tasks. We compared this implementation (`7b2e844`)
with one that wakes on a Linux process exit notification (`c36040d`).
Both used a 100 ms timeout to check for cancellation.

Each submission ran #arrays.metadata.tasks tasks serially. A C program
printed its array index. After one warm-up per revision we alternated
the order across 12 pairs on tmpfs. We timed submission through release
of the supervisor's log lock. Outside that interval we checked each
index, successful exit, recorded resource use and absence of build work.

Median completion time in milliseconds (interquartile range) fell from
#completion(polling) to #completion(notified). The median paired saving
was #saving ms over the entire array and #submit-saving ms through the
return of `easypp submit` alone. The serial workload makes delays between
short local tasks especially visible. It gives no estimate of Slurm queue times or speedups
for long computations.
