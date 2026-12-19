"""Time offline Slurm history on Linux. No jobs are sent to a scheduler."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import statistics
import subprocess
import sys
import tempfile
import time


def measure(command, cwd, env):
    start = time.monotonic()
    with subprocess.Popen(command, cwd=cwd, env=env, stdout=subprocess.DEVNULL) as child:
        _, status, usage = os.wait4(child.pid, 0)
        child.returncode = os.waitstatus_to_exitcode(status)
        if child.returncode:
            raise subprocess.CalledProcessError(child.returncode, command)
    return (time.monotonic() - start) * 1000, usage.ru_maxrss / 1024


def populate(directory, count, archive):
    # One shared build, a work directory, a result, a log and a state per
    # task. Include the grouped terminal accounting read by offline status.
    key = "a" * 64
    bundle = directory / "launches" / key
    bundle.mkdir(parents=True)
    report = {"schema_version": 1, "work": {"compiler_jobs": 1}, "flags": "x" * 1024}
    if archive:
        # A synthetic launch plan with a real digest exercises the same
        # consistency checks as a completed build. No program is executed.
        exe = bundle / "bin/check"
        exe.parent.mkdir()
        exe.write_bytes(b"#!/bin/sh\nexit 0\n")
        exe.chmod(0o500)
        digest = hashlib.sha256(exe.read_bytes()).hexdigest()
        report["executable_sha256"] = digest
        plan = dict(
            executable=str(exe), qml=False, mpi=False, modules=[], sha256={"bin/check": digest}
        )
        (bundle / "plan.json").write_text(json.dumps(plan))
    (bundle / "build.json").write_text(json.dumps(report))
    state = json.dumps(dict(state="COMPLETED", started=1, finished=2, exit=0, build_key=key))
    (directory / "prepare.json").write_text(state)
    for start in range(0, count, 256):
        group = {}
        for i in range(start, min(start + 256, count)):
            (directory / f"{i}.json").write_text(state)
            (directory / f"slurm-42_{i}.out").write_text("done\n")
            work = directory / f"{i}.work"
            work.mkdir()
            (work / "result").write_text(f"{i}\n" if archive else "42\n")
            group[f"42_{i}"] = dict(cluster="bench", state="COMPLETED", elapsed_seconds=1)
        (directory / f"accounting-{start // 256}.json").write_text(json.dumps(group))


def benchmark(binary, count, base, trace, archive):
    with tempfile.TemporaryDirectory(dir=base) as tmp:
        root = Path(tmp).resolve()
        tools = root / "tools"
        tools.mkdir()
        sbatch = tools / "sbatch"
        sbatch.write_text(
            "#!/bin/sh\ncase $* in *--array=*) echo '42;bench';; *) echo '41;bench';; esac\n"
        )
        sbatch.chmod(0o700)
        project = root / "project"
        (project / "src/bin").mkdir(parents=True)
        (project / "src/bin/check.c").write_text("int main(void){return 0;}")
        env = dict(PATH=str(tools), HOME=str(root))
        submit = [binary, "jobs", "submit", "--backend", "slurm", "--array", f"0-{count-1}"]
        ms, rss = measure(submit, project, env)
        print(f"{count},submit,{ms:.2f},{rss:.1f},", flush=True)
        (directory,) = (project / ".easypp-experiments").glob("slurm-*")
        populate(directory, count, archive)
        status = [binary, "jobs", "--json"]
        single = [*status, f"42_{count-1}"]
        before = subprocess.check_output(single, cwd=project, env=env)
        (row,) = json.loads(before)
        (task,) = row["tasks"]
        assert task["execution"]["usage"]["cluster"] == "bench" and task["build"]
        # A full read can compact finished groups. Keep its one-time work
        # separate from repeated queries, and compare the selected task.
        ms, rss = measure(status, project, env)
        print(f"{count},first_full,{ms:.2f},{rss:.1f},", flush=True)
        assert before == subprocess.check_output(single, cwd=project, env=env)
        for name, command in [
            ("single", single),
            ("builds", [*status, "--builds"]),
            ("full", status),
            ("storage", [*status, "--storage"]),
        ]:
            timings, peaks = zip(*(measure(command, project, env) for _ in range(3)))
            calls = ""
            if trace:
                report = root / "strace"
                subprocess.run(
                    [
                        trace,
                        "-qq",
                        "-c",
                        "-U",
                        "calls,name",
                        "-e",
                        "trace=%file",
                        "-o",
                        report,
                        *command,
                    ],
                    check=True,
                    cwd=project,
                    env=env,
                    stdout=subprocess.DEVNULL,
                )
                calls = int(report.read_text().splitlines()[-1].split()[0])
                assert calls >= count if name == "storage" else calls > 0
            print(
                f"{count},{name},{statistics.median(timings):.2f},{max(peaks):.1f},{calls}",
                flush=True,
            )
        usage = json.loads(subprocess.check_output([*status, "--storage"], cwd=project, env=env))
        if row["submission"].get("grouped_tasks"):
            groups = loose = 0
            with os.scandir(directory) as entries:
                for entry in entries:
                    stem, ext = os.path.splitext(entry.name)
                    if ext == ".json":
                        groups += stem.startswith("tasks-")
                        loose += stem.isdigit()
            assert groups == count // 256 + (count % 256 > 1)
            assert loose == (count % 256 == 1)
        dirs = sum(1 for _ in os.walk(directory.parent))
        print(
            f"{count} tasks, {usage['unique_files'] + dirs} history inodes, "
            f"{usage['allocated_bytes']} allocated file bytes",
            file=sys.stderr,
        )
        if archive:
            path = root / "experiment.tar.zst"
            entries = sum(1 + len(files) for _, _, files in os.walk(directory))
            ms, rss = measure([binary, "jobs", "archive", "42", "--remove", "-o", path], project, env)
            print(f"{count},archive_remove,{ms:.2f},{rss:.1f},", flush=True)
            assert not directory.exists()
            print(f"{entries} submission entries to {path.stat().st_size} bytes", file=sys.stderr)
            ms, rss = measure([binary, "jobs", "restore", path], project, env)
            print(f"{count},restore,{ms:.2f},{rss:.1f},", flush=True)
            (restored,) = json.loads(subprocess.check_output(single, cwd=project, env=env))
            row["submission"]["restored"] = True
            assert restored == row
            for i in range(count):
                assert (directory / f"{i}.work/result").read_text() == f"{i}\n"
                assert (directory / f"slurm-42_{i}.out").read_text() == "done\n"


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--tasks", type=int, nargs="+", default=[1000])
    parser.add_argument("--directory", type=Path, help="parent for temporary projects")
    parser.add_argument(
        "--archive", action="store_true", help="time removal and restore, then check every result and log"
    )
    parser.add_argument(
        "--trace", action="store_true", help="count file syscalls separately with strace"
    )
    args = parser.parse_args()
    trace = shutil.which("strace") if args.trace else None
    if args.trace and not trace:
        parser.error("--trace requires strace")
    print("tasks,command,ms,peak_MiB,file_syscalls")
    for count in args.tasks:
        if not 1 <= count <= 100000:
            parser.error("task count must be between 1 and 100000")
        benchmark(args.binary.resolve(), count, args.directory, trace, args.archive)
