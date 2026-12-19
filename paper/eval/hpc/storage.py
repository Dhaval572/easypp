"""Measure submission-time retention without contacting a Slurm controller."""

import argparse
import hashlib
import json
from pathlib import Path
import shutil
import stat
import tempfile

from builds import HERE, REPO, catalog, command, sha

# No Slurm commands from the host are on the PATH used by either workflow.
RECORDER = """#!/usr/bin/env python3
import json, os, sys
with open(os.environ["CALLS"], "a+") as log:
    log.seek(0)
    job = 100 + len(log.readlines())
    print(json.dumps(sys.argv[1:]), file=log)
print(f"{job};bench")
"""


def usage(root):
    sizes = {}
    paths = 0
    for p in root.rglob("*"):
        s = p.lstat()
        if stat.S_ISREG(s.st_mode):
            sizes[s.st_dev, s.st_ino] = s.st_size
            paths += 1
    return dict(unique_bytes=sum(sizes.values()), files=len(sizes), paths=paths)


def experiment(base, src, binary, policy, mib):
    project = base / "project"
    history = project / ".easypp-experiments" if policy == "easypp" else base / "runs"
    shutil.copytree(src, project / "src")
    if mib:
        (project / "dataset.bin").write_bytes(hashlib.shake_256(b"HPC").digest(mib * 2**20))
    shutil.copy(HERE / ("easypp.conf" if policy == "easypp" else "spectral/CMakeLists.txt"), project)
    tools = base / "tools"
    tools.mkdir()
    for tool in ("python3", "ln", "mkdir", "cp", "rsync"):
        (tools / tool).symlink_to(shutil.which(tool))
    sbatch = tools / "sbatch"
    sbatch.write_text(RECORDER)
    sbatch.chmod(0o700)
    history.mkdir()
    calls = base / "calls"
    env = dict(PATH=str(tools), HOME=str(base), CALLS=str(calls), CXX="clang++")
    source = Path("src/bin/spectral.cpp")
    code = (project / source).read_bytes()
    samples = []
    pending = []
    previous = ""
    for i in range(8):
        (project / source).write_bytes(code + f"\n// revision {i}\n".encode())
        if policy == "easypp":
            job = command(
                [
                    binary,
                    "jobs", "submit",
                    "--backend",
                    "slurm",
                    "--release",
                    "--array",
                    "0-7%2",
                    "--",
                    "103",
                    "257",
                    "heat.h5",
                ],
                project,
                env,
            )
            (run,) = [
                p
                for p in history.glob("slurm-*")
                if json.loads((p / "job.json").read_text())["id"] == job
            ]
        else:
            run = history / str(i)
            command(["/bin/bash", HERE / "submit.sh", policy, run, previous], project, env)
            previous = run
        requests = [json.loads(row) for row in calls.read_text().splitlines()]
        build, array = requests[2 * i :]
        common = {"--nodes=1", "--cpus-per-task=2", "--time=00:05:00", "--parsable"}
        if not (
            common | {"--ntasks=1"} <= set(build)
            and common
            | {
                "--ntasks=2",
                "--array=0-7%2",
                "--kill-on-invalid-dep=yes",
                f"--dependency=afterok:{100+2*i}",
            }
            <= set(array)
        ):
            raise ValueError(requests)
        expected = {
            p.relative_to(project): sha(p)
            for p in project.rglob("*")
            if history not in p.parents and p.is_file()
        }
        pending.append((run / "source", expected))
        samples.append(dict(submissions=i + 1, requests=len(requests), **usage(history)))

    (project / source).write_bytes(code + b"\n// edited while queued\n")
    for record, (root, expected) in zip(samples, pending):
        record["retained"] = all(sha(root / p) == digest for p, digest in expected.items())
        if record["retained"] != (policy != "live"):
            raise ValueError(record)
    return dict(policy=policy, dataset_mib=mib, samples=samples)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--easypp", type=Path, default=REPO / "target/release/easypp")
    parser.add_argument("--examples", type=Path, default=REPO.parent / "easypp-examples")
    args = parser.parse_args()
    mpi, revision = catalog(args.examples)
    src = mpi / "hpc-spectral/src"
    binary = args.easypp.resolve()
    data = dict(
        catalog=revision,
        easypp_sha256=sha(binary),
        rsync=command(["rsync", "--version"], HERE).splitlines()[0],
        series=[],
    )
    for mib in (0, 16):
        for policy in ("live", "copy", "link", "easypp"):
            with tempfile.TemporaryDirectory() as tmp:
                data["series"].append(experiment(Path(tmp), src, binary, policy, mib))
    print(json.dumps(data, indent=2))


if __name__ == "__main__":
    main()
