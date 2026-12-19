# Batch experiments on Linux

You can submit a native C or C++ program from `src/bin` on a laptop or
a Slurm cluster. For a project with one executable, run

```sh
job=$(easypp jobs submit --release)
easypp jobs
easypp jobs "$job"
easypp jobs logs "$job"
easypp jobs "$job" --json
```

Submission returns the job ID after saving the project inputs and starting
a background supervisor or receiving a Slurm job ID. A successful submission
can still have a failed build or program. Check the exit code in the record.
For projects with several executables, name one and pass arguments after
`--`, as in `easypp jobs submit --release simulation -- "case one"`.

If `sbatch` succeeds but its output is ambiguous, easypp keeps the frozen
snapshot and reports its path. Check `squeue` before resubmitting. For an
array, easypp needs one unambiguous preparation job ID before it can
submit the dependent tasks.

## Choosing where to run

| Command | Behaviour |
| --- | --- |
| `easypp run` | Run in the foreground. Use an existing Slurm allocation, request one for a selected Slurm profile, or run locally. |
| `easypp jobs submit` | Select Slurm when a profile, allocation, `SLURM_CLUSTER_NAME`, `SLURM_CONF`, or an executable `sbatch` is present. Otherwise run locally in the background. |
| `easypp jobs submit --backend local` | Start a local job even when Slurm is configured. |
| `easypp jobs submit --backend slurm` | Require `sbatch` and submit using the [Slurm resource settings](hpc.md#slurm-batch-jobs). |

Both commands accept `--backend local` and `--backend slurm`. Slurm requires
a native program in `src/bin`. An explicit Slurm request for a cross target
or firmware fails before building. A Slurm failure never triggers a local
retry. Local execution bypasses the scheduler
and launches one program instance. It still needs the project's compiler,
libraries and any explicitly configured Lmod modules. On a shared cluster,
follow site policy on where computation may run.

## Arrays and cancellation

```sh
job=$(easypp jobs submit --array 0-9%2 --release simulation)
easypp jobs "${job}_2"
easypp jobs logs "${job}_2"
```

This queues ten tasks with at most two running concurrently. Read
`SLURM_ARRAY_TASK_ID` in the program on either backend. For example,
`std::getenv("SLURM_ARRAY_TASK_ID")` from `<cstdlib>` returns the index as a
string, or a null pointer outside an array. Lists and strides work too,
as in `--array 0-6:2,9%2`. Use up to 100,000 distinct indices. The site
may apply lower limits. Slurm workers check that their task index belongs
to the submitted array, including its stride. On both backends, workers
check the build and program arguments against the saved submission before
starting work.

Local jobs have IDs beginning with `local-`. Local concurrency is capped
at the number of CPUs available to easypp. The array limit controls the
number of concurrent tasks. Use `--jobs` to limit compiler parallelism and
configure application thread pools separately. Each Slurm array task
requests the full resource profile.

Slurm arrays have a separate [preparation job](hpc.md#slurm-batch-jobs).
Submission prints the array ID on standard output and the build job ID on
standard error. Use `easypp jobs logs BUILD_ID` for compiler diagnostics. The
array starts only after the preparation job succeeds. For local arrays,
the first worker builds and subsequent workers reuse that executable.

- `easypp jobs cancel "${job}_2"` requests cancellation of just task 2.
- **`easypp jobs cancel "$job"` cancels the entire array.** The local supervisor
  stops the running process groups and skips queued tasks. Slurm accepts
  numeric IDs and restricts cancellation to jobs named `easypp`. Check the
  cluster and ID first because other projects use the same job name.
  Cancelling a Slurm array leaves the independent preparation job alone.
  You can cancel a pending or running preparation job by its own ID.

In a project, easypp refuses to cancel a Slurm ID that matches multiple
submissions or an index outside the recorded array. When the submission
or its allocation identifies a cluster, easypp also requires a matching
active cluster. Check `scontrol show config` and `SLURM_CLUSTERS` if they
disagree. Easypp refuses cancellation when `SLURM_CLUSTERS` selects
multiple clusters, including `all`. For jobs outside project history
and old records without a cluster, verify the site and ID yourself.

The local supervisor runs without terminal input. It cannot resume after
a reboot. An unfinished task whose supervisor has exited is reported as
`INTERRUPTED`. If an application detaches into its own session, it can
outlive the original process group.

## What the submission freezes

Before queueing, easypp saves the project in a private directory under
`.easypp-experiments/`. It records the content hashes, paths and executable
bits in `files.json` and makes the saved files read-only. Workers check the
tree against the submitted SHA-256 digest. For files of at least 1 MiB,
they reuse a verified digest while the device, inode, size, mode and Linux
change timestamp remain unchanged. When a submission reuses a stored
input, easypp verifies it through the new snapshot link and saves the
digest for workers. On a new build, easypp creates the workspace links
in a private directory before verifying inputs. This accounts for the
timestamp changes caused by linking. The workspace becomes available
only after verification succeeds. One worker computes missing hashes
while the others wait, then each checks the file metadata again.

For arrays with at least 64 input files and directories combined, easypp
also saves one 64-byte record in `tree.sha256`. It binds the submitted
digest to the sorted paths, entry types and file metadata listed above,
including modification times. Later tasks check these values and the
workspace hard links before reusing verification. If the record is
missing or differs, easypp checks the manifest again, including reading
the small files. Archives always verify the contents independently.
Reuse depends on trustworthy private records and a filesystem that
reports changes through file metadata.

Submission holds the project lock while it reads dependency declarations
and snapshots the checkout. It releases the lock before contacting Slurm
or starting a local worker. The snapshot includes `easypp.conf` and
`easypp.lock` when present. Editing the checkout after submission
leaves queued inputs unchanged. For projects with profiles, the submission
records `project_environment` and pins it in the worker arguments. The
environment contributes to the build key. Workers never write discovery
results back into the snapshot.

- The submission also keeps a read-only copy of the running easypp
  executable. With two or more available CPUs, easypp can snapshot the
  executable and project in parallel. Use `--jobs 1` for serial submission.
  Identical workers share storage within the project. The executable's
  SHA-256 digest is recorded separately from the source digest and
  contributes to the build cache key. Slurm checks the worker with
  `sha256sum` before execution, including after a requeue.
- The snapshot includes untracked and Git-ignored project files, data,
  generators, `.env`, an explicitly supplied `--env` file and any existing
  `run.slurm`. Avoid editing inputs while the initial copy is in progress.
- In `src/thirdparty/.easypp/`, only active source dependencies and their
  transitive dependencies enter the snapshot. Old cached copies remain local.
- It skips Git metadata, the top-level `build/`, `.cache/`, `.easypp-runtime/`, experiment
  history, `.easypp-slurm-*` staging paths, `.easypp.lock`,
  `compile_commands.json` and `slurm-*.out`. Project symlinks, special
  files and non-UTF-8 paths cause submission to fail.
- Absolute paths supplied to the program, external libraries, system
  software, network resources and the
  inherited shell environment can still change. Keep these available
  on the execution host. A snapshot alone cannot ensure identical results
  if these external inputs change.

## Storage and reuse

Each submission has its own snapshot and manifest. Within one project,
easypp stores each user's frozen files in `.easypp-experiments/objects-<uid>/`.
Files with identical SHA-256 hashes and executable permissions share one
read-only file through hard links. For example, changing a line of C++ leaves
a 10 GiB input dataset shared across submissions. The editable checkout
stays separate. Avoid changing permissions or editing frozen files directly
because that affects every snapshot sharing them.

Each submission keeps its own launch plans under `launches/`. Identical
executables, project shared libraries and generated runtime data use the
same file store as the inputs. The build directory has separate writable
copies, so rebuilding or cleaning it leaves saved launches intact.

Before a local task starts or Slurm invokes `run.slurm`, easypp checks the
launch files against the SHA-256 hashes in the plan. Slurm checks once per
launch, even with many MPI ranks. Large files use the same verified hash
cache as the inputs. A missing or changed file stops the launch. Easypp also
rejects extra files in the staged `bin/`, `lib/` and `gen/` directories
because they can change which libraries and runtime data the program uses. Keep the
plans and verification records private. These checks detect file changes
and assume the records themselves are trustworthy.

Each task runs in its own `*.work/` directory with links to the frozen
inputs. For example, all tasks can read `data/input.bin` and write their
own `result.csv`. Use a fresh name for output, outside linked input directories.
Keep parameters such as array indices in runtime code. Code generators
can run once for the whole array.

The incremental build cache lives in `.easypp-experiments/builds/`.
Its input files are hard links to the frozen files. Changing only program
arguments allows reuse across submissions. Before reusing a workspace,
easypp checks for added or missing inputs and verifies that the files still
link to the frozen snapshot. If the check fails, wait for workers to finish,
run `easypp jobs clean` and resubmit. Keep generated files under `build/`.
The cache key includes the effective user ID, snapshot digest, backend,
easypp version, build arguments, toolchain environment and CPU identity.
Keep `PATH` and `EASYBUILD_PREFIX` consistent across submissions. Changing
either selects a separate workspace. CUDA builds also check the visible GPU
and use separate workspaces when its identity is unavailable. The regular
builder checks compiled dependencies on the first build for a submission.
Changes to any snapshot inputs, including datasets, can trigger a new build.

### Sharing a project on GPFS or Lustre

On Linux GPFS and Lustre mounts, Easypp uses open file description locks on regular
files to coordinate builds, history updates and cleanup across nodes.
Keep the hidden `.easypp.lock` files in place. Processes sharing a project
need read and write access to its lock file. The visible `easypp.lock`
contains dependency choices and serves a different purpose.

When upgrading, let jobs started with older workers finish before running
cleanup. Older workers used directory locks that only coordinated processes
on the same node on the tested mounts. Check that regular file locking works
across nodes before sharing a checkout. See the [GPFS](compatibility.md#shared-gpfs-storage-on-december-19-2026)
and [Lustre](compatibility.md#shared-lustre-storage-on-december-19-2026) results.

### Measuring and reclaiming space

```sh
easypp jobs --storage
easypp jobs --storage --json
easypp jobs clean --dry-run
easypp jobs clean
```

The storage report scans regular files under `.easypp-experiments/` without
following symlinks. **Allocated** counts filesystem blocks once per file.
**Unique data** counts the length of each file once. **Logical size** adds
the lengths of all paths, including repeated hard links. In shared checkouts,
history and storage reports cover your own submissions, frozen file store,
build caches and archives. The totals include Slurm logs stored with each
submission. They exclude directories, older logs in the project root and
external EasyBuild installations. A large history can take time to scan.
Treat the totals as estimates while workers are creating or consolidating files.

`jobs clean` removes idle, marked experiment build caches and frozen
files with no remaining links from snapshots, launches or other directories.
It covers all project environments and rejects `--environment` and `--target`.
Preview it with `--dry-run`. Collection skips a busy history while a worker
or submission holds a lock. A queued task can recreate its build directory
from the frozen inputs. Ordinary `easypp clean` leaves experiments alone.

On submission, easypp also checks for unused frozen files and build caches idle
for about 30 days. It runs this cleanup at most once per day per user and
project. Both cleanup modes can reclaim marked, unfinished build directories
as soon as the history is idle, even if a worker was killed during setup.
If a restore is interrupted, cleanup also removes its marked temporary
copy once the history is idle. The archive itself stays intact. Directories
without an easypp marker are left alone.

Both cleanup modes preserve submissions, launch files, logs and results.
Budget space for those files, manifests and directory entries as the number
of jobs grows. Use `directory` and `tasks[].work` in the job's JSON record to
locate results.

Array workers start with individual state files. A local array's supervisor
groups them after the workers finish. For new Slurm arrays, run
`easypp jobs ID --json` or `easypp jobs` to group completed records.
Easypp considers ranges of 256 indices independently. It combines a range
only when at least two tasks were submitted in it and every worker in that
range recorded a finish time. A pending, interrupted or missing worker can
leave that range ungrouped. Older submissions keep individual files for
compatibility with their frozen workers.

The first full read spends time writing the groups and reclaiming the
individual files. Later reads use the groups directly. Requeued tasks
update their own entries under a lock. Logs, work directories and results
remain separate per task. Completed `sacct` records have their own cache.
`easypp jobs ID_INDEX --json` reads one task without triggering compaction.

**Treat experiment files as private.** Copies of environment files, program
arguments, logs and compiler flags can contain secrets. Review them before
sharing a record or archiving a project.

### Archiving finished experiments

Run `easypp jobs archive ID` to keep the original and print the path to a private
`.tar.zst` file under `.easypp-experiments/archives/`. The archive contains
the whole submission, including the frozen source, environment file if used,
worker, launch files, logs, task outputs and recorded provenance. It stores
shared files independently and makes links to frozen inputs relative.
Each archive needs space for its own copy of those files. Shared build caches,
external packages and files written outside the submission stay on the host.

To reclaim directory entries, archive directly to a new file on storage
outside the project and explicitly remove the original in the same command.
For example, after checking that Slurm job 123 will not be requeued, run

```sh
easypp jobs 123 --json > /dev/null
easypp jobs archive 123 --remove -o ../experiment-123.tar.zst
easypp jobs clean --dry-run
```

Reading status first caches available Slurm accounting. Archive and restore
work offline. Use the whole job ID, including for arrays. For a reused ID,
pass `--submission NAME` with the directory name shown by `jobs --json`.
Every task and any preparation job must have a worker finish record. Older
Slurm jobs that wrote logs in the checkout cannot be archived this way.
Easypp rejects special files and links outside the submission.

`--remove` requires an idle project history and locks it for the operation.
Stop other programs that write results before archiving. Easypp compares
file and directory metadata before and after export and keeps the original
if it detects a change. The lock only coordinates Easypp operations.
Easypp checks the frozen inputs and worker. For each distinct launch plan
it compares the executable hash with the build report and checks the
executable, project libraries and generated data against the plan. It
writes the archive and reads it back through the zstd checksum before
removing the submission. Run
`easypp jobs clean` to reclaim unused cache files after reviewing the
preview. Keeping archives in the default directory counts toward
`jobs --storage`. A custom path inside the source tree can become part
of the next snapshot.

From an Easypp checkout, restore a trusted archive and inspect the results.

```sh
easypp jobs restore ../experiment-123.tar.zst
easypp jobs 123 --json
easypp jobs logs 123_2
```

Neither command overwrites an existing destination. Restore expects one
complete archive per file. It rejects a truncated tar trailer or a second
archive appended to the first. Restore repeats the hash checks on the
extracted files before publishing the directory. It leaves the archive
intact and marks the record with `submission.restored = true`.
Restored records use saved accounting and cannot be cancelled. Querying
a restored preparation job by its own ID shows only its build status.
Use the array ID for the full record or to archive it again. Restore
does not run the archived code. Checksums detect corruption but do not
authenticate the sender or encrypt the contents.

## Reading logs

`easypp jobs logs` prints the most recently modified log in the project.
Restoring an archive preserves log modification times, including fractions
of a second for new archives. Older archives record only whole seconds.
Use `easypp jobs logs 123` for a single job or a preparation job, and
`easypp jobs logs 123_2` for task 2 of an array. If you enter the array ID
alone, Easypp suggests a command for its first task. Slurm may create
the log only when the job starts. Check `easypp jobs 123` while waiting.

Slurm writes each new submission's logs under
`.easypp-experiments/slurm-<name>/`. Even if two clusters assign the
same job ID, the submissions have separate logs. When an ID matches
more than one submission, easypp lists the choices with their cluster
and submission time. Copy the command for the run you want, for example

```sh
easypp jobs logs 16864373_1 --submission slurm-d7wfJvnYYpHd
```

The selector is the directory name from the `directory` field in
`easypp jobs ID --json`. The `preparation.log` and `tasks[].log` fields
give the full paths. Log lookup works offline. Jobs queued by older
versions still use `slurm-*.out` in the project root. If older jobs
overwrote a shared file, easypp cannot recover the earlier contents.

### Requeued Slurm jobs

When Slurm restarts a preparation job, single job or array task, easypp
uses the [Slurm restart count](https://slurm.schedmd.com/sbatch.html#OPT_SLURM_RESTART_COUNT)
to give it a fresh work directory and log. The program starts again from
the frozen inputs. Application checkpoints require application support.

`easypp jobs logs ID` reads the latest attempt. In `jobs --json`, see
`execution.restart_count` and `execution.previous_attempts` on the task
or preparation job. Each earlier attempt records its execution, work
directory and log. An unfinished worker is marked `INTERRUPTED` when the
next attempt starts. If the earlier worker finishes late, easypp rejects
its update and keeps the newer attempt's record. Usage for earlier attempts
is available if it was cached before the restart. When `sacct` cannot report restart counts,
easypp leaves usage unknown for retries.

## Inspecting provenance

```sh
easypp jobs --builds
easypp jobs "$job" --builds
easypp jobs "${job}_2" --builds --json
```

`--builds` reads saved reports without contacting the scheduler. It lists
each build key once per submission. A task ID selects just the build used
by that task. The output shows the job ID, shortened key, whether the
preparation job or a task produced the report, work performed and CPU.
`reused` means all job counts are zero. Older reports show `work unknown`.
Pending builds without a report have no row.

With `--json`, each row contains `schema_version`, `job`, `cluster` (when known), the
full `build_key`, a `preparation` boolean and the saved `build` report.
Use this view to count compilation across an array without summing a
shared report once per task.

`easypp jobs` shows project history. For a numeric ID with Slurm available,
`easypp jobs ID` queries the active scheduler's queue and falls back to
accounting unless all matching submissions are restored. Use
`easypp jobs ID --json` to see all matching submissions
for your user ID in a shared project, including ones from other clusters.

`easypp jobs ID --json` streams a JSON array with one record per matching
submission. Omit the ID to include project history. For a large array,
specify a task such as `easypp jobs 321_7 --json` to request only that task
and its preparation job from Slurm. For a full export, check the command's
exit status before using the file, since a read error can interrupt the
stream. The first schema version provides these fields.

| Field | Contents |
| --- | --- |
| `directory` | Experiment directory containing `source/`, `files.json` and `job.json` |
| `submission` | Backend, job ID, target, array specification, relative working directory, run arguments, easypp version, Git HEAD when available, source digest and Unix submission time |
| `submission.cluster`, `submission.build_cluster` | Slurm clusters for the job and its separate preparation job, when known |
| `submission.submission_logs` | True for Slurm submissions that keep logs in the submission directory |
| `submission.grouped_tasks` | True when a Slurm array's workers support grouped task records |
| `submission.easypp_sha256` | Digest of the frozen easypp worker, absent on older submissions |
| `preparation` | Slurm array build job ID, log path, execution state and available accounting |
| `preparation.build` | Build report from the Slurm preparation job, when available |
| `tasks[].execution` | State, Unix start and finish times, exit code, build key, execution allocation and available resource usage |
| `tasks[].build` | Successful build report including compilers, flags, dependency metadata, loaded modules, CPU, Slurm allocation details when available and executable digest |
| `tasks[].work`, `tasks[].log` | Working directory and output path for the task |

The `work` object in each build report counts jobs easypp ran after
checking the incremental cache. It records `generator_jobs`, `compiler_jobs`
(including header unit precompilation), `archives`, `shared_library_links`,
`device_links` and `executable_links`. All zeros mean easypp reused the
build outputs. A missing `work` field in an older report means the counts
are unknown. An external compiler cache can still satisfy a compiler job.

Tasks using the same build key within one submission share one report.
Count it once, including when it also appears under `preparation.build`.
The same key in another submission has its own incremental build check.

Slurm can assign the preparation job and the array tasks to different
CPU models. Compare `preparation.execution.build_key` with
`tasks[].execution.build_key`. If they differ, inspect `preparation.build.cpu`
and `tasks[].build.cpu` to see which CPUs produced the builds. The task
can reuse an existing compatible build or compile one for its node.
The [Iris qualification](compatibility.md#hpc-qualification-results)
shows this happening in a real array.

Use the source digest to distinguish uncommitted changes at the same Git
revision. For local jobs usage includes any build work performed by that task,
with CPU times in microseconds and peak resident memory in KiB. Slurm
usage comes from `sacct` and preserves the scheduler's time and memory
units for each step. Run `jobs --json` on the submitting cluster after
completion to save available accounting data before the site expires it.
Easypp matches jobs and steps by cluster and ID. For older submissions,
it looks for the cluster in the allocation or cached accounting. If the
cluster is unknown and multiple clusters return the same ID, easypp
skips the ambiguous live data. It also keeps saved results when two
matching submissions used the same ID on the same cluster.
Fields can be absent while a task is queued, after a failed build or
when accounting is unavailable.
