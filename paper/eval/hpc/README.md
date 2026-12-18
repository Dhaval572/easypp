# Reproduce the HPC comparisons

The MPI and storage comparisons on 18 December 2026 used easypp at
`83b869fecf4edfd7b4f22ea75489568abd656aea` and the example catalog at
`2c3b92ab9e715a695cbdf93c5406b71ecc69b38a`. The module comparison used the
same binary at checkout `dfe7dcb`. The JSON files record the SHA-256 of the
release executable. The paper reads all three files directly.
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
  recording `sbatch` to both `submit.sh` and `easypp submit`. Each submission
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
  The pinned path uses `philox/hpc.conf` and `easypp build --release --jobs 2`,
  including its EasyBuild plan check. Both start with empty private prefixes.
- For reuse, each workflow keeps its own installed prefix. The shell omits
  `eb`. The two easypp variants add `--no-provision`. Only the discovery
  variant starts without `hpc.conf`. It must write the expected module name.
  All three start from new project trees with fresh XDG cache directories
  and no loaded module. The harness verifies that the installed header
  and module file retain their inodes and change timestamps across reuse.
- The script discards a warm-up block. It shuffles both installation orders
  six times each and all six reuse orders twice each with seed 20261218.
  Samples give end-to-end wall milliseconds through successful compilation
  and linking. The sampler runs outside the timer for every trial. Its
  deterministic output is a consistency check across builds.
