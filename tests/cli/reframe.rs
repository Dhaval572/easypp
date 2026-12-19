use super::support::*;

fn command(p: &Project) -> Command {
    let mut cmd = Command::new(easypp());
    cmd.current_dir(&p.dir)
        .env("HOME", &p.dir)
        .env("RFM_SYSTEM", "generic")
        .env_remove("RFM_CONFIG_FILES")
        .env_remove("RFM_CONFIG_FILE")
        .env_remove("RFM_CONFIG_PATH")
        .env_remove("EASYPP_ENVIRONMENT")
        .env_remove("LMOD_CMD")
        .env_remove("SLURM_JOB_ID")
        .args(["test", "--release"]);
    cmd
}

#[test]
fn reframe_cancels_the_active_job_when_only_easypp_receives_term() {
    if have("reframe") {
        let p = Project::temporary("interrupt-reframe");
        let mut cmd = command(&p);
        cmd.args(["--backend", "reframe"]);
        super::test_runner::interrupt_test(&p, cmd, 0);
    }
}

#[test]
fn reframe_interrupted_before_discovery_reports_unstarted_tests() {
    let p = Project::temporary("interrupt-reframe-discovery");
    p.write("src/tests/check.c", "int main(void) { return 0; }\n")
        .write(
            "reframe",
            "#!/bin/sh\ntrap ': > cancelled; exit 1' INT\n: > ready\nsleep 5\n",
        );
    let mut cmd = with_wrapper(&p, "reframe");
    cmd.args(["--backend", "reframe"]);
    let (results, out) = super::test_runner::interrupt_after_ready(&p, cmd);
    assert!(p.exists("cancelled"), "{}", text(&out));
    assert_eq!(results["not_run"], 1);
    assert!(results["tests"].as_array().unwrap().is_empty());
    assert!(
        text(&out).contains("0 failed; 0 interrupted; 1 not run"),
        "{}",
        text(&out)
    );
}

#[test]
fn info_and_test_list_share_the_selected_environment_and_checks() {
    let p = Project::temporary("reframe-info");
    let file = "easypp/reframe/nested/accuracy.py";
    p.write("src/tests/check.c", "int main(void) {}")
        .write(
            "easypp.conf",
            "[environment.hpc]\ntest_runner = 'reframe'\n",
        )
        .write(file, "raise RuntimeError('check was imported')")
        .write("easypp/reframe/.hidden.py", "");
    for (environment, runner) in [("local", "native"), ("hpc", "reframe")] {
        let info = p.ok(&["info", "--no-cache", "--environment", environment]);
        let list = p.ok(&["test", "--list", "--environment", environment]);
        assert!(
            info.contains(&format!("environment: {environment}")),
            "{info}"
        );
        assert!(info.contains(&format!("test runner: {runner}")), "{info}");
        for output in [info, list] {
            assert!(
                output.contains("check") && !output.contains(".hidden.py"),
                "{output}"
            );
            assert_eq!(output.contains(file), runner == "reframe", "{output}");
        }
    }
    assert!(!p.exists("build"));
}

#[test]
fn reframe_is_opt_in_and_never_silently_falls_back() {
    let p = Project::temporary("reframe-config");
    p.write("src/tests/check.c", "int main(void) { return 0; }\n")
        .write(
            "easypp.conf",
            "[environment.hpc]\ntest_runner = 'reframe'\n",
        );
    for args in [&[][..], &["--environment", "hpc", "--backend", "native"]] {
        let out = command(&p).args(args).output().unwrap();
        assert!(out.status.success(), "{}", text(&out));
        assert!(text(&out).contains("1 passed"));
    }
    for args in [&["--backend", "reframe"][..], &["--environment", "hpc"]] {
        let out = command(&p).env("PATH", &p.dir).args(args).output().unwrap();
        assert!(!out.status.success());
        assert!(
            text(&out).contains("reframe is missing from PATH"),
            "{}",
            text(&out)
        );
    }
    p.write("easypp.conf", "[environment.hpc]\ntest_runner = 'typo'\n");
    assert!(p.fails(&["test"]).contains("typo"));
}

fn reframe_fixture(p: &Project) -> serde_json::Value {
    p.write("src/tests/check.c", "int main(void) { return 0; }\n")
        .write(
            "reframe",
            r#"#!/bin/sh
touch invoked
while [ "$1" != --report-file ]; do shift || exit 1; done
cp fixture.json "$2"
"#,
        );
    serde_json::json!({"runs":[{"num_cases":1,"testcases":[{
        "unique_name":"check","easypp_test":"check","system":"site",
        "partition":"cpu","environ":"builtin","result":"pass","job_exitcode":0
    }]}]})
}

#[test]
fn malformed_reframe_runs_cannot_hide_missing_or_failed_cases() {
    let p = Project::temporary("reframe-malformed");
    let mut report = reframe_fixture(&p);
    report["runs"][0]["num_cases"] = 2.into();
    for (name, outcome) in [("incomplete", "passed"), ("duplicate", "failed")] {
        if name == "duplicate" {
            let cases = report["runs"][0]["testcases"].as_array_mut().unwrap();
            cases.push(cases[0].clone());
            cases[0]["result"] = "fail".into();
            cases[0]["job_exitcode"] = 9.into();
        }
        p.write("fixture.json", &report.to_string());
        let out = with_wrapper(&p, "reframe")
            .args(["--backend", "reframe", "--results", name])
            .output()
            .unwrap();
        assert!(!out.status.success(), "{}", text(&out));
        let result = read_json(p.dir.join(name));
        assert_eq!(result["status"], "error", "{result}");
        assert_eq!(result["tests"][0]["outcome"], outcome);
        assert_eq!(result["tests"][0]["reframe"]["attempts"], 1);
    }
}

#[test]
fn frozen_reframe_checks_runner_site_and_environment_before_execution() {
    let p = Project::temporary("reframe-frozen");
    let report = reframe_fixture(&p);
    p.write("fixture.json", &report.to_string())
        .write("base/settings.json", "{}")
        .write("site.py", "site_configuration = {}\n");
    let cmd = || {
        let mut cmd = with_wrapper(&p, "reframe");
        cmd.env("RFM_CONFIG_PATH", p.dir.join("base"))
            .env("RFM_CONFIG_FILES", "site.py")
            .env("RFM_SYSTEM", "site:cpu")
            .env("OMP_NUM_THREADS", "1")
            .args(["--backend", "reframe"]);
        cmd
    };
    let first = cmd().arg("--report").output().unwrap();
    assert!(first.status.success(), "{}", text(&first));
    let frozen = ["--frozen", "build/release/test-build-report.json"];
    let repeat = cmd().args(frozen).output().unwrap();
    assert!(repeat.status.success(), "{}", text(&repeat));
    p.remove("invoked");
    let reject = |cmd: &mut Command, field: &str| {
        let out = cmd.args(frozen).output().unwrap();
        assert!(!out.status.success(), "{}", text(&out));
        assert!(text(&out).contains(field), "{}", text(&out));
        assert!(!p.exists("invoked"));
    };
    reject(cmd().env("RFM_SYSTEM", "site:gpu"), "RFM_SYSTEM");
    reject(cmd().env("OMP_NUM_THREADS", "4"), "OMP_NUM_THREADS");
    for (path, field) in [
        ("site.py", "config"),
        ("base/settings.json", "config"),
        ("reframe", "runner"),
    ] {
        let original = fs::read_to_string(p.dir.join(path)).unwrap();
        p.write(path, &format!("{original}\n"));
        reject(&mut cmd(), field);
        p.write(path, &original);
    }
}

#[test]
fn reframe_runs_staged_tests_and_reports_real_outcomes() {
    if !have("reframe") {
        return;
    }
    let p = Project::temporary("reframe local $USER");
    p.write(
        "easypp.conf",
        "[environment.hpc]\ntest_runner = 'reframe'\n",
    )
    .write(
        "src/tests/pass.c",
        r#"#include <string.h>
#include <unistd.h>
int main(int argc, char **argv) {
    return argc != 2 || strcmp(argv[1], "a b $(touch surprise)") || access("easypp.conf", R_OK);
}
"#,
    )
    .write(
        "src/tests/fail.c",
        r#"#include <stdio.h>
int main(void) {
    puts("stdout prefix");
    for (int i = 0; i < 30000; ++i) puts("more output");
    fputs("stderr detail", stderr);
    return 9;
}
"#,
    )
    .write(
        "src/tests/slow.c",
        "#include <unistd.h>\nint main(void) { sleep(5); return 0; }\n",
    );
    let run = |args: &[&str]| {
        command(&p)
            .args(["--environment", "hpc", "--timeout", "2"])
            .args(args)
            .args(["--", "a b $(touch surprise)"])
            .output()
            .unwrap()
    };
    let out = run(&["--results", "out.json", "--report"]);
    assert!(!out.status.success(), "{}", text(&out));
    let report = read_json(p.dir.join("out.json"));
    let tests = &report["tests"];
    assert_eq!(tests[0]["exit_code"], 9, "{}", text(&out));
    let output = tests[0]["output"].as_str().unwrap();
    assert!(output.contains("stdout prefix"));
    assert!(output.contains("[easypp: stdout truncated"));
    assert!(output.contains("stderr detail"));
    assert!(output.len() < 300 * 1024);
    assert_eq!(tests[1]["outcome"], "passed");
    assert_eq!(tests[2]["outcome"], "timed_out");
    assert!(text(&out).contains("ReFrame job timed out"));
    assert!(!p.exists("surprise"));
    let ok = run(&["pass", "--results", "one.md"]);
    assert!(ok.status.success(), "{}", text(&ok));
    assert!(
        fs::read_to_string(p.dir.join("one.md"))
            .unwrap()
            .contains("1 passed")
    );
    let frozen = run(&[
        "--backend",
        "native",
        "--frozen",
        "build/environment/hpc/release/test-build-report.json",
    ]);
    assert!(
        text(&frozen).contains("unexpected report field backend"),
        "{}",
        text(&frozen)
    );
}

fn with_wrapper(p: &Project, name: &str) -> Command {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(p.dir.join(name), fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::var("PATH").unwrap();
    let mut cmd = command(p);
    cmd.env("ORIGINAL_PATH", &path)
        .env("PATH", format!("{}:{path}", p.dir.display()));
    cmd
}

#[test]
fn reframe_serial_tests_do_not_inherit_the_entire_slurm_allocation() {
    if !have("reframe") {
        return;
    }
    let p = Project::temporary("reframe-allocation");
    p.write("src/tests/serial.c", "int main(void) { return 0; }\n")
        .write(
            "site.py",
            include_str!("../fixtures/mpi-openmp/easypp/allocation.py"),
        )
        .write(
            "srun",
            r#"#!/bin/sh
if [ "$1" = --version ]; then echo "slurm 24.05.3"; exit 0; fi
[ "$1" = --nodes=1 ] && [ "$2" = --ntasks=1 ] || exit 77
shift 2
exec "$@"
"#,
        );
    let out = with_wrapper(&p, "srun")
        .env("RFM_CONFIG_FILES", p.dir.join("site.py"))
        .env("RFM_SYSTEM", "allocation:cpu")
        .args(["--backend", "reframe"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
}

fn batch_project(scheduler: &str) -> Project {
    let mut p = Project::temporary("reframe-batch");
    p.dir.set_file_name("shared project");
    let site = include_str!("../fixtures/mpi-openmp/easypp/allocation.py")
        .replace("'local'", &format!("'{scheduler}'"));
    // Slurm can stop a job with exit code zero. Simulate both sacct
    // formats (ReFrame 4.11 also asks for the start time).
    p.write(
        "src/tests/serial.c",
        "int main(int argc, char **argv) { (void)argv; return argc == 1 ? 0 : 9; }\n",
    )
    .write("site.py", &site)
    .write(
        "sbatch",
        r#"#!/bin/sh
case "${0##*/}" in
    srun)
        if [ "$1" = --version ]; then echo "slurm 25.11.8"; exit 0; fi
        shift
        exec "$@" ;;
    sbatch)
        pwd -P > "$EASYPP_PROJECT_ROOT/submission-dir"
        cp "$1" "$EASYPP_PROJECT_ROOT/request.sh"
        if [ "$TEST_STATE" = run ]; then
            SLURM_JOB_ID=12345 bash "$1" >rfm_job.out 2>rfm_job.err
        else
            touch rfm_job.out rfm_job.err
        fi
        echo "Submitted batch job 12345" ;;
    sacct)
        case "$*" in
            *start,end*) start='1700000000|' ;;
            *) start='' ;;
        esac
        echo "12345|$TEST_STATE|0:0|${start}1700000060|node" ;;
esac
"#,
    );
    for name in ["srun", "sacct", "squeue", "scancel", "scontrol"] {
        std::os::unix::fs::symlink("sbatch", p.dir.join(name)).unwrap();
    }
    p
}

fn batch_command(p: &Project, state: &str, report: &str) -> Command {
    let mut cmd = with_wrapper(p, "sbatch");
    cmd.env("RFM_CONFIG_FILES", p.dir.join("site.py"))
        .env("RFM_SYSTEM", "allocation:cpu")
        .env("SLURM_CPUS_PER_TASK", "2")
        .env("SLURM_TRES_PER_TASK", "cpu=2")
        .env("TEST_STATE", state)
        .args(["--backend", "reframe", "--results", report]);
    cmd
}

#[test]
fn reframe_batch_tests_request_one_cpu_and_check_slurm_job_states() {
    if !have("reframe") {
        return;
    }
    let p = batch_project("slurm");
    for (state, outcome) in [
        ("COMPLETED", "passed"),
        ("TIMEOUT", "timed_out"),
        ("CANCELLED by 42", "interrupted"),
        ("OUT_OF_MEMORY", "error"),
        ("NODE_FAIL", "error"),
    ] {
        let report = format!("{state}.json");
        let out = batch_command(&p, state, &report).output().unwrap();
        assert_eq!(out.status.success(), outcome == "passed", "{}", text(&out));
        let results = read_json(p.dir.join(&report));
        let case = &results["tests"][0];
        assert_eq!(case["outcome"], outcome, "{results}");
        assert_eq!(results["interrupted"], outcome == "interrupted");
        assert_eq!(
            case["reframe"]["job_state"],
            state.split(' ').next().unwrap()
        );
        if outcome == "error" {
            assert_eq!(results["error"]["phase"], "run");
            assert!(case["error"].as_str().unwrap().contains(state));
        }
    }
    let script = fs::read_to_string(p.dir.join("request.sh")).unwrap();
    assert!(script.contains("#SBATCH --cpus-per-task=1"), "{script}");
    assert!(script.contains("srun --cpus-per-task=1"), "{script}");
    let submitted = fs::read_to_string(p.dir.join("submission-dir")).unwrap();
    let path = Path::new(submitted.trim());
    assert!(
        path.starts_with(p.dir.parent().unwrap().canonicalize().unwrap()),
        "{submitted}"
    );
    assert!(!path.exists(), "staging directory survived the run");
}

#[test]
fn reframe_squeue_requires_a_launcher_exit_code() {
    if !have("reframe") {
        return;
    }
    let p = batch_project("squeue");
    for (mode, outcome, code) in [
        ("pass", "passed", Some(0)),
        ("fail", "failed", Some(9)),
        ("missing", "error", None),
    ] {
        let report = format!("{mode}.json");
        let state = if mode == "missing" { "skip" } else { "run" };
        let mut cmd = batch_command(&p, state, &report);
        if mode == "fail" {
            cmd.args(["--", "fail"]);
        }
        let out = cmd.output().unwrap();
        assert_eq!(out.status.success(), outcome == "passed", "{}", text(&out));
        let results = read_json(p.dir.join(report));
        let case = &results["tests"][0];
        assert_eq!(case["outcome"], outcome, "{results}");
        assert_eq!(case["exit_code"].as_i64(), code, "{results}");
    }
}

#[test]
fn reframe_reports_identify_each_programming_environment() {
    if !have("reframe") {
        return;
    }
    let p = Project::temporary("reframe-matrix");
    p.write(
        "src/tests/check.c",
        "#include <stdlib.h>\nint main(void) { return getenv(\"FAIL_CHECK\") ? 8 : 0; }\n",
    )
    .write(
        "site.py",
        r#"site_configuration = {
    "systems": [{"name": "matrix", "hostnames": [".*"], "partitions": [{
        "name": "cpu", "scheduler": "local", "launcher": "local", "environs": ["opt", "debug"]
    }]}],
    "environments": [{"name": "opt", "env_vars": [["FAIL_CHECK", "yes"]]}, {"name": "debug"}]
}
"#,
    );
    // A site wrapper retries only the failing environment. The first run's
    // successful case must still appear in the final report.
    p.write(
        "reframe",
        "#!/bin/sh\nPATH=$ORIGINAL_PATH exec reframe --max-retries 1 \"$@\"\n",
    );
    for path in ["cases.json", "cases.md"] {
        let out = with_wrapper(&p, "reframe")
            .env_remove("FAIL_CHECK")
            .env("RFM_CONFIG_FILES", p.dir.join("site.py"))
            .env("RFM_SYSTEM", "matrix")
            .args(["--backend", "reframe", "--results", path])
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(
            text(&out).contains("---- check @matrix:cpu+opt (exit code 8)"),
            "{}",
            text(&out)
        );
    }
    let report = read_json(p.dir.join("cases.json"));
    let cases = report["tests"].as_array().unwrap();
    assert_eq!(cases.len(), 2);
    assert_eq!(cases[0]["reframe"]["attempts"], 1);
    assert_eq!(cases[1]["reframe"]["attempts"], 2);
    for (case, env, code) in [(&cases[0], "debug", 0), (&cases[1], "opt", 8)] {
        assert_eq!(case["name"], "check");
        assert_eq!(case["reframe"]["environment"], env);
        assert_eq!(case["exit_code"], code);
    }
    let md = fs::read_to_string(p.dir.join("cases.md")).unwrap();
    assert!(
        md.contains("check \\@matrix\\:cpu\\+debug\n\nPassed"),
        "{md}"
    );
    assert!(md.contains("check \\@matrix\\:cpu\\+opt\n\nFailed"), "{md}");
}

#[test]
fn reframe_project_checks_use_the_built_program_and_are_frozen() {
    let p = Project::temporary("reframe-project");
    let file = "easypp/reframe/literal-$USER/accuracy.py";
    p.write(
        "src/bin/solver.c",
        "#include <stdio.h>\nint main(void) { puts(\"answer=42\"); return 7; }\n",
    )
    .write("easypp/solver_helper.py", "expected_answer = 42\n")
    .write(
        file,
        r#"import os, shlex, sys
import reframe as rfm
import reframe.utility.sanity as sn
from pathlib import Path

Path(os.environ["EASYPP_PROJECT_ROOT"], "imported").touch()
sys.path.insert(0, os.path.join(os.environ["EASYPP_PROJECT_ROOT"], "easypp"))
from solver_helper import expected_answer

@rfm.simple_test
class CheckSolver(rfm.RunOnlyRegressionTest):
    sourcesdir = None
    valid_systems = ["*"]
    valid_prog_environs = ["*"]
    executable = shlex.quote(os.path.join(os.environ["EASYPP_BIN_DIR"], "solver"))
    if tuple(map(int, rfm.VERSION.split(".")[:2])) >= (4, 9):
        reference = {"*": {"value": xfail("known regression", (50, -0.1, 0.1, "units"))}}

    @performance_function("units")
    def value(self):
        return sn.extractsingle(r"answer=(\d+)", self.stdout, 1, float)

    @sanity_function
    def answer(self):
        return sn.all([sn.assert_eq(self.job.exitcode, 7), sn.assert_found(f"answer={expected_answer}", self.stdout)])
"#,
    );
    let list = p.ok(&["test", "--backend", "reframe", "--list"]);
    assert!(list.contains(file), "{list}");
    p.ok(&["test", "--backend", "native"]);
    assert!(!p.exists("imported"));
    assert!(!p.exists("build/debug/bin/solver"));
    if !have("reframe") {
        return;
    }
    let run = |args: &[&str]| {
        command(&p)
            .args(["--backend", "reframe"])
            .args(args)
            .output()
            .unwrap()
    };
    let out = run(&["--report", "--results", "custom.json"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(p.exists("imported"));
    let report = read_json(p.dir.join("custom.json"));
    assert_eq!(report["tests"][0]["name"], "CheckSolver");
    assert_eq!(report["tests"][0]["outcome"], "passed");
    assert_eq!(report["tests"][0]["exit_code"], 7);
    let details = &report["tests"][0]["reframe"];
    assert_eq!(details["system"], "generic");
    let expected = details["perfvalues"]["value"][5] == "xfail";
    assert_eq!(details["result"], if expected { "xfail" } else { "pass" });
    assert!(
        details["perfvalues"].to_string().contains("42"),
        "{details}"
    );
    let frozen = ["--frozen", "build/release/test-build-report.json"];
    let ok = run(&[frozen[0], frozen[1], "--results", "custom.md"]);
    assert!(ok.status.success(), "{}", text(&ok));
    let md = fs::read_to_string(p.dir.join("custom.md")).unwrap();
    assert_eq!(md.contains("Passed (expected failure)"), expected);
    p.remove("imported");
    p.write("easypp/solver_helper.py", "expected_answer = 43\n");
    let changed = run(&frozen);
    assert!(!changed.status.success(), "{}", text(&changed));
    assert!(
        text(&changed).contains("easypp/solver_helper.py"),
        "{}",
        text(&changed)
    );
    assert!(!p.exists("imported"));
    p.write("easypp/solver_helper.py", "expected_answer = 42\n");
    p.write("src/tests/serial.c", "int main(void) { return 0; }\n");
    let other = "easypp/reframe/other.py";
    let check = fs::read_to_string(p.dir.join(file))
        .unwrap()
        .replace("CheckSolver", "OtherSolver")
        .replace("valid_systems = [\"*\"]", "valid_systems = [\"other\"]");
    p.write(other, &check);
    let mixed = run(&["--results", "mixed.json"]);
    assert!(mixed.status.success(), "{}", text(&mixed));
    let mixed = read_json(p.dir.join("mixed.json"));
    let cases = mixed["tests"].as_array().unwrap();
    assert_eq!(cases.len(), 2);
    for name in ["serial", "CheckSolver"] {
        assert!(cases.iter().any(|case| case["name"] == name), "{mixed}");
    }
    // A check can disappear between Easypp's discovery and ReFrame's import.
    p.write(
        other,
        &check.replace("valid_systems = [\"other\"]", "valid_systems = [\"*\"]"),
    );
    p.write(
        "reframe",
        "#!/bin/sh\nmv easypp/reframe/other.py removed.py || exit 1\nPATH=$ORIGINAL_PATH exec reframe \"$@\"\n",
    );
    let missing = with_wrapper(&p, "reframe")
        .args(["--backend", "reframe", "--results", "missing.json"])
        .output()
        .unwrap();
    assert!(!missing.status.success(), "{}", text(&missing));
    let partial = read_json(p.dir.join("missing.json"));
    assert_eq!(partial["status"], "error");
    assert_eq!(partial["error"]["phase"], "run");
    assert!(
        partial["error"]["message"]
            .as_str()
            .unwrap()
            .contains(other)
    );
    assert_eq!(partial["tests"].as_array().unwrap().len(), 2);

    // ReFrame can exit successfully after dropping a file that failed to import.
    p.write(
        other,
        &format!("import missing_easypp_test_module\n{check}"),
    );
    let broken = run(&["--results", "broken.json"]);
    assert!(!broken.status.success(), "{}", text(&broken));
    let error = read_json(p.dir.join("broken.json"));
    assert_eq!(error["status"], "error");
    assert_eq!(error["passed"], false);
    assert_eq!(error["error"]["phase"], "run");
    assert!(error["error"]["message"].as_str().unwrap().contains(other));
    let completed = error["tests"].as_array().unwrap();
    assert_eq!(completed.len(), 2);
    for (before, after) in cases.iter().zip(completed) {
        assert_eq!(before["name"], after["name"]);
        assert_eq!(before["outcome"], after["outcome"]);
    }
    let broken = run(&["--results", "broken.md"]);
    assert!(!broken.status.success());
    let md = fs::read_to_string(p.dir.join("broken.md")).unwrap();
    assert!(
        md.contains(other) && md.contains("2 passed") && md.contains("CheckSolver"),
        "{md}"
    );
    p.remove(other);
    p.remove("src/tests/serial.c");
    p.remove("imported");
    p.write(file, "raise RuntimeError('should not execute')\n");
    let changed = run(&frozen);
    assert!(
        !changed.status.success() && text(&changed).contains(file),
        "{}",
        text(&changed)
    );
    assert!(!p.exists("imported"));
}
