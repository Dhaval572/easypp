"""Run the executables staged by Easypp using the site's ReFrame launcher."""

import atexit
import json
import os
import shlex
from pathlib import Path

import reframe as rfm
import reframe.utility.sanity as sn


suite = json.loads(Path(__file__).with_name("tests.json").read_text(encoding="utf-8"))


def finish_local_job(job):
    # ReFrame can mark a task failed during submission and skip cancellation.
    # Only act on a local job whose session leader is still our child.
    if job.jobid is None or job.state != "RUNNING":
        return
    try:
        os.waitid(os.P_PID, int(job.jobid), os.WEXITED | os.WNOHANG | os.WNOWAIT)
    except ChildProcessError:
        return
    if job.cancel_time is None:
        job.cancel()
    job.wait()


@rfm.simple_test
class EasyppTest(rfm.RunOnlyRegressionTest):
    valid_systems = ["*"]
    valid_prog_environs = ["*"]
    sourcesdir = None
    easypp_test = parameter(list(suite["tests"]))
    easypp_exitcode = variable(int, type(None), value=None, loggable=True)
    time_limit = suite["timeout"]

    @run_after("init")
    def prepare_test(self):
        test = suite["tests"][self.easypp_test]
        self.prerun_cmds = ["cd -- " + shlex.quote(suite["root"]) + " || exit 1"]
        # ReFrame joins the launcher and its arguments into a shell script.
        self.executable = "env"
        self.executable_opts = [
            shlex.quote(arg) for arg in [*test["env"], test["exe"], *suite["args"]]
        ]

    @run_before("run")
    def prepare_job(self):
        scheduler = self.job.scheduler.registered_name
        # A nested sbatch can inherit SLURM_TRES_PER_TASK from the parent
        # allocation. Give sbatch and srun the same CPU count.
        if scheduler in ("slurm", "squeue") and self.num_cpus_per_task is None:
            self.num_cpus_per_task = 1
        if scheduler == "squeue":
            # A job disappearing from squeue tells us nothing about its exit
            # code. Keep the launcher's status separate for each retry.
            stage = shlex.quote(self.stagedir)
            self.postrun_cmds = [
                'rc=$?',
                f'echo "$rc" > {stage}/easypp.exit."$SLURM_JOB_ID"',
                'exit "$rc"',
            ]
        if scheduler != "local":
            return
        if hasattr(os, "waitid") and hasattr(os, "WNOWAIT"):
            atexit.register(finish_local_job, self.job)
        # With a local scheduler there is no sbatch request for this test.
        # Plain srun would inherit every task in the enclosing allocation.
        if self.job.launcher.registered_name == "srun":
            self.job.launcher.options.extend(["--nodes=1", "--ntasks=1"])

    # ReFrame 4.7 omits this field from the report by default.
    @loggable
    @property
    def job_state(self):
        return self.job.state if self.job else None

    @sanity_function
    def passed(self):
        if self.job.scheduler.registered_name == "squeue":
            status = Path(self.stagedir) / f"easypp.exit.{self.job.jobid}"
            if not status.is_file():
                return sn.assert_true(False, msg="squeue job ended without a launcher exit code")
            self.easypp_exitcode = int(status.read_text())
            return sn.assert_eq(self.easypp_exitcode, 0)
        # Slurm can record exit code zero even when it killed the job.
        if self.job.scheduler.registered_name == "slurm":
            return sn.all([
                sn.assert_eq(self.job.state, "COMPLETED"),
                sn.assert_eq(self.job.exitcode, 0),
            ])
        return sn.assert_eq(self.job.exitcode, 0)
