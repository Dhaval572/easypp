# Reproduce the HPC comparisons

The MPI and storage comparisons on 18 December 2026 used easypp at
`83b869fecf4edfd7b4f22ea75489568abd656aea` and the example catalog at
`2c3b92ab9e715a695cbdf93c5406b71ecc69b38a`. The Random123 and zlib
comparisons used the same binary at checkouts `dfe7dcb` and `83ae25d`,
respectively. The follow-up experiment pairs that binary with revision
`94bb577`. The JSON files record the SHA-256 of each release executable.
The paper reads the observations directly.
Run `typst compile paper/main.typ paper/easypp.pdf` from the repository root
to render the archived measurements without running any experiments.

## Repeat locally

Use a Linux account with two MPI slots, a temporary filesystem that allows
execution and hard links, Python 3, Bash, GNU coreutils, rsync and Git.
Builds need Clang, GNU Make, CMake, Ninja, Open MPI, pkg-config, FFTW3,
HDF5 and xxHash with development headers. The harness keeps PATH and
uses a temporary home. Packages must be visible in the default search paths.
See `builds.json` for the recorded versions and MPI compiler wrapper expansion.

From the repository root, with the [example catalog](https://github.com/tcanabrava/easypp-examples)
checked out at the revision in `catalog.rev` in a sibling directory, run

```sh
cargo build --release --locked
python3 -B paper/eval/hpc/builds.py > /tmp/mpi-builds.json
python3 -B paper/eval/hpc/storage.py > /tmp/mpi-storage.json
```

Both scripts take `--examples PATH` and `--easypp PATH` for other locations.
The revision in the build log identifies the checkout running the script.
Record the binary's source revision separately if supplying another executable.
Use `builds.py --cycles 0` for a smoke test with no recorded trials.
Keep the default two cycles to reproduce the sample size in the paper.

## Interpret the observations

- The original host ran Arch Linux with Python 3.14.10 and tmpfs under
  `/tmp`. We did not pin CPUs or flush the filesystem cache. Both example
  programs use the catalog's unmodified source layout. Each tool gets a
  separate copy and only its own project file. Line counts exclude blank
  lines and whole-line comments. No package installation is timed.
- Each program gets a warm-up block followed by 12 measured blocks. All
  six tool orders occur twice, shuffled with seed 20261218. Rows preserve
  execution order. Each trial records three wall times in milliseconds
  from a monotonic clock. The fresh time includes configuration. The
  next two builds reuse the same directory. The script checks modification
  times of objects and executable before and after a comment-only edit.
  It sets `CCACHE_DISABLE=1`. Discovery data can persist between trials.
- The script launches each executable with two local ranks before and after
  the edit, outside the timer. It saves one stdout string per trial after
  checking equality. It also checks the exit code and, for Spectral, the
  presence of a checksum and a nonempty HDF5 file. This yields 144 measured
  trial executions plus 12 warm-up executions. The table uses linearly
  interpolated quantiles at index `(n - 1) q` in sorted zero-based samples.
  Paired differences match on program, phase and block before taking medians.
- Run the storage test via `storage.py`. It supplies a private PATH with a
  recording `sbatch` to both `submit.sh` and `easypp jobs submit`. Each submission
  requests a build and a dependent array. No jobs reach a scheduler.
  The script checks the requested resources, dependency ID and array limit.
  It repeats eight submissions with and without a deterministic 16 MiB file.
  A final edit tests which queued inputs still match their original digests.
- The JSON fields `paths`, `files` and `unique_bytes` count regular-file
  names, distinct device/inode pairs and the sum of file lengths over those
  pairs, respectively. They are cumulative within each series. Symlinks,
  the original checkout, allocated blocks, directory metadata, scheduler
  storage and execution outputs are outside the measure. Worker size and
  serialized path lengths can change the totals on another installation.

## Lmod and EasyBuild comparison

Use a fresh Bash session on a Linux workstation with Python 3.11 or newer,
GNU Make, Clang and an initialized Lmod with no loaded modules. The recorded
run used Lmod 9.5.1 with Lua 5.4.9, LuaFileSystem and luaposix, EasyBuild
5.4.2 installed in a Python virtual environment, and the same host as the
MPI comparison. The script expects the exported Bash `module` function and
`LMOD_CMD`. Packages must remain accessible on PATH without loading modules.
Use an account with no system installation of Random123.

From the repository root, with the release executable built as above and
`eb` available, download the source archive referenced by the stock
`random123-20250226.eb` recipe and run the measurements.

```bash
work=$(mktemp -d)
curl -fLsS https://github.com/glotzerlab/random123/archive/7f2371b.tar.gz \
  -o "$work/7f2371b.tar.gz"
python3 -B paper/eval/hpc/modules.py --archive "$work/7f2371b.tar.gz" \
  > "$work/modules.json"
```

The script verifies the recipe's SHA-256 before use. It runs real EasyBuild
installations under temporary prefixes and discards them after each block.
The source archive is already available locally when timing begins. Use
`--smoke` to run a single validation block without saving measurements.

- The conventional path runs `eb --robot random123-20250226.eb` for first
  installation, then `module load random123/20250226` and `make -j2`.
  The pinned path uses `philox/easypp.conf` and `easypp build --release --jobs 2`,
  including its EasyBuild plan check. Both start with empty private prefixes.
- For reuse, each workflow keeps its own installed prefix. The shell omits
  `eb`. The two easypp variants add `--no-provision`. Only the discovery
  variant starts without `easypp.conf`. It checks the selected module in
  `easypp.lock`.
  All three start from new project trees with fresh XDG cache directories
  and no loaded module. The harness verifies that the installed header
  and module file retain their inodes and change timestamps across reuse.
- The script discards a warm-up block. It shuffles both installation orders
  six times each and all six reuse orders twice each with seed 20261218.
  Samples give end-to-end wall milliseconds through successful compilation
  and linking. The sampler runs outside the timer for every trial. Its
  deterministic output is a consistency check across builds.

## Compiled library and runtime selection

The second module experiment uses the same Bash environment and the stock
`zlib-1.3.2.eb` recipe from EasyBuild 5.4.2. It also needs GCC and a host
`libz.so.1`. The measurement host provided zlib 1.4. If the host already
provides 1.3.2, the program cannot distinguish the two copies by version.
The script checks the hashes of both local downloads before starting.

```bash
work=$(mktemp -d)
curl -fLsS https://zlib.net/fossils/zlib-1.3.2.tar.gz -o "$work/zlib-1.3.2.tar.gz"
curl -fLsS https://raw.githubusercontent.com/chipp/gnu-config/28ea239c53a2d5d8800c472bc2452eaa16e37af2/config.guess \
  -o "$work/config.guess"
python3 -B paper/eval/hpc/modules.py --case roundtrip \
  --archive "$work/zlib-1.3.2.tar.gz" --config-guess "$work/config.guess" \
  > "$work/roundtrip.json"
```

- Each block starts from two empty prefixes. Both workflows explicitly
  select zlib 1.3.2. Each then reuses its installation from a fresh project.
  The two orders occur six times each in both phases. Source downloads,
  file staging and application execution are outside the wall timer.
- The `ms` field includes all work from starting the build workflow through
  linking the application. During installation, `eb_build_s` is the package
  build time in seconds reported in EasyBuild's own log. This interval
  falls within `ms` and includes recipe steps beyond C compilation.
- The script checks the compiler dependency file against the installed
  header path. It tracks the inode and change time of that header, the
  shared library and the module file across reuse. Each executable runs
  twice. The `direct` field comes from a shell environment without the
  loaded module. For `output`, the baseline loads the module before exec
  and easypp invokes `run --release --jobs 2 --no-provision`. The executable
  must retain its modification time.
- Each output records the header version, runtime version and number of
  bytes recovered after lossless compression and decompression. The
  program rejects any difference between the decoded and original bytes.
  The test requires the module-aware launch to report 1.3.2 for both
  versions. It records the direct launch result as a host-dependent control.

## Paired performance comparison

The files `philox-paired.json` and `roundtrip-paired.json` compare the
pre-change executable (`baseline`) with the optimized executable (`pinned`).
Both used identical module and recipe pins. The earlier comparisons against Make
remain separate. To reproduce the follow-up from the repository root,
build both revisions in temporary worktrees using the same Rust toolchain.
The commands assume the Bash environment described above. Set `sources`
to a directory containing the three verified files downloaded above.

```bash
work=$(mktemp -d)
for rev in 83b869f 94bb577; do
  git worktree add --detach "$work/$rev" "$rev"
  cargo build --locked --release --manifest-path "$work/$rev/Cargo.toml" \
    --target-dir "$work/target"
  cp "$work/target/release/easypp" "$work/easypp-$rev"
  git worktree remove "$work/$rev"
done
# Use the measurement scripts and fixture format from the published comparison.
git archive 4340e75 paper/eval/hpc | tar -x -C "$work"
pair=(--baseline "$work/easypp-83b869f" --easypp "$work/easypp-94bb577")
python3 -B "$work/paper/eval/hpc/modules.py" "${pair[@]}" --archive "$sources/7f2371b.tar.gz" \
  > "$work/philox-paired.json"
python3 -B "$work/paper/eval/hpc/modules.py" "${pair[@]}" --case roundtrip \
  --archive "$sources/zlib-1.3.2.tar.gz" --config-guess "$sources/config.guess" \
  > "$work/roundtrip-paired.json"
```

Each package has one discarded warm-up block and 12 measured blocks.
Within each block both binaries independently install the package, build
a fresh project against the installation and immediately repeat the
latter command with no edits. Order is balanced separately for the
installation and reuse phases. Both start with the prefix's module
directory first on `MODULEPATH`. The unchanged build retains its project
and user discovery caches. Its wall time is `unchanged_ms` in the reuse
row. The script checks the executable modification time, installed file
identities and application results outside the timed commands.

## Short local arrays

On 18 December 2026 we compared the polling supervisor (`7b2e844`) with
Linux process exit notifications (`c36040d`). To build both executables
from the repository root without switching the working checkout, run

```sh
out=$(mktemp -d)
for rev in 7b2e844 c36040d; do
    mkdir "$out/$rev"
    git archive "$rev" | tar -x -C "$out/$rev"
    cargo build --locked --release --manifest-path "$out/$rev/Cargo.toml" --target-dir "$out/$rev/target"
    cp "$out/$rev/target/release/easypp" "$out/easypp-$rev"
done
python3 -B paper/eval/hpc/arrays.py "$out/easypp-7b2e844" "$out/easypp-c36040d" > "$out/arrays.json"
```

This experiment needs Python 3, Clang and an executable temporary
filesystem on Linux. Use a kernel permitting `pidfd_open` or the revised
supervisor will fall back to polling. Neither Slurm nor MPI is needed.
Each release has its own temporary home and project on tmpfs. It first
builds the program in a warm-up array excluded from the results. The next 12 pairs run
`easypp jobs submit --backend local --release --array 0-11%1`, alternating
which release goes first. We leave CPU placement and filesystem caches
to the OS.

Both timers start before launching the CLI. The first stops when the
submit command returns. The second stops when the harness acquires a
shared lock on `worker.log` after the supervisor releases its exclusive
lock. Checking the output and status of each task happens afterwards.
The paper computes paired differences from the rows in `arrays.json`.
