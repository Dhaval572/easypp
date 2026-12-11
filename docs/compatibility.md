# The Easypp 1.0 compatibility contract

This is the proposed contract for 1.0. The stable scope starts with packaged
x86-64 Linux and the ordinary C and C++ build, test, and install workflows.
The release guide describes the platform and toolchain coverage.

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

## Command-line automation

Use `easypp build`, `run`, and `test` for the default workflow. Use
`build --libs`, `--binaries`, and `--test` to select build products.
Pass program or test arguments after `--`.

- `build` returns zero on success and a nonzero status on failure.
- `run` forwards the launched program's normal exit code.
- `test` returns zero for a passing suite and a nonzero status for a failing,
  interrupted, or timed-out suite or an execution error. An unmatched explicit
  filter fails. An unfiltered project with no tests can succeed without running
  anything. Use `--results` to require a suite for grading.
- `test --list` lists matching names without building and succeeds with an
  empty list when no names match.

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

For a classroom pilot, give students the packaged binary and
[getting-started guide](getting-started.md). Check whether they can build and
run a project, diagnose a missing dependency, and share test feedback.
Have the instructor reproduce a submission's test run from a separate
checkout using the recorded environment.
