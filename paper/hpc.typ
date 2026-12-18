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
#let median-delta(project, baseline, phase: "fresh") = {
  let a = samples(project, "easypp")
  let b = samples(project, baseline)
  let delta = a.zip(b).map(pair => {
    assert(pair.first().block == pair.last().block)
    pair.first().ms.at(phase) - pair.last().ms.at(phase)
  })
  calc.round(quantile(delta, 0.5))
}
#let row(name, project, label, tool) = {
  let runs = samples(project, tool)
  assert(runs.len() == 12)
  let interval(key) = {
    let v = runs.map(r => r.ms.at(key))
    let point(q) = calc.round(quantile(v, q), digits: if key == "unchanged" { 1 } else { 0 })
    [#point(0.5) #text(fill: luma(75), size: 8.5pt)[(#point(.25)–#point(.75))]]
  }
  (name, label, str(builds.at(project).lines.at(tool)), interval("fresh"),
   interval("unchanged"), interval("edit"))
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
