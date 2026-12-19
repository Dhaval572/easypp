use super::support::*;

#[test]
fn reframe_is_opt_in_and_never_silently_falls_back() {
    let p = Project::temporary("reframe-config");
    p.write("src/tests/check.c", "int main(void) { return 0; }\n")
        .write(
            "easypp.conf",
            "[environment.hpc]\ntest_runner = 'reframe'\n",
        );
    let run = |args: &[&str]| {
        Command::new(easypp())
            .current_dir(&p.dir)
            .env_remove("EASYPP_ENVIRONMENT")
            .env_remove("LMOD_CMD")
            .env_remove("SLURM_JOB_ID")
            .args(["test", "--release"])
            .args(args)
            .output()
            .unwrap()
    };
    for args in [&[][..], &["--environment", "hpc", "--backend", "native"]] {
        let out = run(args);
        assert!(out.status.success(), "{}", text(&out));
        assert!(text(&out).contains("1 passed"));
    }
    for args in [&["--backend", "reframe"][..], &["--environment", "hpc"]] {
        let out = Command::new(easypp())
            .current_dir(&p.dir)
            .env("PATH", &p.dir)
            .arg("test")
            .args(args)
            .output()
            .unwrap();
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

#[test]
fn reframe_runs_staged_tests_and_reports_real_outcomes() {
    if !have("reframe") {
        return;
    }
    let p = Project::temporary("reframe local");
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
    .write("src/tests/fail.c", "int main(void) { return 9; }\n")
    .write(
        "src/tests/slow.c",
        "#include <unistd.h>\nint main(void) { sleep(5); return 0; }\n",
    );
    let run = |args: &[&str]| {
        Command::new(easypp())
            .current_dir(&p.dir)
            .env("HOME", &p.dir)
            .env("RFM_SYSTEM", "generic")
            .env_remove("SLURM_JOB_ID")
            .env_remove("LMOD_CMD")
            .args([
                "test",
                "--release",
                "--environment",
                "hpc",
                "--timeout",
                "2",
            ])
            .args(args)
            .args(["--", "a b $(touch surprise)"])
            .output()
            .unwrap()
    };
    let out = run(&["--results", "out.json", "--report"]);
    assert!(!out.status.success(), "{}", text(&out));
    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(p.dir.join("out.json")).unwrap()).unwrap();
    let tests = &report["tests"];
    assert_eq!(tests[0]["exit_code"], 9, "{}", text(&out));
    assert_eq!(tests[1]["outcome"], "passed");
    assert_eq!(tests[2]["outcome"], "timed_out");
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
