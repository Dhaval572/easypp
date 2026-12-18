# Reproduce the HPC comparisons

The archived run on 18 December 2026 used easypp at
`83b869fecf4edfd7b4f22ea75489568abd656aea` and the example catalog at
`2c3b92ab9e715a695cbdf93c5406b71ecc69b38a`. The two JSON files record
the SHA-256 of the release executable. The paper reads both files directly.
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
