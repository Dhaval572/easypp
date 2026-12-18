"""Measure EasyBuild provisioning and reuse with real Lmod modules on Linux."""

import argparse
import itertools
import json
import os
from dataclasses import dataclass
from pathlib import Path
import random
import re
import shutil
import sys
import tempfile
import time
import tomllib

from builds import HERE, REPO, command, sha


@dataclass(frozen=True)
class Case:
    name: str
    archive: str
    checksum: str
    files: tuple[str, ...]
    expected: str

    @property
    def fixture(self):
        return HERE / self.name


PHILOX = Case(
    "philox",
    "7f2371b.tar.gz",
    "c96b9240953197387977244858d624c81bef15d74c5badd77a07c8d29cb30a8e",
    ("include/Random123/philox.h",),
    "51381/65536",
)
ZLIB = Case(
    "roundtrip",
    "zlib-1.3.2.tar.gz",
    "bb329a0a2cd0274d05519d61c667c062e06990d72e125ee2dfa8de64f0119d16",
    ("include/zlib.h", "lib/libz.so.1.3.2"),
    "1.3.2 1.3.2 65536",
)
GUESS_SHA = "ec2577614252326f889df1de97b9a457c03a9a94811048563c211a44496d8ba3"
SHELL = """
set -e
if [[ $1 == install ]]; then eb --robot "$2"; fi
module load "$3"
exec make -j2
"""


def environment(base, args):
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
    shutil.copyfile(args.archive, sources / args.case.archive)
    if args.case == ZLIB:
        target = sources / "generic/eb_v5.4.2/ConfigureMake/config.guess"
        target.parent.mkdir(parents=True)
        shutil.copyfile(args.config_guess, target)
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


def installed(prefix, args):
    root = prefix / "software" / args.module
    paths = [root / f for f in args.case.files]
    paths.append(prefix / "modules/all" / (args.module + ".lua"))
    return [(s.st_ino, s.st_ctime_ns) for s in map(Path.stat, paths)]


def validate_zlib(program, project, env, args, binary, tool, phase):
    root = Path(env["EASYBUILD_PREFIX"]) / "software" / args.module
    (depfile,) = project.rglob("*.d")
    if str(root / "include/zlib.h") not in depfile.read_text():
        raise ValueError("the application used a different zlib header")
    plain = command([program], project, env)
    stamp = program.stat().st_mtime_ns
    if tool == "shell":
        cmd = ["bash", "-c", 'module load "$1" && exec "$2"', "launch", args.module, program]
    else:
        cmd = [binary, "run", "--release", "--jobs", "2", "--no-provision"]
    output = command(cmd, project, env).splitlines()[-1]
    if program.stat().st_mtime_ns != stamp or output != args.case.expected:
        raise ValueError(f"unexpected relink or runtime result: {output}")
    result = dict(output=output, direct=plain)
    if phase == "install":
        (log,) = (root / "easybuild").glob("*.log")
        text = log.read_text()
        match = re.search(r"Build stats: .*?'build_time': ([0-9.]+)", text)
        if not match or "Failed to download" in text:
            raise ValueError("check the installation log for missing timing or downloads")
        result["eb_build_s"] = float(match[1])
    return result


def sample(tool, phase, env, args):
    case = args.case
    binary = args.baseline if tool == "baseline" else args.easypp
    with tempfile.TemporaryDirectory() as work:
        project = Path(work)
        shutil.copytree(case.fixture / "src", project / "src")
        if tool == "shell":
            shutil.copy(case.fixture / "Makefile", project)
            cmd = [
                "bash",
                "--noprofile",
                "--norc",
                "-c",
                SHELL,
                "baseline",
                phase,
                args.recipe,
                args.module,
            ]
            program = project / case.name
        else:
            if tool != "discover":
                shutil.copy(case.fixture / "hpc.conf", project)
            cmd = [binary, "build", "--release", "--jobs", "2"]
            if phase == "reuse":
                cmd.append("--no-provision")
            program = project / "build/release/bin" / case.name

        clean = dict(env, XDG_CACHE_HOME=str(project / ".cache"))

        def timed_build():
            start = time.perf_counter_ns()
            command(cmd, project, clean)
            return (time.perf_counter_ns() - start) / 1e6

        row = dict(phase=phase, tool=tool, ms=timed_build())
        if args.baseline and phase == "reuse":
            stamp = program.stat().st_mtime_ns
            row["unchanged_ms"] = timed_build()
            if program.stat().st_mtime_ns != stamp:
                raise ValueError("unexpected relink on unchanged project")
        if tool == "discover":
            lock = project / "easypp.lock"
            if lock.exists():
                config = tomllib.loads(lock.read_text())["environment"]["hpc"]
            else:
                config = tomllib.loads((project / "hpc.conf").read_text())["lmod"]
            if config["modules"] != [args.module]:
                raise ValueError(config)
        if case == ZLIB:
            row.update(validate_zlib(program, project, clean, args, binary, tool, phase))
        else:
            row["output"] = command([program], project, clean)
            if row["output"] != case.expected:
                raise ValueError(row)
        return row


def block(number, install_order, reuse_order, args):
    with tempfile.TemporaryDirectory() as tmp:
        base = Path(tmp)
        env = {tool: environment(base / tool, args) for tool in install_order}
        rows = []
        stamps = {}
        for phase, order in (("install", install_order), ("reuse", reuse_order)):
            for tool in order:
                owner = "pinned" if tool == "discover" else tool
                row = sample(tool, phase, env[owner], args)
                prefix = Path(env[owner]["EASYBUILD_PREFIX"])
                if phase == "install":
                    stamps[owner] = installed(prefix, args)
                elif installed(prefix, args) != stamps[owner]:
                    raise ValueError("the installation changed during reuse")
                rows.append(dict(block=number, **row))
                print(number, phase, tool, row["ms"], file=sys.stderr, flush=True)
        return rows


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--archive", required=True, type=Path)
    parser.add_argument("--easypp", type=Path, default=REPO / "target/release/easypp")
    parser.add_argument("--baseline", type=Path, help="compare two pinned easypp binaries")
    parser.add_argument("--smoke", action="store_true", help="run only the unmeasured block")
    parser.add_argument("--case", choices=["philox", "roundtrip"], default="philox")
    parser.add_argument("--config-guess", type=Path, help="GNU config.guess for the zlib recipe")
    args = parser.parse_args()
    args.case = ZLIB if args.case == "roundtrip" else PHILOX
    config = tomllib.loads((args.case.fixture / "hpc.conf").read_text())
    (args.module,) = config["lmod"]["modules"]
    (args.recipe,) = config["easybuild"]["recipes"]
    if args.case == ZLIB and (not args.config_guess or sha(args.config_guess) != GUESS_SHA):
        parser.error("provide the config.guess pinned by EasyBuild 5.4.2")
    args.easypp = args.easypp.resolve()
    if args.baseline:
        args.baseline = args.baseline.resolve()
    if sha(args.archive) != args.case.checksum:
        parser.error(f"archive does not match {args.recipe}")
    if not os.getenv("LMOD_CMD") or os.getenv("LOADEDMODULES"):
        parser.error("initialize Lmod in Bash with no modules loaded")
    with tempfile.TemporaryDirectory() as tmp:
        cwd = Path(tmp)
        env = environment(cwd, args)
        command(["bash", "-c", "type module"], cwd, env)
        meta = dict(
            revision=command(["git", "rev-parse", "HEAD"], REPO),
            easypp_sha256=sha(args.easypp),
            archive_sha256=args.case.checksum,
            lmod=env["LMOD_VERSION"],
            easybuild=command(["eb", "--version"], cwd, env).split(" on host")[0],
            compiler=command(["clang++", "--version"], cwd, env).splitlines()[0],
            make=command(["make", "--version"], cwd, env).splitlines()[0],
        )
        if args.case == ZLIB:
            meta["gcc"] = command(["gcc", "--version"], cwd, env).splitlines()[0]
            meta["config_guess_sha256"] = GUESS_SHA
    if args.baseline:
        meta["baseline_sha256"] = sha(args.baseline)
        pair = reuse = ("baseline", "pinned")
    else:
        pair = ("shell", "pinned")
        reuse = (*pair, "discover") if args.case == PHILOX else pair
    block(0, pair, reuse, args)
    if args.smoke:
        return
    rng = random.Random(20261218)
    installs = list(itertools.permutations(pair)) * 6
    reuses = list(itertools.permutations(reuse))
    reuses *= len(installs) // len(reuses)
    rng.shuffle(installs)
    rng.shuffle(reuses)
    rows = []
    for i, (first, again) in enumerate(zip(installs, reuses), start=1):
        rows.extend(block(i, first, again, args))
    print(json.dumps(dict(metadata=meta, samples=rows), indent=2))


if __name__ == "__main__":
    main()
