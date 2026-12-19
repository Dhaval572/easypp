"""Verify one frozen array on two Slurm nodes using a fresh shared directory."""

import json
import os
from pathlib import Path
import re
import socket
import subprocess
import sys
import time

binary, base = (Path(arg).resolve() for arg in sys.argv[1:])
rank = int(os.environ["SLURM_PROCID"])
assert rank in (0, 1) and os.environ["SLURM_NTASKS"] == "2"
host = socket.gethostname()
print(host, "device", base.stat().st_dev, "fsid", os.statvfs(base).f_fsid, flush=True)

# Pin the preparation and task to opposite nodes of this allocation. Capture
# the submission locally and run the frozen workers without nested Slurm jobs.
tools = base / "tools"
os.environ["PATH"] = str(tools) + os.pathsep + os.environ["PATH"]
os.environ["SLURM_STEP_ID"] = "batch"
if rank == 0:
    tools.mkdir()
    (tools / "sbatch").write_text(
        '#!/bin/sh\ncase "$*" in *--array=*) echo 102 ;; *) echo 101 ;; esac\n'
    )
    (tools / "srun").write_text(
        '#!/bin/bash\nif [[ $1 == --mpi=list ]]; then echo pmix; exit; fi\n'
        'while [[ $1 == --* ]]; do shift; done\nexec "$@"\n'
    )
    for name in ("sbatch", "srun"):
        (tools / name).chmod(0o700)


def worker(directory, *options, trace=(), check=True):
    args = json.loads((directory / "job.json").read_text())["run_args"]
    return subprocess.run(
        [*trace, directory / "easypp", "--easypp-worker", *options, *args],
        cwd=directory, timeout=90, check=check, text=True, stderr=None if check else subprocess.PIPE,
    )


def prepare(project, count):
    (project / "src/bin").mkdir(parents=True)
    (project / "src/bin/probe.c").write_text("int main(void) { return 0; }\n")
    for i in range(count):
        (project / f"sample{i}").write_text(str(i))
    (project / "dataset.bin").write_bytes(b"x" * (16 * 1024 * 1024))
    subprocess.run(
        [binary, "jobs", "submit", "--release", "--backend", "slurm", "--array", "0-1"],
        cwd=project, check=True, timeout=60,
    )
    job, = (project / ".easypp-experiments").glob("*/job.json")
    worker(job.parent, "--build-only")
    (project / "ready").write_text(host)


def verify(project, expect_tree):
    ready = project / "ready"
    for _ in range(1800):
        if ready.is_file() and ready.stat().st_size:
            break
        time.sleep(0.1)
    assert ready.read_text() != host
    job, = (project / ".easypp-experiments").glob("*/job.json")
    directory = job.parent
    dataset = directory / "source/dataset.bin"
    tree = directory / "tree.sha256"
    assert tree.is_file() == expect_tree
    records = [directory / "verified.json"] + ([tree] if expect_tree else [])
    before = [path.stat().st_ino for path in records]
    trace = project / "reads"
    os.environ["SLURM_ARRAY_TASK_ID"] = "0"
    worker(directory, trace=["strace", "-o", trace, "-e", "trace=read,pread64", "-P", dataset])
    size = sum(map(int, re.findall(r"= (\d+)$", trace.read_text(), re.M)))
    print(host, project.name, "dataset bytes read by worker", size, flush=True)
    assert size == 0 and before == [path.stat().st_ino for path in records]

    # Edit the private test snapshot in place, keeping size and mtime identical.
    meta = dataset.stat()
    dataset.chmod(0o600)
    with dataset.open("r+b") as output:
        output.write(b"y")
    dataset.chmod(0o400)
    os.utime(dataset, ns=(meta.st_atime_ns, meta.st_mtime_ns))
    os.environ["SLURM_ARRAY_TASK_ID"] = "1"
    result = worker(directory, check=False)
    assert result.returncode and "failed SHA-256 verification" in result.stderr, result.stderr
    print(host, project.name, "modified snapshot rejected", flush=True)


# Small arrays use the per-file record alone. Larger trees also get a tree stamp.
for name, count in [("file", 2), ("tree", 72)]:
    if rank == 0:
        prepare(base / name, count)
    else:
        verify(base / name, name == "tree")
