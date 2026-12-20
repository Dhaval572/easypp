use super::support::*;

#[test]
fn explicit_slurm_never_falls_back_to_cross_or_firmware_runners() {
    let p = Project::temporary("slurm-target");
    let reject = |options: &[&str]| {
        let out = p.fails(&[&["run", "--backend", "slurm"][..], options].concat());
        assert!(out.contains("--backend slurm requires a native"), "{out}");
        assert!(!p.exists("build"));
    };
    p.write("src/bin/demo.c", "int main(void) { return 0; }\n");
    p.write("src/firmware/demo/main.c", "void main(void) {}\n");
    reject(&["--target", "aarch64-linux-gnu", "--sysroot", "."]);
    reject(&["--board", "demo"]);
    p.remove("src/bin");
    reject(&[]);
}

#[test]
fn slurm_limits_explicit_job_counts_even_without_a_cpu_request() {
    let p = Project::temporary("slurm-cpu");
    p.write("src/bin/check.c", "int main(void) { return 0; }\n");
    for cpus in [None, Some("1")] {
        let mut cmd = Command::new(easypp());
        cmd.current_dir(&p.dir)
            .args(["build", "--release", "-j8"])
            .env("SLURM_JOB_ID", "456")
            .env_remove("SLURM_CPUS_PER_TASK");
        if let Some(value) = cpus {
            cmd.env("SLURM_CPUS_PER_TASK", value);
        }
        let out = cmd.output().unwrap();
        assert!(
            out.status.success() && text(&out).contains("limiting --jobs to 1"),
            "{}",
            text(&out)
        );
    }
}

#[test]
fn slurm_runs_create_and_reuse_a_launcher() {
    use std::os::unix::fs::PermissionsExt;

    if !have("pkg-config") {
        return;
    }
    let p = Project::temporary("slurm-launcher");
    p.write(
        "src/bin/probe.c",
        "/*\n#include <mpi.h>\n*/\n#include <string.h>\nint main(int argc, char **argv) { return argc != 2 || strcmp(argv[1], \"two words\"); }\n",
    );
    // The launcher needs all four ranks and both libraries, but only the
    // private worker should receive the MPI compiler flags.
    p.write(
        "src/bin/parallel.c",
        r#"#include "parallel/parallel.h"
#ifdef MPI_PRIVATE
#error MPI flags leaked to the executable
#endif
int main(void) { return run_parallel(); }
"#,
    );
    p.write("src/libs/parallel/parallel.h", "int run_parallel(void);\n");
    p.write(
        "src/libs/parallel/parallel.c",
        r#"#include <worker/worker.h>
#ifdef MPI_PRIVATE
#error MPI flags leaked to the wrapper
#endif
int run_parallel(void) { return run_worker(); }
"#,
    );
    p.write("src/libs/worker/worker.h", "int run_worker(void);\n");
    p.write(
        "src/libs/worker/worker.c",
        r#"#include <mpi.h>
#ifndef MPI_PRIVATE
#error Missing MPI flags
#endif
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
int run_worker(void) {
    const char *rank = getenv("SLURM_PROCID");
    const char *value = getenv("MPI_FIXTURE");
    if (!rank || !value || strcmp(value, "line one\nline two=2")
        || getenv("MPI_REMOVED") || getenv("EASYPP_SLURM_PLAN")) return 1;
    puts(rank);
    return 0;
}
"#,
    );
    p.write("mpi/include/mpi.h", "/* synthetic MPI header */\n");
    p.write(
        "mpi/pkgconfig/ompi-c.pc",
        &format!(
            "Name: MPI fixture\nDescription: MPI fixture\nVersion: 1\nCflags: -I{}/mpi/include -DMPI_PRIVATE\n",
            p.dir.display(),
        ),
    );
    p.write(
        "tools/lmod",
        r#"#!/bin/sh
set -eu
case "$2 $3" in
    '-t avail')
        printf 'mpi/OpenMPI/1\n' >&2
        if [ "${EASYPP_SLURM_PHASE-}" = prepare ]; then
            printf 'mpi/MPICH/1\n' >&2
        fi
        ;;
    'load mpi/MPICH/1')
        echo 'export LOADEDMODULES=mpi/MPICH/1'
        echo 'export PKG_CONFIG_PATH="$PWD/mpi/pkgconfig"'
        ;;
    'load mpi/OpenMPI/1')
        test "$EASYBUILD_PREFIX" = "$PWD/requested-prefix"
        echo 'export LOADEDMODULES=mpi/OpenMPI/1'
        printf '%s\n' "export MPI_FIXTURE=\$'line one\\nline two=2'" 'unset MPI_REMOVED'
        echo 'export PKG_CONFIG_PATH="$PWD/mpi/pkgconfig"'
        ;;
    *) exit 1 ;;
esac
"#,
    );
    p.write(
        "tools/srun",
        r#"#!/bin/sh
set -eu
if [ "$1" = --mpi=list ]; then
    printf 'MPI plugin types are...\n none\n pmi2\n pmix\nspecific pmix plugin versions available: pmix_v6\n' >&2
    exit 0
fi
log="$EASYPP_SLURM_PHASE-options"
test -z "${PMI_RANK+x}"
test -z "${PMIX_RANK+x}"
printf 'step\n' >> "$log"
tasks=1
while [ "${1#--}" != "$1" ]; do
    printf '%s\n' "$1" >> "$log"
    case "$1" in --ntasks=*) tasks=${1#*=} ;; esac
    shift
done
if [ "$EASYPP_SLURM_PHASE" = prepare ]; then
    test "$tasks" -eq 1
    if [ -f slow-prepare ]; then
        sleep 11
    fi
    SLURM_STEP_ID=0 SLURM_NTASKS=1 EASYBUILD_PREFIX="$PWD/site-prefix" exec "$@"
fi
test "$SLURM_GPU_BIND" = closest
test "$SLURM_CPU_BIND" = cores
test "$SLURM_GPUS_PER_TASK" = 1
if [ "$tasks" -eq 1 ]; then test "$SLURM_MPI_TYPE" = none; fi
printf '%s\n' "$OMP_NUM_THREADS" >> openmp-threads
printf '%s\n' "${OMP_THREAD_LIMIT-}" >> thread-limit
rank=0
while [ "$rank" -lt "$tasks" ]; do
    SLURM_STEP_ID=1 SLURM_PROCID=$rank CC=/missing-compiler "$@"
    rank=$((rank+1))
done
"#,
    );
    p.write(
        "tools/salloc",
        r#"#!/bin/sh
set -eu
while [ "${1#--}" != "$1" ]; do
    printf '%s\n' "$1" >> salloc-options
    case "$1" in
        --ntasks=*) export SLURM_NTASKS=${1#*=} ;;
        --cpus-per-task=*) export SLURM_CPUS_PER_TASK=${1#*=} ;;
    esac
    shift
done
SLURM_JOB_ID=456 SLURM_STEP_ID=4294967290 SLURM_STEPID=4294967290 \
    SLURM_PTY_PORT=43239 SLURM_PROCID=0 SLURM_MPI_TYPE=pmix exec "$@"
"#,
    );
    p.write("tools/mpichversion", "#!/bin/sh\necho --with-pmi=pmi2\n");
    for tool in ["lmod", "salloc", "srun", "mpichversion"] {
        fs::set_permissions(
            p.dir.join("tools").join(tool),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }
    let path = std::env::join_paths(
        std::iter::once(p.dir.join("tools"))
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let run = |active_allocation: bool, args: &[&str]| {
        let mut command = Command::new(easypp());
        command
            .args(args)
            .current_dir(&p.dir)
            .env("PATH", &path)
            .env("LMOD_CMD", p.dir.join("tools/lmod"))
            .env("MPI_REMOVED", "remove me")
            .env("EASYBUILD_PREFIX", p.dir.join("requested-prefix"))
            .env("PKG_CONFIG_LIBDIR", p.dir.join("no-system-mpi"))
            .env_remove("PKG_CONFIG_PATH")
            .env_remove("LOADEDMODULES")
            .env_remove("SLURM_JOB_ID")
            .env_remove("SLURM_STEP_ID")
            .env_remove("SLURM_STEPID")
            .env_remove("SLURM_PTY_PORT")
            .env_remove("SLURM_MPI_TYPE")
            .env_remove("PMIX_RANK")
            .env_remove("PMI_RANK")
            .env_remove("OMP_NUM_THREADS")
            .env("OMP_THREAD_LIMIT", "64")
            .env_remove("EASYPP_SLURM_LAUNCHED");
        if active_allocation {
            command
                .env("SLURM_JOB_ID", "123")
                .env("SLURM_PTY_PORT", "12345")
                .env("SLURM_MPI_TYPE", "pmix")
                .env("PMI_RANK", "0")
                .env("SLURM_NTASKS", "4")
                .env("SLURM_CPUS_PER_TASK", "2");
        }
        command.output().unwrap()
    };

    let serial = ["run", "--release", "probe", "--", "two words"];
    let local = run(false, &serial);
    assert!(local.status.success(), "{}", text(&local));
    assert!(!p.exists("run.slurm"));
    p.remove("easypp.lock");
    p.remove("build");
    let profile = "[environment.hpc.slurm]\nnodes = 2\ntasks_per_node = 2\ncpus_per_task = 3\ngpus_per_node = 2\ngpus_per_task = 1\ngpu_bind = \"closest\"\ncpu_bind = \"cores\"\nmpi = \"pmix_v6\"\naccount = \"science\"\nmemory = \"8G\"\npartition = \"interactive\"\nqos = \"debug\"\nconstraint = \"gpu\"\ntime = \"00:05:00\"\n";
    p.write("easypp.conf", profile);
    p.write("slow-prepare", "");
    let first = run(true, &serial);
    p.remove("slow-prepare");
    assert!(first.status.success(), "{}", text(&first));
    let first = text(&first);
    assert!(
        first.contains("still waiting for the build step in Slurm job"),
        "{first}"
    );
    assert!(first.contains("Wrote run.slurm"), "{first}");
    assert_eq!(first.matches("Compiling src/bin/probe.c").count(), 1);
    assert!(!p.exists("salloc-options"));
    let launcher = fs::read_to_string(p.dir.join("run.slurm")).unwrap();
    let edited = format!("echo edited-launcher >&2\n{launcher}");
    p.write("run.slurm", &edited);
    let second = run(false, &["run", "--release", "parallel"]);
    assert!(second.status.success(), "{}", text(&second));
    assert_eq!(String::from_utf8_lossy(&second.stdout), "0\n1\n2\n3\n");
    let second = text(&second);
    assert!(
        second.contains("Slurm resources (2 node(s), 4 task(s), 3 CPU(s) per task)"),
        "{second}"
    );
    assert!(second.contains("edited-launcher"), "{second}");
    assert_eq!(second.matches("Compiling src/bin/parallel.c").count(), 1);
    assert_eq!(
        first
            .matches("Compiling src/libs/parallel/parallel.c")
            .count()
            + second
                .matches("Compiling src/libs/parallel/parallel.c")
                .count(),
        1,
        "{first}\n{second}"
    );
    assert_eq!(fs::read_to_string(p.dir.join("run.slurm")).unwrap(), edited);
    assert_eq!(
        fs::read_to_string(p.dir.join("easypp.conf")).unwrap(),
        profile
    );
    assert!(
        fs::read_to_string(p.dir.join("easypp.lock"))
            .unwrap()
            .contains("mpi/OpenMPI/1")
    );
    assert_eq!(
        fs::read_to_string(p.dir.join("salloc-options")).unwrap(),
        "--nodes=2\n--ntasks=4\n--ntasks-per-node=2\n--cpus-per-task=3\n--gres=gpu:2\n--account=science\n--mem=8G\n--partition=interactive\n--qos=debug\n--constraint=gpu\n--time=00:05:00\n"
    );
    let build_steps = fs::read_to_string(p.dir.join("prepare-options")).unwrap();
    assert_eq!(build_steps.matches("--ntasks=1\n").count(), 2);
    let launch_steps = fs::read_to_string(p.dir.join("launch-options")).unwrap();
    assert_eq!(
        launch_steps,
        concat!(
            "step\n--kill-on-bad-exit=1\n--cpus-per-task=2\n--nodes=1\n--ntasks=1\n",
            "step\n--kill-on-bad-exit=1\n--cpus-per-task=3\n--ntasks=4\n--mpi=pmix_v6\n",
        )
    );
    assert_eq!(
        fs::read_to_string(p.dir.join("openmp-threads")).unwrap(),
        "2\n3\n"
    );
    assert_eq!(
        fs::read_to_string(p.dir.join("thread-limit")).unwrap(),
        "2\n3\n"
    );
    let recorded = fs::read_to_string(p.dir.join("easypp.conf")).unwrap();
    p.write("easypp.conf", &recorded.replace("pmix_v6", "pmix_v99"));
    let unavailable = run(true, &["run", "--release", "parallel"]);
    assert!(
        !unavailable.status.success()
            && text(&unavailable).contains("pmix_v99")
            && text(&unavailable).contains("[environment.hpc.slurm]"),
        "{}",
        text(&unavailable)
    );
    p.write("easypp.conf", &recorded);

    p.write("src/bin/probe.c", "#error failed build\n");
    let failure = run(true, &serial);
    assert!(!failure.status.success(), "{}", text(&failure));
    assert!(text(&failure).contains("failed build"));
    assert_eq!(
        fs::read_to_string(p.dir.join("launch-options")).unwrap(),
        launch_steps
    );

    // Another writer may replace the build between the two Slurm steps.
    // Overwrite in place so hard links cannot pass as isolated copies.
    p.write(
        "run.slurm",
        &format!(r#"
set -eu
cp "$EASYPP_SLURM_PLAN" saved-plan.json
release="$PWD/build/environment/hpc/shared/release"
sha256sum "$release/bin/parallel" "$release/lib/libparallel.so" "$release/lib/libworker.so" > expected-hashes
cp /bin/false "$release/bin/parallel"
: > "$release/lib/libparallel.so"
: > "$release/lib/libworker.so"
export LD_LIBRARY_PATH="$release/lib:${{LD_LIBRARY_PATH-}}"
{launcher}"#),
    );
    let isolated = run(
        true,
        &["run", "--release", "--linkage", "shared", "parallel"],
    );
    assert!(isolated.status.success(), "{}", text(&isolated));
    assert_eq!(String::from_utf8_lossy(&isolated.stdout), "0\n1\n2\n3\n");
    let saved = fs::read_to_string(p.dir.join("saved-plan.json")).unwrap();
    for line in fs::read_to_string(p.dir.join("expected-hashes"))
        .unwrap()
        .lines()
    {
        assert!(
            saved.contains(line.split_whitespace().next().unwrap()),
            "{saved}"
        );
    }
    assert!(fs::read_dir(&p.dir).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".easypp-slurm-")
    }));
}

#[test]
fn submit_passes_resources_and_literal_program_arguments_to_sbatch() {
    use std::os::unix::fs::PermissionsExt;
    let p = Project::temporary("batch");
    p.write("src/submit", "");
    p.write(
        "src/bin/submit.c",
        "#error must not compile on login node\n",
    );
    p.write(
        "easypp.conf",
        "[environment.hpc.slurm]\nnodes = 2\ntasks_per_node = 3\ncpus_per_task = 4\nmemory = \"8G\"\n",
    );
    p.write(
        "tools/sbatch",
        r#"#!/bin/bash
set -eu
while [[ $1 == --* ]]; do
    echo "$1" >> options
    if [[ $1 == --chdir ]]; then shift; fi
    shift
done
[[ -x $2/easypp && $3 =~ ^[0-9a-f]{64}$ ]]
shift 3
printf '%s\n' "$@" > arguments
echo '123;test-cluster'
"#,
    );
    fs::set_permissions(
        p.dir.join("tools/sbatch"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let mut sbatch = Command::new(easypp());
    sbatch.current_dir(p.dir.join("src")).env(
        "PATH",
        std::env::join_paths(
            std::iter::once(p.dir.join("tools"))
                .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap(),
    );
    let output = sbatch
        .args([
            "--env",
            "submit",
            "jobs",
            "submit",
            "--release",
            "-j3",
            "--no-provision",
            "--linkage",
            "shared",
            "submit",
            "--",
            "two words",
            "$(touch injected)",
            "--release",
            "",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output));
    assert_eq!(output.stdout, b"123\n");
    let options = fs::read_to_string(p.dir.join("src/options")).unwrap();
    for flag in [
        "--parsable",
        "--nodes=2",
        "--ntasks=6",
        "--ntasks-per-node=3",
        "--cpus-per-task=4",
        "--mem=8G",
    ] {
        assert!(options.lines().any(|line| line == flag), "{options}");
    }
    let output_dir = |flags: &str, pattern: &str| {
        let output = flags
            .lines()
            .find_map(|s| s.strip_prefix("--output="))
            .unwrap();
        let path = Path::new(output);
        assert_eq!(path.file_name().unwrap(), pattern);
        let dir = path.parent().unwrap();
        assert!(dir.starts_with(".easypp-experiments"));
        assert!(p.dir.join(dir).join("job.json").is_file());
        dir.to_owned()
    };
    let single = output_dir(&options, "slurm-%j.out");
    assert_eq!(
        fs::read_to_string(p.dir.join("src/arguments")).unwrap(),
        "--easypp-worker\n--environment\nhpc\n--release\n--no-provision\n--jobs\n3\n--linkage\nshared\nsubmit\n--\ntwo words\n$(touch injected)\n--release\n\n"
    );
    assert!(!p.exists("src/injected") && !p.exists("build"));
    let array = Command::new(easypp())
        .current_dir(&p.dir)
        .env("PATH", p.dir.join("tools"))
        .args(["jobs", "submit", "--array", "1-9:2%3"])
        .output()
        .unwrap();
    assert!(array.status.success(), "{}", text(&array));
    let flags = fs::read_to_string(p.dir.join("options")).unwrap();
    assert!(flags.contains("--array=1-9:2%3\n"), "{flags}");
    let (build, execute) = flags.split_once("--chdir\n").unwrap();
    assert!(build.contains("--nodes=1\n") && build.contains("--ntasks=1\n"));
    let preparation = output_dir(build, "slurm-%j.out");
    assert_ne!(preparation, single);
    assert_eq!(preparation, output_dir(execute, "slurm-%A_%a.out"));
    assert!(!build.contains("--array="));
    assert!(execute.contains("--nodes=2\n") && execute.contains("--ntasks=6\n"));
    assert!(execute.contains("--dependency=afterok:123\n"));
    assert!(execute.contains("--kill-on-invalid-dep=yes\n"));
    assert!(!execute.contains("slurm-%j.out"));

    let dir = p.dir.join(preparation);
    let reject = |dir: &Path, index: &str, args: &[&str], reason: &str| {
        let out = Command::new(dir.join("easypp"))
            .current_dir(dir)
            .env("PATH", p.dir.join("tools"))
            .env("SLURM_ARRAY_TASK_ID", index)
            .env_remove("SLURM_RESTART_COUNT")
            .env_remove("SLURM_JOB_ID")
            .arg("--easypp-worker")
            .args(args)
            .output()
            .unwrap();
        assert!(
            !out.status.success() && text(&out).contains(reason),
            "{}",
            text(&out)
        );
    };
    reject(&p.dir.join(single), "1", &["--build-only"], "only arrays");
    for index in ["2", "11", "03"] {
        reject(&dir, index, &["--"], "SLURM_ARRAY_TASK_ID");
    }
    assert!(!dir.join("2.json").exists());
    assert!(!dir.join("11.json").exists());
    assert!(!dir.join("3.json").exists());
    reject(&dir, "3", &["--", "unexpected"], "arguments differ");
    reject(&dir, "5", &["--release", "--"], "arguments differ");
    for index in ["3", "5"] {
        assert!(!dir.join(format!("{index}.work")).exists());
        let record = fs::read(dir.join(format!("{index}.json"))).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&record).unwrap()["state"],
            "FAILED"
        );
    }
    // A failed initial verification must leave no workspace for a later task.
    fs::write(dir.join("source/extra"), "unexpected").unwrap();
    reject(
        &dir,
        "7",
        &["--environment", "hpc", "--"],
        "SHA-256 verification",
    );
    let builds = dir.parent().unwrap().join("builds");
    assert!(!builds.exists() || fs::read_dir(builds).unwrap().next().is_none());
    assert!(!dir.join("7.work").exists());
}

#[test]
fn batch_commands_read_logs_and_only_cancel_one_valid_job() {
    use std::os::unix::fs::PermissionsExt;
    let p = Project::temporary("batch-management");
    p.write("src/bin/check.c", "");
    p.write(".env", "deliberately malformed\n");
    p.write("slurm-42_1.out", "a line\nmore\n");
    p.write("slurm-other.out", "unrelated");
    p.write(
        "tools/scancel",
        "#!/bin/sh\necho \"$@\" >> cancelled\nexit 7\n",
    );
    p.write(
        "tools/squeue",
        "#!/bin/sh\ncase $* in *--jobs=42*) exit 0;; *) echo 55 RUNNING;; esac\n",
    );
    p.write(
        "tools/sacct",
        "#!/bin/sh\ncase $* in *--jobs=42*) echo '42 COMPLETED';; esac\n",
    );
    for tool in ["squeue", "sacct", "scancel"] {
        fs::set_permissions(
            p.dir.join("tools").join(tool),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }
    let run = |args: &[&str]| {
        Command::new(easypp())
            .current_dir(&p.dir)
            .env("PATH", p.dir.join("tools"))
            .args(args)
            .output()
            .unwrap()
    };
    for args in [vec!["jobs", "logs"], vec!["jobs", "logs", "42_1"]] {
        assert_eq!(run(&args).stdout, b"a line\nmore\n");
    }
    for id in [
        "0",
        "-1",
        "1,2",
        "1_[2-3]",
        "1_",
        "4294967295",
        "1_4294967295",
        "1_01",
        "all",
        "../../other",
        "1;2",
    ] {
        assert!(!run(&["jobs", "cancel", id]).status.success());
    }
    assert!(!p.exists("cancelled"));
    assert_eq!(run(&["jobs", "cancel", "42_1"]).status.code(), Some(7));
    assert_eq!(
        fs::read_to_string(p.dir.join("cancelled")).unwrap(),
        "--name=easypp 42_1\n"
    );
    assert!(text(&run(&["jobs"])).contains("55 RUNNING"));
    assert!(text(&run(&["jobs", "55"])).contains("55 RUNNING"));
    assert!(text(&run(&["jobs", "42"])).contains("42 COMPLETED"));
}
