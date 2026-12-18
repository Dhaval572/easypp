"""Measure EasyBuild provisioning and reuse with real Lmod modules on Linux."""

import argparse
import itertools
import json
import os
from pathlib import Path
import random
import shutil
import sys
import tempfile
import time
import tomllib

from builds import HERE, REPO, command, sha

FIXTURE = HERE / "philox"
MODULE = "random123/20250226"
ARCHIVE = "7f2371b.tar.gz"
CHECKSUM = "c96b9240953197387977244858d624c81bef15d74c5badd77a07c8d29cb30a8e"
SHELL = """
set -e
if [[ $1 == install ]]; then eb --robot random123-20250226.eb; fi
module load random123/20250226
exec make -j2
"""


def environment(base, archive):
    # Import the initialized Lmod shell functions, not the user's module tree.
    env = {
        key: value
        for key, value in os.environ.items()
        if key in ("PATH", "MODULESHOME", "LUA_PATH", "LUA_CPATH")
        or key.startswith(("LMOD_", "BASH_FUNC_"))
    }
    prefix = base / "prefix"
    modules = prefix / "modules/all"
    modules.mkdir(parents=True)
    sources = base / "sources"
    sources.mkdir()
    shutil.copyfile(archive, sources / ARCHIVE)
    return dict(
        env,
        HOME=str(base),
        LC_ALL="C",
        CC="clang",
        CXX="clang++",
        CCACHE_DISABLE="1",
        MODULEPATH=str(modules),
        EASYBUILD_SOURCEPATH=str(sources),
        EASYBUILD_PREFIX=str(prefix),
        EASYBUILD_MODULES_TOOL="Lmod",
        EASYBUILD_MODULE_SYNTAX="Lua",
        EASYBUILD_MAX_PARALLEL="2",
    )


def installed(prefix):
    header = prefix / "software" / MODULE / "include/Random123/philox.h"
    module = prefix / "modules/all" / (MODULE + ".lua")
    return [(s.st_ino, s.st_ctime_ns) for s in (header.stat(), module.stat())]


def sample(tool, phase, env, binary):
    with tempfile.TemporaryDirectory() as work:
        project = Path(work)
        shutil.copytree(FIXTURE / "src", project / "src")
        if tool == "shell":
            shutil.copy(FIXTURE / "Makefile", project)
            cmd = ["bash", "--noprofile", "--norc", "-c", SHELL, "baseline", phase]
            program = project / "philox"
        else:
            if tool == "pinned":
                shutil.copy(FIXTURE / "hpc.conf", project)
            cmd = [binary, "build", "--release", "--jobs", "2"]
            if phase == "reuse":
                cmd.append("--no-provision")
            program = project / "build/release/bin/philox"

        clean = dict(env, XDG_CACHE_HOME=str(project / ".cache"))
        start = time.perf_counter_ns()
        command(cmd, project, clean)
        ms = (time.perf_counter_ns() - start) / 1e6
        if tool == "discover":
            config = tomllib.loads((project / "hpc.conf").read_text())
            if config["lmod"]["modules"] != [MODULE]:
                raise ValueError(config)
        output = command([program], project, clean)
        if output != "51381/65536":
            raise ValueError(output)
        return dict(phase=phase, tool=tool, ms=ms, output=output)


def block(number, install_order, reuse_order, args):
    with tempfile.TemporaryDirectory() as tmp:
        base = Path(tmp)
        env = {tool: environment(base / tool, args.archive) for tool in install_order}
        rows = []
        stamps = {}
        for phase, order in (("install", install_order), ("reuse", reuse_order)):
            for tool in order:
                owner = "pinned" if tool == "discover" else tool
                row = sample(tool, phase, env[owner], args.easypp)
                prefix = Path(env[owner]["EASYBUILD_PREFIX"])
                if phase == "install":
                    stamps[owner] = installed(prefix)
                elif installed(prefix) != stamps[owner]:
                    raise ValueError("the module or header changed during reuse")
                rows.append(dict(block=number, **row))
                print(number, phase, tool, row["ms"], file=sys.stderr, flush=True)
        return rows


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--archive", required=True, type=Path)
    parser.add_argument("--easypp", type=Path, default=REPO / "target/release/easypp")
    parser.add_argument("--smoke", action="store_true", help="run only the unmeasured block")
    args = parser.parse_args()
    args.easypp = args.easypp.resolve()
    if sha(args.archive) != CHECKSUM:
        parser.error("archive does not match random123-20250226.eb")
    if not os.getenv("LMOD_CMD") or os.getenv("LOADEDMODULES"):
        parser.error("initialize Lmod in Bash with no modules loaded")
    with tempfile.TemporaryDirectory() as tmp:
        cwd = Path(tmp)
        env = environment(cwd, args.archive)
        command(["bash", "-c", "type module"], cwd, env)
        meta = dict(
            revision=command(["git", "rev-parse", "HEAD"], REPO),
            easypp_sha256=sha(args.easypp),
            archive_sha256=CHECKSUM,
            lmod=env["LMOD_VERSION"],
            easybuild=command(["eb", "--version"], cwd, env).split(" on host")[0],
            compiler=command(["clang++", "--version"], cwd, env).splitlines()[0],
            make=command(["make", "--version"], cwd, env).splitlines()[0],
        )
    pair = ("shell", "pinned")
    triple = (*pair, "discover")
    block(0, pair, triple, args)
    if args.smoke:
        return
    rng = random.Random(20261218)
    installs = list(itertools.permutations(pair)) * 6
    reuses = list(itertools.permutations(triple)) * 2
    rng.shuffle(installs)
    rng.shuffle(reuses)
    rows = []
    for i, (first, again) in enumerate(zip(installs, reuses), start=1):
        rows.extend(block(i, first, again, args))
    print(json.dumps(dict(metadata=meta, samples=rows), indent=2))


if __name__ == "__main__":
    main()
