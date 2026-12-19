"""Measure serial local array completion using two Linux easypp releases."""

import argparse
import fcntl
import json
import os
from pathlib import Path
import platform
import tempfile
import time

from builds import command, sha

TASKS = 12
SOURCE = """#include <stdlib.h>
#include <stdio.h>
int main(void) { puts(getenv("SLURM_ARRAY_TASK_ID")); }
"""


def sample(exe, home, block):
    project = home / "project"
    env = dict(PATH=os.environ["PATH"], HOME=str(home), LC_ALL="C", CC="clang", CCACHE_DISABLE="1")
    args = [exe, "jobs", "submit", "--backend", "local", "--release", "--array", f"0-{TASKS-1}%1"]
    start = time.perf_counter_ns()
    job = command(args, project, env)
    submitted = time.perf_counter_ns()
    history = project / ".easypp-experiments" / job
    # The supervisor holds the exclusive lock from submission through record packing.
    with (history / "worker.log").open() as log:
        fcntl.flock(log, fcntl.LOCK_SH)
    done = time.perf_counter_ns()

    tasks = json.loads(command([exe, "jobs", job, "--json"], project, env))[0]["tasks"]
    if len(tasks) != TASKS:
        raise ValueError("incomplete array")
    for i, task in enumerate(tasks):
        execution = task["execution"]
        if execution["state"] != "COMPLETED" or execution["usage"]["max_rss_kib"] <= 0:
            raise ValueError(f"failed task or missing resource usage for {i}")
        if (history / f"{i}.out").read_text().splitlines()[-1] != str(i):
            raise ValueError(f"wrong output for {i}")
        work = task["build"]["work"]
        if block and (not work or any(work.values())):
            raise ValueError(f"unexpected build work in block {block}: {work}")
    return dict(block=block, submit_ms=(submitted - start) / 1e6, total_ms=(done - start) / 1e6)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    args = parser.parse_args()
    tools = {name: path.resolve() for name, path in vars(args).items()}
    rows = []
    with tempfile.TemporaryDirectory() as tmp:
        base = Path(tmp)
        for name in tools:
            src = base / name / "project/src/bin/index.c"
            src.parent.mkdir(parents=True)
            src.write_text(SOURCE)
        for block in range(13):
            for name in (tools if block % 2 == 0 else reversed(tools)):
                row = sample(tools[name], base / name, block)
                if block:
                    rows.append(dict(tool=name, **row))
        meta = dict(
            kernel=platform.release(),
            compiler=command(["clang", "--version"], base).splitlines()[0],
            tasks=TASKS,
            sha256={k: sha(v) for k, v in tools.items()},
        )
    print(json.dumps(dict(metadata=meta, samples=rows), indent=2))


if __name__ == "__main__":
    main()
