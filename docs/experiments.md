# Batch experiments on Linux

You can submit a native C or C++ program from `src/bin` on a laptop or
a Slurm cluster. For a project with one executable, run

```sh
job=$(easypp submit --release)
easypp status
easypp status "$job"
easypp logs "$job"
easypp status "$job" --json
```

Submission returns the job ID after saving the project inputs and starting
a background supervisor or receiving a Slurm job ID. A successful submission
can still have a failed build or program. Check the exit code in the record.
For projects with several executables, name one and pass arguments after
`--`, as in `easypp submit --release simulation -- "case one"`.

## Choosing where to run

| Command | Behaviour |
| --- | --- |
| `easypp run` | Run in the foreground. Use an existing Slurm allocation, request one for a configured `[slurm]` profile, or run locally. |
| `easypp submit` | Select Slurm when a profile, allocation, `SLURM_CLUSTER_NAME`, `SLURM_CONF`, or an executable `sbatch` is present. Otherwise run locally in the background. |
| `easypp submit --backend local` | Start a local job even when Slurm is configured. |
| `easypp submit --backend slurm` | Require `sbatch` and submit using the [Slurm resource settings](hpc.md#slurm-batch-jobs). |

Both commands accept `--backend local` and `--backend slurm`. A Slurm
failure never triggers a local retry. Local execution bypasses the scheduler
and launches one program instance. It still needs the project's compiler,
libraries and any explicitly configured Lmod modules. On a shared cluster,
follow site policy on where computation may run.

## Arrays and cancellation

```sh
job=$(easypp submit --array 0-9%2 --release simulation)
easypp status "${job}_2"
easypp logs "${job}_2"
```

This queues ten tasks with at most two running concurrently. Read
`SLURM_ARRAY_TASK_ID` in the program on either backend. For example,
`std::getenv("SLURM_ARRAY_TASK_ID")` from `<cstdlib>` returns the index as a
string, or a null pointer outside an array. Lists and strides work too,
as in `--array 0-6:2,9%2`. Use up to 100,000 distinct indices. The site
may apply lower limits.

Local jobs have IDs beginning with `local-`. Local concurrency is capped
at the number of CPUs available to easypp. The array limit controls the
number of concurrent tasks. Use `--jobs` to limit compiler parallelism per
task and configure application thread pools separately. Each Slurm task
requests the full resource profile.

- `easypp cancel "${job}_2"` requests cancellation of just task 2.
- **`easypp cancel "$job"` cancels the entire array.** The local supervisor
  stops the running process groups and skips queued tasks. Slurm accepts
  numeric IDs and restricts cancellation to jobs named `easypp`. Check the
  cluster and ID first because other projects use the same job name.

The local supervisor runs without terminal input. It cannot resume after
a reboot. An unfinished task whose supervisor has exited is reported as
`INTERRUPTED`. If an application detaches into its own session, it can
outlive the original process group.

## What the submission freezes

Before queueing, easypp copies the project into a private directory under
`.easypp-experiments/`. It records the content hashes, paths and executable
bits in `files.json` and makes the saved files read-only. Each task builds
and runs in a separate writable copy. The worker checks that copy against
the submitted SHA-256 digest before running it. Editing the original sources,
changing `hpc.conf` or cleaning the checkout after submission leaves the
queued inputs unchanged.

- The snapshot includes untracked and Git-ignored project files, data,
  generators, `.env`, an explicitly supplied `--env` file and any existing
  `run.slurm`. Avoid editing inputs while the initial copy is in progress.
- It skips Git metadata, the top-level `build/`, `.cache/`, experiment
  history, `.easypp-slurm-*` staging paths, `.easypp.lock`,
  `compile_commands.json` and `slurm-*.out`. Project symlinks, special
  files and non-UTF-8 paths cause submission to fail.
- Absolute paths supplied to the program, files outside the project,
  the easypp executable, system software, network resources and the
  inherited shell environment can still change. Keep these available
  on the execution host. A snapshot alone cannot ensure identical results
  if these external inputs change.

**Plan for storage.** Each array task retains its own working tree,
build and relative output files. Large datasets multiply the storage cost.
Use the `work` field in the JSON record to locate results. `easypp clean`
preserves history. After all tasks finish, archive or remove the individual
experiment directory when its results are no longer needed. Slurm output
files live separately in the project root.

**Treat experiment files as private.** Copies of environment files, program
arguments, logs and compiler flags can contain secrets. Review them before
sharing a record or archiving a project.

## Inspecting provenance

`easypp status` shows project history. For a numeric ID with Slurm available,
`easypp status ID` queries the live queue and falls back to accounting.
`easypp logs` prints the most recently modified matching log in the project.
The log may be unavailable until the task starts.

`easypp status ID --json` returns a JSON array with one record per matching
submission. Omit the ID to include project history. The first schema version
provides these fields.

| Field | Contents |
| --- | --- |
| `directory` | Experiment directory containing `source/`, `files.json` and `job.json` |
| `submission` | Backend, job ID, target, array specification, relative working directory, run arguments, easypp version, Git HEAD when available, source digest and Unix submission time |
| `tasks[].execution` | State, Unix start and finish times, exit code and available resource usage |
| `tasks[].build` | Successful build report including compilers, flags, dependency metadata, loaded modules, CPU, Slurm allocation details when available and executable digest |
| `tasks[].work`, `tasks[].log` | Working directory and output path for the task |

Use the source digest to distinguish uncommitted changes at the same Git
revision. For local jobs the usage record covers the build and program,
with CPU times in microseconds and peak resident memory in KiB. Slurm
usage comes from `sacct` and preserves the scheduler's time and memory
units for each step. Run `status --json` on the submitting cluster after
completion to save available accounting data before the site expires it.
Fields can be absent while a task is queued, after a failed build or
when accounting is unavailable.
