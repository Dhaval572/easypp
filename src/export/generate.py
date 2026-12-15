
# Appended to the embedded project generator adapter by export-cmake.
import subprocess


def normalized_plan(plan):
    if isinstance(plan, list):
        plan = {"jobs": plan}
    jobs = []
    for source in plan["jobs"]:
        job = dict(source)
        job["component"] = Path(job["component"]).as_posix()
        # CMake export only contains the user-space components.
        if job["component"].startswith(("src/firmware/", "src/kernel-module/")):
            continue
        for key in ("inputs", "generated_inputs", "outputs"):
            job[key] = [Path(path).as_posix() for path in job.get(key, [])]
        jobs.append(job)
    return (
        sorted(jobs, key=lambda job: job["name"]),
        sorted(Path(path).as_posix() for path in plan.get("plan_inputs", [])),
    )


def check(script, snapshot):
    output = subprocess.check_output([sys.executable, "-B", __file__, "hook", "-", script, "plan"])
    exported = json.loads(Path(snapshot).read_text(encoding="utf-8"))
    if normalized_plan(json.loads(output)) != normalized_plan(exported):
        raise ValueError("the generator plan changed. Run easypp export-cmake --force again.")


def generate(script, name, snapshot, build_directory, relative_directory, easypp, *relative_outputs):
    directory = Path(build_directory).resolve() / relative_directory
    if directory.resolve() != directory:
        raise ValueError(f"generator output directory is a symbolic link: {directory}")
    outputs = [directory / path for path in relative_outputs]
    for path in outputs:
        if path.parent.resolve() != path.parent:
            raise ValueError(f"generator output parent is a symbolic link: {path.parent}")
        path.parent.mkdir(parents=True, exist_ok=True)
        try:
            path.unlink()
        except FileNotFoundError:
            pass

    try:
        subprocess.run(
            [sys.executable, "-B", __file__, "hook", snapshot, script,
             "generate", name, str(directory), easypp],
            check=True,
        )
        for path in outputs:
            if not path.is_file() or path.resolve() != path:
                raise ValueError(f"did not create declared output {path}")
    except (OSError, ValueError, subprocess.CalledProcessError):
        for path in outputs:
            if path.parent.resolve() == path.parent and (path.is_file() or path.is_symlink()):
                path.unlink()
        raise


if __name__ == "__main__":
    action, script, *args = sys.argv[1:]
    try:
        if action == "check":
            check(script, *args)
        else:
            generate(script, *args)
    except (KeyError, OSError, TypeError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f"{script} {action} {args[0]}: {error}")
