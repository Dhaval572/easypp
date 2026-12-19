# The Easypp 1.0 compatibility contract

Easypp is in feature freeze for 1.0. The stable scope starts with packaged
x86-64 Linux and the ordinary C and C++ build, test, and install workflows.
The release guide describes the platform and toolchain coverage.

During the freeze, focus changes on regressions, build correctness,
diagnostics, documentation and release qualification. Defer new features
and additional platform support until after 1.0. Recheck affected workflows
after a fix and run the [release checks](releasing.md#preparing-a-release)
on the final candidate. Record the commit and archive checksum alongside
the results so a passing rehearsal can be traced to the binary tested.

## Project layout

| Path | Meaning |
| --- | --- |
| `src/bin/` | One program per source file or subdirectory |
| `src/libs/<name>/` | One library per directory, referenced by includes such as `"score/score.hpp"` |
| `src/tests/` | One test executable per source file or subdirectory |
| `src/thirdparty/` | Vendored code with system include paths |
| `data/` | Runtime assets installed under `share/` |

Linux builds use static project libraries by default. Select shared libraries
with `--linkage shared`. Build profiles and generated state live in `build/`.
Treat compiled files, cache contents, and their internal directory names as
disposable. Keep source files and dependency inputs such as `conanfile.txt`
and `conan.lock` with the project.

## Upgrading pre-1.0 scripts

Use `easypp help COMMAND` for the options each command accepts. Build options
can appear before or after a command. Specify each option once. For example,
`easypp --environment lab clean --environment local` fails before removing
any files. An option that does not apply to the selected command also fails
before the project is changed.

| Previous invocation | Current invocation |
| --- | --- |
| `easypp init` | `easypp new .` |
| `easypp --search` | `easypp new --list` |
| `easypp --new` | `easypp new --example default/cli/hello` |
| `easypp --new ID` | `easypp new --example ID` |
| `easypp --watch` | `easypp watch` |
| `easypp doctor` | `easypp info --check` |
| `easypp doctor --explain` | `easypp info --explain` |
| `easypp doctor --board NAME` | `easypp info --board NAME` |
| `easypp kernel-test --target TRIPLE --kernel-build DIR` | `easypp test --target TRIPLE --kernel-build DIR` |
| `easypp build --test` | `easypp build --tests` |
| `easypp deps install -- --build=missing` | `easypp deps install --build-missing` |
| `easypp submit …` | `easypp jobs submit …` |
| `easypp status [ID]` | `easypp jobs [ID]` |
| `easypp logs [ID]` | `easypp jobs logs [ID]` |
| `easypp cancel ID` | `easypp jobs cancel ID` |
| `easypp archive ID` | `easypp jobs archive ID` |
| `easypp restore FILE` | `easypp jobs restore FILE` |
| `easypp clean --unused` | `easypp jobs clean` |

`easypp new hello` uses the built-in starter without network access.
`easypp info` lists the project targets and their dependencies.
`easypp jobs` covers both local and Slurm jobs on Linux.

## Command-line automation

Running `easypp` alone prints help and succeeds. Supplying build options without
a command, such as `easypp --release`, returns a usage error.

Use `easypp build`, `run`, and `test` for the default workflow. Use
`build --libs`, `--binaries`, and `--tests` to select build products.
Pass program or test arguments after `--`.

- `build` returns zero on success and a nonzero status on failure.
- `run` forwards the launched program's normal exit code.
- `test` returns zero for a passing suite and a nonzero status for a failing,
  interrupted, or timed-out suite or an execution error. An unmatched explicit
  filter fails. An unfiltered project with no tests can succeed without running
  anything. Use `--results` to require a suite for grading.
- `test --list` lists matching names without building and succeeds with an
  empty list when no names match. Omit `--jobs`, `--no-sanitize` and
  `--no-provision` when listing. Use `--verbose` to see the selected
  environment on standard error.

Use exit codes and versioned reports in scripts. Human-readable diagnostics and
progress output may change.

## JSON reports

Read the integer `schema_version` before using a report. Build environment
reports and test results each have their own schema. Both currently use version
1. Readers should ignore unfamiliar fields and reject unsupported schema
versions. A breaking change to an existing field requires a new schema version.

- `build --report` and `test --report` record the selected build environment.
  Use the matching report with `--frozen` and the original build options. The
  report records the Easypp version, which frozen mode also compares.
- `test --results FILE.json` records test outcomes. Read `status`, `passed`,
  and `tests` to determine the result. A completed suite can contain failed
  tests. Setup or build errors have `status: "error"`, an `error` object, and an
  empty `tests` array. Execution errors may include partial results. A test's
  `outcome` is `passed`, `failed`, `timed_out`, `interrupted`, or `error`.

See the [build and grading report guide](build.md#comparing-build-environments)
for examples and report paths.

## Qualifying a 1.0 candidate

| Workflow | Evidence to collect |
| --- | --- |
| Packaged x86-64 Linux | Release archive smoke tests on Ubuntu and Arch, including a separate client for staged static and shared libraries |
| Incremental builds and installation | Linux workspace suite and an upgrade from the previous release using the same checkout and install prefix |
| Prepared classroom builds | Record a reference report, reproduce it in a separate checkout with `--frozen`, and verify that changed inputs produce a failed comparison and readable test feedback |
| Experimental macOS and Windows | Native CI smoke tests with the compiler and runner specified in the development guide |
| HPC | Run discovery, build, and Slurm launch on Iris and Aion before making a stable support claim for HPC |

### HPC qualification results

Commands below use the current CLI. Earlier builds took `submit`, `logs`,
`archive` and `restore` at the top level and used `status` to list jobs.

#### Shared GPFS storage on December 19, 2026

Iris and Aion share one GPFS filesystem. These results cover two clusters
on the same storage system. We used the static Linux x86-64 binary.

| Cluster | Two-node test | Nodes | Slurm preparation | Native array | Import from peer |
| --- | --- | --- | --- | --- | --- |
| Iris | `6552469` | `iris-139`, `iris-142` | `6552456` | `6552457` | `6552465` |
| Aion | `16907234` | `aion-0327`, `aion-0328` | `16906846` | `16906848` | `16907019` |

The [two-node test](../tests/benchmarks/shared-history.py) with `79bbfd6`
started independent local workers inside a Slurm allocation. The second
node saw the first worker running, skipped cleanup while it was active,
and waited for the build lock. Each pair compiled and linked once. Both
nodes verified private results and a shared input inode. One node archived
and removed its peer's submission. The peer cleaned the cache, restored
the archive and verified its result.

Aion reported Linux device numbers 51 and 55 for the same GPFS inode.
With `40a65a7`, job `16906987` compiled twice on that pair. Using the
filesystem ID in persistent build stamps eliminated the second build.
Run the test from the repository root on two nodes with matching CPUs,
compilers and environments. Use a fresh shared directory for each run.

```sh
work=$(mktemp -d "$HOME/easypp-test.XXXXXXXX")
srun -N2 -n2 --ntasks-per-node=1 --kill-on-bad-exit=1 \
  python3 tests/benchmarks/shared-history.py /path/to/easypp "$work"
```

The native Slurm arrays used `40a65a7` and `--array 0-2%2`. All six tasks
completed. Each array used two nodes and one preparation build. Each
cluster restored the other cluster's archive and verified all three
task indices, hostnames, arguments containing a space, logs and final states.

We also tested installation with `cff808a` using header-only libraries.
All four jobs completed successfully.

| Cluster | Shared prefix and recovery | Nodes | Upgrade, uninstall and staging |
| --- | --- | --- | --- |
| Iris | `6552625` | `iris-154`, `iris-159` | `6552626` |
| Aion | `16920400` | `aion-0327`, `aion-0328` | `16920401` |

The [shared installation test](../tests/benchmarks/shared-install.py)
delayed the first installer for five seconds. The second project waited for
the prefix and both sets of headers survived. The test then killed an
installer after it published one header in a managed prefix and repeated
the interruption in a `DESTDIR` staging tree. In both cases the peer
recovered the prefix and installed without
`--override`. On Aion this crossed device numbers 51 and 55.
The single-node jobs also checked collision refusal, removal of obsolete
headers, preservation of user edits and installation into the project root.

Run the two-node test with Python 3 and `strace` with syscall injection
enabled on the compute nodes. Use a fresh shared directory.

```sh
work=$(mktemp -d "$HOME/easypp-install.XXXXXXXX")
srun -N2 -n2 --ntasks-per-node=1 --kill-on-bad-exit=1 \
  python3 tests/benchmarks/shared-install.py /path/to/easypp "$work"
```

The [history benchmark](../tests/benchmarks/slurm-history.py) ran with
`40a65a7` and Python 3.12 on one compute node per cluster. It generated
synthetic records for 100 and 1,000 tasks and verified every restored log
and result. The table shows 1,000 tasks. Repeated queries are medians of
three runs. Compaction, archive with removal and restore are single
observations. The two-node tests ran concurrently with these measurements.

| Cluster | Job | First full query | Repeated full query | Storage scan | Archive and remove | Restore |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Iris | `6552452` | 269.68 ms | 8.43 ms | 32.13 ms | 1,331.68 ms | 1,458.39 ms |
| Aion | `16906720` | 251.49 ms | 7.70 ms | 21.08 ms | 945.36 ms | 920.22 ms |

The [snapshot test](../tests/benchmarks/shared-snapshot.py) measures the
bytes the second worker reads from one unchanged 16 MiB input. It traces
`read` and `pread64` on that file, excluding preparation and application
I/O. The two workers run on separate nodes within a Slurm allocation.
Local wrappers stand in for nested `sbatch` and `srun` calls to control
node placement.

On Aion, job `16924576` with `fee03ee` reread all 16 MiB when the next
node reported device 55 instead of 51. With `0cad059`, Aion job
`16924641` and Iris job `6552726` both read zero bytes on the second node.
Each tested the per-file cache and the additional stamp used for large
trees. Both rejected a one-byte edit with the original size and mtime.

```sh
work=$(mktemp -d "$HOME/easypp-snapshot.XXXXXXXX")
srun -N2 -n2 --ntasks-per-node=1 --kill-on-bad-exit=1 \
  python3 tests/benchmarks/shared-snapshot.py /path/to/easypp "$work"
```

#### Shared Lustre storage on December 19, 2026

Both clusters mounted the same Lustre scratch filesystem with `flock`
enabled. Two nodes could hold an exclusive directory lock simultaneously.
In jobs `6552710` and `16924457`, the second node received `EAGAIN` when
it tried to lock a regular file held by its peer. Easypp uses regular files for these locks
starting with `fee03ee`. Sites with different mount options should repeat
the tests before sharing a checkout.

| Cluster | Nodes | Installation and recovery | Experiment history |
| --- | --- | --- | --- |
| Iris | `iris-154`, `iris-159` | `6552723` | `6552724` |
| Aion | `aion-0063`, `aion-0071` | `16924629` | `16924630` |

All four jobs passed with `0cad059`. The two projects installed in sequence,
and a peer recovered interrupted managed and staged installs. The history
tests compiled and linked once per pair, skipped cleanup during active work,
then archived and restored the peer's results. Run the two-node installation
and history commands above with a fresh `work` directory under `$SCRATCH`
for each test.

#### ReFrame inside a two-node allocation on December 19, 2026

Aion job `16902551` ran Easypp from `096f42d` on `aion-[0243-0244]` with
`toolchain/gompi/2023b`, ReFrame 4.7.4 and `SLURM_MPI_TYPE=pmix_v6`.
We selected `test_runner = "reframe"` in the HPC environment and ran
`easypp test --release --no-provision --report --results results-16902551.json`.
The ReFrame partition used the local scheduler and the `srun` launcher inside
the allocation. The [hybrid check](../tests/fixtures/mpi-openmp/easypp/reframe/hybrid.py)
verified two MPI ranks and four OpenMP threads in total. The job exited
successfully. With this scheduler the ReFrame job ID identifies the local
process, so retain the Slurm allocation ID separately.

We added a serial test to the same project. Job `16902733` on `5637d6f`
exposed duplicate output because `srun` inherited both allocated tasks.
Job `16902783` on `f9b4e84` repeated the mixed suite on the same two nodes.
Both checks passed. We then passed a deliberate failure argument to the
serial test alone. Its JSON result showed exit code 9 and exactly one copy
of each stdout and stderr marker. The verification job completed in nine
seconds.

#### Module selection by target on December 19, 2026

Aion job `16901877` ran the static binary from `58928ee` on `aion-0108`.
The project had a C program using `<fftw3.h>` and an independent serial
test. We ran `build --binaries`, `test`, then `build --binaries` again,
each with `--release --no-provision --report`.

The two program reports listed the same 102 modules. The passing test
used 101, omitting only `numlib/FFTW/3.3.10-GCC-13.2.0`. The site had
already loaded the pinned `toolchain/gompi/2023b`, so we checked
`loaded_modules` in each report. The final build reused the executable
without compiling or linking, and `easypp.lock` stayed byte-identical
after the first build.

#### Slurm replay and changing package providers on December 19, 2026

Aion job `16901254` tested the static executable from `e4afd8d` on
`aion-0243` and `aion-0244`. Four MPI ranks ran the
[spectral example](https://github.com/tcanabrava/easypp-examples/tree/a65e0f0b918cd581dd7652d0388e9eeb64a982f7/hpc/mpi/hpc-spectral)
with `run --release --no-provision -- 103 257 test.h5`. We pinned only
`toolchain/gompi/2023b`. Easypp discovered FFTW, Szip, HDF5 and xxHash,
compiled three files and linked once.

After we changed only the Slurm time limit, the second run reused the
executable and kept `easypp.lock` byte for byte. Both runs reported
checksum `e065887e2736a630`. We then declared `vcpkg = ["fftw3"]` under
`[environment.hpc.packages]`. As expected, the offline build requested
`deps install --environment hpc --release` without replaying the old
modules or overwriting the lockfile. We did not install vcpkg on Aion.

#### Managed headers and Lmod discovery on December 19, 2026

On Aion, job `16900917` tested the static executable from `27d7012`
(SHA-256 `8d25c97aa1108221c49ab069a6e205d36badead9fd8efcdc2c9036663b39b04e`).
The spectral project pinned only `toolchain/gompi/2023b`. With OpenMPI
already loaded, setting `PKG_CONFIG_PATH=` in `.env` made MPI selection
ambiguous. Easypp identified the loaded module, suggested checking the
overridden paths and left no `easypp.lock`.

With the site's initial package paths in `.env`, the same job ran
`build --release --no-provision --report` twice. Easypp discovered FFTW,
Szip, HDF5 and xxHash, then replayed them without changing the lockfile.
Both reports matched on the selected environment, loaded modules and HPC
metadata, including 105 modulefiles and 103 EasyBuild recipes.

On the workstation, the Conan, vcpkg and Spack examples below ran with
`LMOD_CMD=/usr/bin/false` and `--no-provision`. All three matched their
earlier output without calling the Lmod catalog.

#### Local and named environments on December 19, 2026

We tested the Linux release executable built from `602b463` (SHA-256
`1e492431ab15dac2a5af1b8d587f579ba8ab4b36f8fbc8c71dce0edcc5d018f4`).
Temporary copies of the [package examples](https://github.com/tcanabrava/easypp-examples/tree/a65e0f0b918cd581dd7652d0388e9eeb64a982f7/packages)
used root manifests for Conan (nlohmann_json 3.12.0), vcpkg (fmt 12.2.1)
and Spack (zlib 1.3.2). Each `easypp.conf` contained just `[environment.lab]`.

After a local install, `run --release --environment lab --no-provision`
rejected all three unprepared environments. After `deps install --release
--environment lab`, program output matched the local run byte for byte,
including after `clean --environment local`. Each named build passed
`--frozen` with its own report. The Spack runs shared the project's view.

With the [CUDA fixture](../tests/fixtures/cuda), the local `sm_86` kernel
wrote 42 on the workstation GPU. The separate `lab` build retained
`-arch=sm_90` in the compilation database on frozen replay after local
cleanup. We verified compilation only for `sm_90`.

#### CUDA with MPI on Iris on December 19, 2026

Job `6552224` ran the [fractal example](https://github.com/tcanabrava/easypp-examples/tree/a65e0f0b918cd581dd7652d0388e9eeb64a982f7/hpc/cuda/hpc-fractal)
on `iris-196` with the static binary from `f4b3538`. We used the example's
Slurm profile and pinned `toolchain/gompi/2023b` and `system/CUDA/12.6.0`
under `[environment.hpc.lmod]`.

```sh
easypp jobs submit --release --no-provision -- 321 241 smoke.ppm
```

Easypp selected `hpc`, detected `sm_70` and performed one CUDA device
link. Two MPI ranks with four OpenMP threads in total shared one Volta
GPU. Slurm recorded 17 seconds and exit code zero. The image matched
the local `sm_86` run byte for byte, including the uneven split of 241
rows between ranks. The PPM file's SHA-256 was
`1d544c70c66bc92ac652e8fbfae038411307c43705a50fca507641ceec7c57d1`.

#### Lmod replay on Aion on December 19, 2026

Job `16899762` compared static builds `810aec7` (one module per load)
and `f4b3538` (grouped loads) in one allocation on `aion-0008` and
`aion-0018`. Each used its own checkout of the
[spectral example](https://github.com/tcanabrava/easypp-examples/tree/a65e0f0b918cd581dd7652d0388e9eeb64a982f7/hpc/mpi/hpc-spectral)
with the documented profile, the same EasyBuild prefix, GCC, four MPI
ranks and two CPUs per rank. A monotonic timer covered
`easypp run --release --no-provision -- 103 257 test.h5` from invocation
through exit, excluding queue time and allocation startup.

After one build per version, we ran four pairs, alternating which version
ran first. No warm run compiled or linked. Times below are seconds.

| Version | First run | Warm runs in order | Warm median | Lmod load requests per run |
| --- | ---: | --- | ---: | ---: |
| Individual | 17.516 | 15.810, 15.499, 15.346, 15.318 | 15.42 | 19 |
| Grouped | 8.396 | 6.609, 6.500, 6.475, 6.468 | 6.49 | 5 |

The grouped version issued one load request during preparation and one
on each rank. Median warm elapsed time fell by 58% in this allocation.
Both builds produced identical executable bytes. All ten runs reported
the dataset checksum `e065887e2736a630`. The first run of each version
is a single observation and may reflect filesystem cache effects.

Job `16899771` started with only `toolchain/gompi/2023b` declared.
Easypp recorded FFTW, Szip, HDF5 and xxHash in `easypp.lock` and replayed
them in one load. Both build reports agreed on the loaded modules and
HPC metadata, including 105 modulefiles and 103 installed recipes.
Replay left both `easypp.conf` and `easypp.lock` unchanged.

#### Project environments on Aion and Iris on December 19, 2026

The static Linux build from `810aec7` ran the
[HPC examples](https://github.com/tcanabrava/easypp-examples/tree/a65e0f0b918cd581dd7652d0388e9eeb64a982f7/hpc)
with `easypp jobs submit --release --no-provision`. Easypp selected the
`hpc` environment in `easypp.conf` for Slurm. Iris job `6552209` ran Pi on four
MPI ranks with `toolchain/gompi/2023b` and reported an absolute error
of `1.10e-13`.

On Aion, the batch login shell reset the exported `EASYBUILD_PREFIX`
to the site default. Before the fix, job `16899584` could not find
xxHash. The fixed worker restored the submitted prefix and loaded the
existing EasyBuild installation without an environment file. Each run
below used four MPI ranks on two nodes, wrote a 103 × 257 HDF5 checkpoint
and reported the same dataset checksum, `e065887e2736a630`.

| Aion job | Build key prefix | Compiler jobs | Executable links | Slurm elapsed |
| --- | --- | ---: | ---: | ---: |
| `16899622` | `7b4fbf857b1a` | 3 | 1 | 23 s |
| `16899634` | `83e46e024f16` | 3 | 1 | 23 s |
| `16899642` | `83e46e024f16` | 0 | 0 | 22 s |

The second submission added a directory to `PATH` and selected a new
workspace. The third kept that path, selected the same environment
automatically and changed the output filename. `easypp jobs --builds`
reported reuse across different node pairs. The build step fell from
1.74 s to 0.01 s, while Slurm elapsed time fell from 23 s to 22 s.
The latter includes module loading and MPI startup. These are individual runs.

#### Archive and restore on December 17, 2026

We ran the [offline benchmark](../tests/benchmarks/slurm-history.py) with
the packaged binary from `51fb23a` on local tmpfs on an Intel Core
i7-1360P. A stand-in for `sbatch` supplied job IDs. The fixture used
grouped task records, one synthetic launch plan with a checksummed
executable, a short repeated log and a result containing each task index.
The archive also included the actual static Easypp worker.

| Tasks | Submission entries | Archive bytes | Archive with removal | Restore |
| ---: | ---: | ---: | ---: | ---: |
| 1,000 | 3,023 | 10,884,454 | 217 ms | 96 ms |
| 10,000 | 30,095 | 11,037,499 | 486 ms | 419 ms |
| 100,000 | 300,797 | 12,401,645 | 4,148 ms | 3,148 ms |

Each time is a single observation. Archive time includes verification
and removal. Each submission became one file. Shared objects and caches
outside the submission directory were excluded from the entry counts.
After restore, the driver checked every result and log and compared the
last task's provenance with the original, allowing for the restored flag.
The checks ran outside the timed operations. Real datasets may compress
very differently. See the December 19 GPFS measurements above for shared storage.

```sh
python3 tests/benchmarks/slurm-history.py /path/to/easypp \
  --directory /tmp --archive --tasks 1000 10000 100000
```

#### Offline Slurm history on December 17, 2026

We tested the Linux release build from `c1f4dcb` on an Intel Core i7-1360P
using local tmpfs. The [benchmark](../tests/benchmarks/slurm-history.py)
replaces `sbatch` with a local script, then populates history with a shared
build report, grouped accounting and four entries per task (state, log,
work directory and result). It runs no compute jobs. Each submission
time is a single sample with an empty store. Other times are medians
of three JSON queries with output sent to `/dev/null`.

| Tasks | Submit | Last task | Builds | Full history | Storage | History inodes |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1,000 | 56 ms | 3.0 ms | 3.0 ms | 16 ms | 12 ms | 4,020 |
| 10,000 | 73 ms | 3.6 ms | 2.4 ms | 63 ms | 51 ms | 40,056 |
| 100,000 | 72 ms | 12.6 ms | 2.4 ms | 557 ms | 513 ms | 400,407 |

Separate `strace` runs counted 50 file-related system calls for a single
task and 36 for `--builds` at each size. At 100,000 tasks, full history
made 200,828 calls and `--storage` made 500,441. These are local system
calls. Network filesystem request counts and latency remain unmeasured.
The largest child peak RSS reported by `wait4` was 24.5 MiB, including
memory inherited from the Python driver before exec.

We repeated the benchmark on the same machine with `8ca5b29` after
adding [task grouping](experiments.md#measuring-and-reclaiming-space).
The first full read includes the one-time compaction and was measured
once. Subsequent reads use the grouped records. The benchmark checked
that the last task's JSON matched byte for byte before and after the
first full read.

| Tasks | First full read | Later full read | Last task | Later full read file calls | History inodes |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1,000 | 10 ms | 12 ms | 3.2 ms | 62 | 3,024 |
| 10,000 | 90 ms | 49 ms | 2.5 ms | 206 | 30,096 |
| 100,000 | 800 ms | 347 ms | 4.3 ms | 1,610 | 300,798 |

At 100,000 tasks, 391 group files replaced 100,000 state files. Allocated
file data fell from 1,262,383,104 to 873,459,712 bytes. The remaining
per-task entries are logs, work directories and results. The storage
scan still visited those entries, taking 362 ms and 400,832 file calls.
Peak child RSS was 23 MiB with the same measurement caveat.

To repeat, use a temporary filesystem with room for the original files
and the group being published. Allow over 400,407 inodes and about
1.3 GB of file data plus directory and filesystem overhead. Omit
`--trace` to skip syscall counting.

```sh
cargo build --locked --release --bin easypp
python3 tests/benchmarks/slurm-history.py target/release/easypp \
  --directory /tmp --tasks 1000 10000 100000 --trace
```

#### Local replay of Slurm restarts on December 17, 2026

The static Linux binary from `48a2b99` had SHA-256
`13cfedb1ca4d1e7e1a44eae370f627ea2337bc19269b936ec216b96754942ae4`.
We captured the batch script and arguments with a local stand-in for
`sbatch`, removed the submitting installation, then ran the script three
times with the same job ID and restart counts 0, 1 and 2. The program
exited with code 3 on the first attempt and succeeded on both retries.
Each attempt created a new result file and log. The final JSON record
retained all three sets of results and matched the offline export after
removing the simulated accounting service.

The CLI tests also replayed a preparation job and an interrupted array
task, and checked that a substituted worker failed before execution.
Live scheduler preemption and requeue remain unverified.

#### Slurm log isolation on December 17, 2026

On Aion, the static Linux binary from `eadce03` ran the array sum fixture.
Preparation job `16864372` and both tasks in array `16864373` completed
successfully. Both tasks reported the expected sum of 267386880.
All three logs were in the same private submission directory. The project
root had no Slurm output files. For each job, `easypp jobs logs` with and without
`--submission` matched the file reported by `jobs --json` byte for byte.
The three logs remained available offline after `jobs clean`. The new
reader also matched the original project-root log for task `16863985_1`.
Local tests simulated repeated job IDs on the same and different clusters.

#### Build reuse reports on December 17, 2026

The static Linux binary from `fec7139` had SHA-256
`556108279be599d92be18497f44ba2cf35b255c77289d8e5831cf8919d44a0d6`.
We repeated the array sum test below on Aion. Both submissions ran on
`aion-0130` with the same build key and executable digest.

| Preparation | Array | `easypp jobs --builds` | Compiler and linker logs |
| --- | --- | --- | --- |
| `16863958` | `16863959` | `compiler_jobs=1 executable_links=1` | One compilation and one link during preparation |
| `16863984` | `16863985` | `reused` | No compilation or linking |

All four tasks returned the expected sum. Both the full and build-only
JSON exports matched byte for byte after cache cleanup with Slurm tools
removed from `PATH`. On Iris, the same reader showed two CPU models for
the earlier array `6549327`. It displayed `work unknown` because those
reports predate the counters.

#### Repeated Slurm arrays and storage on December 17, 2026

The static Linux binary from `2523238` had SHA-256
`d3b16251499a15e334b1e1411585bb86df2a78ec1da71419ac3fac3eca94dd4f`.
On each cluster we submitted the [array sum fixture](../tests/fixtures/array-sum)
twice, changing only a runtime argument. All four preparation jobs and eight
tasks completed with exit code zero. Every task summed the same 2 MiB input
to `267386880` using two MPI ranks and four OpenMP threads in total.

| Cluster | Preparation | Array | Observed build reuse |
| --- | --- | --- | --- |
| Iris | `6549323` | `6549324` | Prepared and ran on `iris-059` (Xeon E5-2680 v4). |
| Iris | `6549326` | `6549327` | Prepared a separate build on `iris-139` (Xeon Gold 6132). Both tasks ran on `iris-059` and reused the first build without compiling. |
| Aion | `16863798` | `16863799` | Prepared and ran on `aion-0130` (EPYC 7H12). |
| Aion | `16863802` | `16863803` | Reused the first build on `aion-0130` without compiling. |

Within each project, all four tasks shared one frozen input inode and one
executable inode. The four results had distinct inodes. The Iris builds
produced identical executable bytes despite their different build keys.
After `easypp jobs clean` removed two Iris caches and one Aion cache,
we verified the input and executable hashes, result contents and log paths.
Offline status JSON, including step accounting, matched the live export
byte for byte. Allocated block counts varied while the filesystem settled.

We also tested the updated `jobs --json` reader from `a39bfd3` against
these saved jobs. Its new `preparation.build` field matched each original
build report, including the different CPU on Iris. All previous fields
were unchanged.

To repeat on either cluster, put the static binary on `PATH` and start
from the repository root. The fixture uses the ULHPC interactive partition,
debug QoS and `toolchain/gompi/2023b`.

```sh
project=$(mktemp -d "$HOME/easypp-array.XXXXXXXX")
cp -R tests/fixtures/array-sum/. "$project/"
cd "$project"
printf 'CC=gcc\nCXX=g++\n' > .env
mkdir data
python3 -c 'from pathlib import Path; Path("data/input.bin").write_bytes(bytes(range(256))*8192)'
first=$(easypp jobs submit --backend slurm --array 0-1%1 --release --no-provision -- first)
easypp jobs "$first"
```

Once both tasks complete, run the second submission in the same project.

```sh
repeat=$(easypp jobs submit --backend slurm --array 0-1%1 --release --no-provision -- repeat)
easypp jobs "$repeat"
```

After completion, use `easypp jobs --json` to compare the preparation
and task builds, and read `result.txt` under each `tasks[].work` directory.
The [experiment guide](experiments.md#measuring-and-reclaiming-space)
describes the storage report and cleanup preview.

#### Shared array builds on December 17, 2026

The static Linux binary from `a2dc5f0` had SHA-256
`20647859f17295645d3f9ad722fd678dd85ddc2ee41f584cee00c51688e39518`.
Each cluster ran a preparation job followed by `--array 0-1%1`. All six
allocations completed successfully. Only the preparation logs showed
compilation. All jobs used `--release --no-provision`.

| Cluster | Build | Array | Observed result |
| --- | --- | --- | --- |
| Iris | `6547264` | `6547265` | Both tasks on `iris-152` reported two MPI ranks and four OpenMP threads. |
| Aion | `16856699` | `16856700` | Both tasks on `aion-0130` read the correct task index and one argument containing a space. |

The tests below describe earlier implementations. In particular, per-task
build copies were replaced by shared launch files in this qualification.

#### Frozen experiments on December 17, 2026

The static Linux binary from `a80f4a4` had SHA-256
`f6f54f86bc7c0fafb99bc023ac26a2189b34273b1c1906a707b772ce590d3dd1`.
Using the resource settings below, we added a C preprocessor error to
each disposable checkout immediately after submission. The saved source
trees excluded the edit. All three tasks ran successfully.

| Cluster | Job | Source SHA-256 prefix | Result |
| --- | --- | --- | --- |
| Iris | `6547166` | `20fac38a3615` | Two MPI ranks and four OpenMP threads |
| Aion | `16856514` | `aff2d8acbf13` | Two separate builds with matching executable hashes and correct task indices |

`easypp jobs --json` recorded GCC 13.2.0, loaded modules and separate
Slurm accounting entries for the build and execution steps. The frozen
workflow uses one working directory per task, so the build reuse observed
in the earlier test below applies only to the earlier implementation.

#### Slurm batch jobs on December 17, 2026

The static Linux binary from `8b82dfb` had SHA-256
`e3822b8ac7056f99cba949850ba4ba99a60da2f069a3281315096372f350c400`.
Both projects selected `toolchain/gompi/2023b` in their project settings and GCC in
`.env`. Each used `easypp jobs submit --release --no-provision` with one node in
the interactive partition, debug QoS and a three-minute limit.

| Cluster | Job | Observed result |
| --- | --- | --- |
| Iris | `6546983` | The [hybrid fixture](../tests/fixtures/mpi-openmp) ran two MPI ranks with two CPUs per task and counted four OpenMP threads. |
| Aion | `16856194` | Both tasks of `--array 0-1%1` read their task index and received `two words` as one argument. The second reused the build. |

`easypp jobs` reported successful completion and `easypp jobs logs` read
the separate output files. On Iris, held job `6546984` was cancelled
before allocation. With the job-name filter from `7e87d57`, cancelling held
task `6546985_0` left `6546985_1` pending. Cancelling the parent ID then
cleared the remaining task.

#### CPU limits and MPI plugin selection on December 16, 2026

The static Linux binary from `aed3fa4` had SHA-256
`95b507fb889d2f7c3e616010bb9575450ea4e4708054ea669944e9c4ade06eab`.
Both jobs ran the [MPI and OpenMP fixture](../tests/fixtures/mpi-openmp)
with `toolchain/gompi/2023b` and GCC. Each requested two nodes, one task
per node and two CPUs per task in the interactive partition.

| Cluster | Slurm job | Nodes | Configured MPI plugin | CPU affinity per rank |
| --- | --- | --- | --- | --- |
| Iris | `6543661` | `iris-188`, `iris-189` | `auto` | CPUs 19 and 23 on each node |
| Aion | `16841522` | `aion-0130`, `aion-0140` | `pmix_v6` | CPUs 100–101 and 125–126 |

To repeat the check, set `cpu_bind = "cores"` and the corresponding `mpi`
value in `[environment.hpc.slurm]`. From the allocation shell in the fixture directory, run

```sh
export CC=gcc CXX=g++
export OMP_NUM_THREADS=8 OMP_THREAD_LIMIT=64
export OMP_DISPLAY_AFFINITY=true OMP_DISPLAY_ENV=true
easypp run --release --no-provision -j8
```

Both jobs reported a two-worker build limit. The OpenMP runtime reported
`OMP_THREAD_LIMIT=2` on each rank and the fixture counted four threads
in total. Iris accepted a separate two-task, one-GPU-per-task request in
`srun --test-only` mode. Physical GPU placement remains unverified.

#### Two-node MPI and frozen replay on December 16, 2026

The static Linux binary from `cd219b6` had SHA-256
`38900c60d6dc97d0343938f787746ea65063d1960de602dcfafe93b3c967324a`.
Both clusters ran the same [MPI integration example](https://github.com/tcanabrava/easypp-examples/tree/2c3b92ab9e715a695cbdf93c5406b71ecc69b38a/hpc/mpi/hpc-pi)
with `toolchain/gompi/2023b`, GCC, two CPUs per task and one rank per node.
Slurm accounting confirmed a one-node build step and a two-node execution
step for each job.

| Cluster | Job | Nodes | CPU | Modulefiles hashed | Installed recipes hashed |
| --- | --- | --- | --- | ---: | ---: |
| Iris | `6543653` | `iris-188`, `iris-189` | Xeon Platinum 8180M | 102 | 99 |
| Aion | `16841302` | `aion-0293`, `aion-0303` | EPYC 7H12 | 103 | 100 |

Both runs printed `3.14159265358994` on two MPI ranks. Aion also loaded the
previously installed xxHash module. Each job ran `easypp run --release
--no-provision`, recorded a build report, then replayed it with `--frozen`
in the same allocation. Both accepted the unchanged environment and rejected
a comment added to a private test modulefile without changing its name.
This exercise covered installed recipes and skipped new EasyBuild installations.

A separate local CUDA run started with `CUDA_VISIBLE_DEVICES=-1`. With
the RTX A500 visible, the same checkout automatically changed from the
nvcc default to `sm_86`, rebuilt its CUDA objects and ran the test kernel
successfully. Switching between two GPU generations was tested with
simulated devices.

#### Single-node CUDA and EasyBuild on December 11, 2026

The `e5d9e90` build passed on both ULHPC clusters on December 11, 2026.

| Cluster | Workflow | Result |
| --- | --- | --- |
| Iris | [CUDA Mandelbrot](https://github.com/tcanabrava/easypp-examples/tree/main/hpc/cuda/hpc-fractal/) on a Tesla V100 | Discovered CUDA 12.6 and selected `sm_70`. Two MPI ranks and four OpenMP threads rendered a 321×241 image. A fresh allocation reused the build and produced a byte-identical image. Slurm jobs `6517869` and `6517878`. |
| Aion | [Spectral heat diffusion](https://github.com/tcanabrava/easypp-examples/tree/main/hpc/mpi/hpc-spectral/) on two MPI ranks | Discovered FFTW and HDF5 through Lmod and provisioned xxHash through EasyBuild. The pinned-recipe run and a later `--no-provision` replay both reproduced checksum `e065887e2736a630`. Slurm jobs `16684775`, `16684797`, and `16684854`. |

On Aion, the first job took 10 minutes 10 seconds. Easypp reported elapsed time
for the EasyBuild recipe search, plan, and install. The replay took 27 seconds
in a fresh allocation using the recorded module list, the same
`EASYBUILD_PREFIX`, and the existing build.

### Classroom pilot

A student and an instructor have already used Easypp together. In December
2026, Matheus C. França contributed Zig sanitizer support (`1e0d67e`),
driver and cross-compilation tests (`8d29432`), CI coverage (`e085766`)
and cross-compiler selection through `CC` and `CXX` (`fbe9745`). He also
added LLVM-MOS support (`4a1c65e`) and an
[NES example](https://github.com/tcanabrava/easypp-examples/commit/5b344c6).

These commits document hands-on toolchain work. They do not record which
archive the participants used or individual results for the score assignment.

For repeat sessions, use the [classroom pilot handout](classroom-pilot.md)
to check whether students
can build and run a project, diagnose a missing dependency, and share test
feedback. The instructor exercise checks that a submission can be graded
from a separate checkout with the recorded environment.

### Linux rehearsal on December 17, 2026

The x86-64 Linux development package from `51fb23a` reports version
`0.1.0`. It uses example catalog `2c3b92a`. Packaging the same static
binary twice produced byte-identical archives.
The packaging script rejected a mismatched `v1.0.0` tag, and the smoke
script rejected a truncated copy before extraction.

| Artifact | SHA-256 |
| --- | --- |
| `easypp-0.1.0-linux-x86_64.tar.gz` | `7b1c9a9f922a8b0a8b616beed131161fb823e16aa23be73cdbf63ee1b772bd14` |
| Extracted `bin/easypp` | `86e708a4b6b6e5081eed2790bd1e1798207b7da6233510494d9cc27093d79d80` |

The same archive passed the student, staging and grading scripts in
Ubuntu 24.04 with Clang 18.1.3 and Arch Linux with Clang 23.1.7. Each
container ran with networking disabled. Both compiled separate clients
against the staged static and shared libraries. On the Arch host, the
candidate upgraded and uninstalled projects built by development binaries
from `48e39bc` and `48a2b99`. A published predecessor was unavailable.
In a separate networked Arch container, the Conan example passed with
an empty cache. It built and tested against zlib, nlohmann/json and
GoogleTest from Conan.

On the Arch host, formatting and release Clippy with warnings denied
passed. The locked release workspace suite passed all 279 tests, including
84 unit tests, 194 CLI tests and the native Linux smoke test. The run
included normally ignored tests, the pinned LLVM-MOS toolchain, the
libgba installation and the example catalog. Native macOS and Windows
checks remain separate from this Linux rehearsal.

#### Review of experiment integrity and offline history

Two regressions were reproduced with disposable projects.

- A replaced executable survived export and import with a stale hash in
  the build report. `6d2847c` shares launch verification between execution
  and archival. Archive and restore rehash the staged files without relying
  on the compute node's cache. The packaged binary rejected the old
  inconsistent archive. Replacing a shared library also blocked
  `jobs archive --remove` and preserved the original submission.
- A restored array's preparation ID could display a live scheduler job
  with the same number. `f005f3c` resolves that lookup from saved history.
  The regression test checks that no scheduler command runs and that the
  preparation ID cannot select the array for removal.

These checks assume the project and its recorded manifests are trusted.
An archive contains private inputs and can consume substantial space on
extraction. The rehearsal did not exercise a live cluster or preemption.

### Linux rehearsal on December 16, 2026

The 0.1.0 development archive built from `48e39bc` had SHA-256
`a8266cb5cbbb9cf98868074d6415074851becd2128caf7628ebd4ce63ea904a1`.
The release checks from `b834ce0` passed against that archive in clean
Ubuntu 24.04 (Clang 18.1.3) and Arch Linux (Clang 23.1.7) containers.
Both exercised the student workflow, include and linker error recovery,
staged static and shared libraries, and grading from a separate checkout.
Grading distinguished a passing test, a failing test, a compilation error
and a changed instructor test.

The Arch host also passed the empty-cache Conan check and an upgrade from
an earlier development binary. An upgrade from a published release remains
untested because none was available.
