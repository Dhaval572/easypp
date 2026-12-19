"""Run under srun with two identical nodes, one task each and a fresh shared directory."""

import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import time

binary, base = map(Path, sys.argv[1:])
binary = binary.resolve()
project = base / "project"
history = project / ".easypp-experiments"
rank = int(os.environ["SLURM_PROCID"])
host = socket.gethostname()
assert rank in (0, 1) and os.environ["SLURM_NTASKS"] == "2"


def run(*args):
    result = subprocess.run([binary, *args], cwd=project, text=True, capture_output=True, timeout=60)
    if result.returncode:
        raise RuntimeError(f"{args}: {result.stderr}")
    return result.stdout.strip()


def wait(check):
    for _ in range(600):
        value = check()
        if value:
            return value
        time.sleep(0.1)
    raise TimeoutError([p.read_text()[-800:] for p in history.glob("*/main.out")])


def signal(name, value):
    tmp = base / (name + ".tmp")
    tmp.write_text(value)
    tmp.rename(base / name)


def receive(name):
    wait((base / name).is_file)
    return (base / name).read_text()


def status(job):
    row, = json.loads(run("jobs", job, "--json"))
    return row


if rank == 0:
    project.mkdir()
    (project / "src/bin").mkdir(parents=True)
    (project / "src/bin/probe.c").write_text("""
#include <stdio.h>
int main(int argc, char **argv) {
    FILE *f = fopen("result", "wx");
    if (argc != 2 || !f) return 1;
    fputs(argv[1], f);
    return fclose(f);
}
""")
    # Keep the first writer inside discovery until its peer is waiting.
    (project / "easypp").mkdir()
    (project / "easypp/generate.py").write_text("""from pathlib import Path
import time
Path("build/entered").touch(exist_ok=False)
for _ in range(600):
    if Path("build/released").exists():
        break
    time.sleep(0.1)
else:
    raise TimeoutError("peer did not release the generator")
Path("build/entered").unlink()
print("[]")
""")
else:
    assert receive("entered") != host
    assert "busy" in run("jobs", "clean")
    assert "RUNNING" in run("jobs")

# Use local workers inside the allocation so each submission runs on its assigned node.
job = run("jobs", "submit", "--release", "--backend", "local", "--", host)
directory = history / job
if rank == 0:
    wait(lambda: list(history.glob("builds/*/build/entered")))
    signal("entered", host)
else:
    log = directory / "main.out"
    wait(lambda: log.exists() and "Waiting" in log.read_text())
    gate, = history.glob("builds/*/build/entered")
    gate.with_name("released").touch()

wait(lambda: "COMPLETED" in run("jobs", job))
work = status(job)["tasks"][0]["build"]["work"]
print(host, job, work, flush=True)
assert work["compiler_jobs"] == work["executable_links"] == 1 - rank
assert (directory / "main.work/result").read_text() == host
signal(str(rank), job)
peer = receive(str(1 - rank))
source = "source/src/bin/probe.c"
assert (directory / source).samefile(history / peer / source)
assert len(list((history / "builds").iterdir())) == 1

if rank == 1:
    wait(lambda: "busy" not in run("jobs", "clean", "--dry-run"))
    signal("archive", run("jobs", "archive", peer, "--remove"))
    receive("restored")
    assert status(peer)["submission"]["restored"]
else:
    archive = receive("archive")
    assert not directory.exists()
    run("jobs", "clean")
    assert not list((history / "builds").iterdir())
    run("jobs", "restore", archive)
    assert (directory / "main.work/result").read_text() == host
    signal("restored", job)
print(host, "verified", flush=True)
