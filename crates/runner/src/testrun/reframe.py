"""Run the executables staged by Easypp using the site's ReFrame launcher."""

import json
import shlex
from pathlib import Path

import reframe as rfm
import reframe.utility.sanity as sn


suite = json.loads(Path(__file__).with_name("tests.json").read_text(encoding="utf-8"))


@rfm.simple_test
class EasyppTest(rfm.RunOnlyRegressionTest):
    valid_systems = ["*"]
    valid_prog_environs = ["*"]
    sourcesdir = None
    easypp_test = parameter(list(suite["tests"]))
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

    @sanity_function
    def passed(self):
        return sn.assert_eq(self.job.exitcode, 0)
