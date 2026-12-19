"""Run with strace and two Slurm nodes, one task each, in a fresh shared directory."""

import os
from pathlib import Path
import signal
import socket
import subprocess
import sys
import time

binary, base = (Path(arg).resolve() for arg in sys.argv[1:])
rank = int(os.environ["SLURM_PROCID"])
assert rank in (0, 1) and os.environ["SLURM_NTASKS"] == "2"
os.environ.pop("DESTDIR", None)
host = socket.gethostname()
project = base / f"project{rank}"
source = project / "src/libs" / f"lib{rank}"
source.mkdir(parents=True)
for i in range(2):
    (source / f"{i}.hpp").write_text(f"inline int value{rank}_{i}() {{ return {i}; }}\n")
print(host, "device", base.stat().st_dev, "fsid", os.statvfs(base).f_fsid)


def wait(path):
    for _ in range(600):
        if path.is_file():
            return
        time.sleep(0.05)
    raise TimeoutError(path)


def install(prefix, checkout, *, inject=None, staged=False):
    env = os.environ.copy()
    if staged:
        env["DESTDIR"] = str(prefix.parent)
    cmd = [binary, "install", "--release", "--prefix", "/usr" if staged else prefix]
    if inject:
        cmd = ["strace", "-o", checkout / "trace", "-e", "trace=renameat2",
               "-e", f"inject=renameat2:{inject}", *cmd]
    result = subprocess.run(cmd, cwd=checkout, env=env, text=True, capture_output=True, timeout=60)
    expected = -signal.SIGKILL if inject and "SIGKILL" in inject else 0
    assert result.returncode == expected, (result.returncode, result.stdout, result.stderr)
    return result.stdout + result.stderr


def check_clean(prefix):
    assert not (prefix / ".easypp-install.lock").exists()
    assert not (prefix / ".easypp-install-transaction").exists()
    assert not list(prefix.rglob(".easypp-install-*.new"))
    assert not list(prefix.rglob(".easypp-install-*.backup"))


# Different project locks must still serialize writers to one prefix.
shared = base / "shared"
if rank == 0:
    install(shared, project, inject="delay_enter=5s:when=1")
else:
    wait(shared / ".easypp-install-transaction/ready")
    assert "Waiting" in install(shared, project)
(project / "done").touch()
wait(base / f"project{1 - rank}/done")
for i in range(2):
    assert len(list((shared / f"include/lib{i}").glob("*.hpp"))) == 2
check_clean(shared)
print(host, "concurrent installs passed")

# Stop the first installer after one publication. The peer must undo it
# before a retry without --override can succeed.
checkout = base / "project0"
for staged, prefix in [(False, base / "managed"), (True, base / "stage/usr")]:
    headers = prefix / "include/lib0"
    interrupted = base / f"{prefix.name}-interrupted"
    if rank == 0:
        install(prefix, checkout, inject="signal=SIGKILL:when=2", staged=staged)
        assert (prefix / ".easypp-install-transaction/ready").is_file()
        assert len(list(headers.glob("*.hpp"))) == 1
        interrupted.touch()
    else:
        wait(interrupted)
        if not staged:
            subprocess.run([binary, "uninstall", "--prefix", prefix],
                           cwd=checkout, check=True, timeout=60)
            assert not list(headers.iterdir())
            check_clean(prefix)
        install(prefix, checkout, staged=staged)
        assert len(list(headers.glob("*.hpp"))) == 2
        check_clean(prefix)
        print(host, prefix.name, "recovery passed")
    # Both cases use the same checkout.
    done = base / f"{prefix.name}-done"
    if rank == 1:
        done.touch()
    else:
        wait(done)
