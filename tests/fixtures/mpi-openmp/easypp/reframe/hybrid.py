"""Check the staged hybrid program with two MPI ranks and two threads each."""

import os
import shlex
from pathlib import Path

import reframe as rfm
import reframe.utility.sanity as sn


@rfm.simple_test
class Hybrid(rfm.RunOnlyRegressionTest):
    sourcesdir = None
    valid_systems = ["*"]
    valid_prog_environs = ["*"]
    num_tasks = 2
    num_tasks_per_node = 1
    num_cpus_per_task = 2
    env_vars = {"OMP_NUM_THREADS": "2"}
    executable = shlex.quote(str(Path(os.environ["EASYPP_BIN_DIR"]) / "hybrid"))

    @sanity_function
    def check_parallelism(self):
        return sn.all([
            sn.assert_eq(self.job.exitcode, 0),
            sn.assert_found(r"^2 MPI ranks, 4 OpenMP threads total$", self.stdout),
        ])
