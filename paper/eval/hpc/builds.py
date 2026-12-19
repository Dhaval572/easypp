"""Blocked, paired comparison of three build workflows on two MPI programs."""

import argparse
import hashlib
import itertools
import json
import os
from pathlib import Path
import platform
import random
import re
import shutil
import subprocess
import sys
import tempfile
import time

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
EDIT = {"stencil": "bin/stencil.cpp", "spectral": "libs/spectral/diffusion.cpp"}
FILES = {"make": "Makefile", "cmake": "CMakeLists.txt", "easypp": None}


def command(args, cwd, env=None):
    run = subprocess.run(args, cwd=cwd, env=env, capture_output=True, text=True, timeout=120)
    if run.returncode:
        raise RuntimeError(f"{args}: {run.stdout}\n{run.stderr}")
    return run.stdout.strip()


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def catalog(examples):
    mpi = examples.resolve() / "hpc/mpi"
    revision = command(["git", "rev-parse", "HEAD"], mpi)
    if revision != (REPO / "catalog.rev").read_text().strip() or command(
        ["git", "status", "--porcelain", "--", "hpc-stencil", "hpc-spectral"], mpi
    ):
        raise ValueError("use a clean example catalog at catalog.rev")
    return mpi, revision


def lines(path):
    return sum(
        bool(line.strip()) and not line.lstrip().startswith("#")
        for line in path.read_text().splitlines()
    )


def sample(tool, name, project, easypp, env):
    if FILES[tool]:
        shutil.copy(HERE / name / FILES[tool], project)
    build = {
        "make": ["make", "-j2"],
        "cmake": ["ninja", "-C", "build", "-j2"],
        "easypp": [easypp, "build", "--release", "--jobs", "2", "--no-provision"],
    }[tool]
    binary = (
        project
        / {"make": name, "cmake": f"build/{name}", "easypp": f"build/release/bin/{name}"}[tool]
    )

    def objects():
        return {
            p: p.stat().st_mtime_ns
            for p in project.rglob("*.o")
            if ".easypp-stamps" not in p.parts and "CompilerIdCXX" not in p.parts
        }

    def check():
        checkpoint = project / "heat.h5"
        checkpoint.unlink(missing_ok=True)
        output = command(["mpirun", "-n", "2", binary], project, env)
        if "on 2 MPI ranks" not in output or "max error" not in output:
            raise ValueError(output)
        if name == "spectral" and not (
            checkpoint.stat().st_size and re.search(r"xxh64 [0-9a-f]+", output)
        ):
            raise ValueError(output)
        return output

    values = {}
    for phase in ("fresh", "unchanged", "edit"):
        if phase == "edit":
            with (project / "src" / EDIT[name]).open("a") as source:
                source.write("\n// Recompile this translation unit.\n")
        start = time.perf_counter_ns()
        if phase == "fresh" and tool == "cmake":
            command(
                ["cmake", "-S", ".", "-B", "build", "-G", "Ninja", "-DCMAKE_BUILD_TYPE=Release"],
                project,
                env,
            )
        command(build, project, env)
        values[phase] = (time.perf_counter_ns() - start) / 1e6
        current = objects()
        if phase == "fresh":
            original = current
            linked = binary.stat().st_mtime_ns
            if len(current) != len(list((project / "src").rglob("*.cpp"))):
                raise ValueError(current)
        elif phase == "unchanged":
            if current != original or binary.stat().st_mtime_ns != linked:
                raise ValueError("unexpected rebuild")
            output = check()
        else:
            changed = [p for p in current if original.get(p) != current[p]]
            if (
                len(changed) != 1
                or Path(EDIT[name]).stem not in changed[0].name
                or binary.stat().st_mtime_ns == linked
                or check() != output
            ):
                raise ValueError(f"unexpected incremental build: {changed}")
    return dict(tool=tool, ms=values, output=output)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--easypp", type=Path, default=REPO / "target/release/easypp")
    parser.add_argument("--examples", type=Path, default=REPO.parent / "easypp-examples")
    parser.add_argument("--cycles", type=int, default=2, help="each cycle uses all six orders")
    args = parser.parse_args()
    mpi, revision = catalog(args.examples)
    binary = args.easypp.resolve()
    meta = dict(
        revision=command(["git", "rev-parse", "HEAD"], REPO),
        catalog=revision,
        easypp_sha256=sha(binary),
        host=platform.platform(),
        cpu=next(
            line.split(": ")[1]
            for line in Path("/proc/cpuinfo").read_text().splitlines()
            if line.startswith("model name")
        ),
        tools={
            t: command([t, "--version"], HERE).splitlines()[0]
            for t in ("clang++", "cmake", "make", "ninja", "mpirun", "pkg-config")
        },
        packages={
            p: command(["pkg-config", "--modversion", p], HERE)
            for p in ("ompi", "fftw3", "hdf5", "libxxhash")
        },
    )
    data = dict(metadata=meta, projects={})
    with tempfile.TemporaryDirectory() as tmp:
        base = Path(tmp)
        env = dict(
            PATH=os.environ["PATH"],
            HOME=tmp,
            XDG_CACHE_HOME=str(base / "cache"),
            CCACHE_DISABLE="1",
            LC_ALL="C",
            CC="clang",
            CXX="clang++",
            OMPI_CXX="clang++",
        )
        meta["wrapper"] = command(["mpicxx", "--showme"], base, env)
        rng = random.Random(20261218)
        for name in EDIT:
            src = mpi / f"hpc-{name}" / "src"
            sizes = {k: lines(HERE / name / f) if f else 0 for k, f in FILES.items()}
            rows = []
            data["projects"][name] = dict(lines=sizes, samples=rows)
            orders = list(itertools.permutations(FILES)) * args.cycles
            rng.shuffle(orders)
            reference = None
            for block, order in enumerate([tuple(FILES)] + orders):
                for tool in order:
                    with tempfile.TemporaryDirectory(dir=base) as work:
                        project = Path(work)
                        shutil.copytree(src, project / "src")
                        row = sample(tool, name, project, binary, env)
                        reference = reference or row["output"]
                        if row["output"] != reference:
                            raise ValueError(row)
                        if block:
                            rows.append(dict(block=block, **row))
                        print(name, block, tool, row["ms"], file=sys.stderr, flush=True)
    print(json.dumps(data, indent=2))


if __name__ == "__main__":
    main()
