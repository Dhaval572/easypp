use super::support::*;

#[test]
fn an_unmatched_test_filter_fails_without_compiling() {
    let project = Project::temporary("unmatched-test");
    project.write("src/tests/check.cpp", "int main() { return 0; }\n");
    let output = project.run(&["test", "misspelled"]);
    assert_eq!(output.status.code(), Some(1), "{}", text(&output));
    assert!(text(&output).contains("no tests found matching 'misspelled'"));
    assert!(!project.exists("build/debug/tests/check"));
    assert!(
        project
            .run(&["test", "misspelled", "--list"])
            .status
            .success()
    );
}

#[test]
fn running_tests_keep_their_executables_across_clean() {
    use std::time::{Duration, Instant};
    let p = Project::temporary("tests-concurrent-clean");
    p.write("src/tests/a.c", "#include <stdio.h>\n#include <unistd.h>\nint main(void) { FILE *file = fopen(\"started\", \"w\"); if (!file) return 1; fclose(file); for (int i = 0; i < 10 && access(\"cleaned\", F_OK); ++i) sleep(1); return access(\"cleaned\", F_OK) != 0; }\n");
    p.write("src/bin/helper.c", "int main(void) { return 0; }\n");
    p.write(
        "src/tests/b.c",
        r#"#include <string.h>
#include <unistd.h>

int main(int argc, char **argv)
{
    if (argc != 1) return 1;
    char *slash = strrchr(argv[0], '/');
    if (!slash) return 2;
    *slash = '\0';
    if (chdir(argv[0]) != 0) return 3;
    execl("../bin/helper", "helper", (char *)0);
    return 4;
}
"#,
    );
    p.ok(&["build", "--binaries", "--release"]);
    let runner = Command::new(easypp())
        .args(["test", "--release", "-j1"])
        .current_dir(&p.dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    while !p.exists("started") && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(p.exists("started"));
    p.ok(&["clean"]);
    p.write("cleaned", "");
    let output = runner.wait_with_output().unwrap();
    assert!(output.status.success(), "{}", text(&output));
    assert!(text(&output).contains("2 passed; 0 failed"));
}

#[test]
fn tests_can_invoke_easypp_after_building() {
    let p = Project::new("nested-test");
    p.write(
        "src/tests/nested.c",
        r#"
#include <unistd.h>
int main(int argc, char** argv) {
    if (argc != 2) return 1;
    execl(argv[1], argv[1], "info", (char*)0);
    return 1;
}
"#,
    );
    let out = p.ok(&["test", "nested", "--timeout", "6", "--", easypp()]);
    assert!(out.contains("1 passed; 0 failed"), "{out}");
}

#[test]
fn tests_run_in_parallel_with_a_timeout() {
    let p = Project::new("tests");
    p.write("src/tests/fails_test.cpp", "#include <cstdio>\nint main() { std::puts(\"boom\"); return 1; }\n")
        .write(
            "src/tests/hangs_test.cpp",
            "#include <thread>\nint main() { for (;;) std::this_thread::sleep_for(std::chrono::seconds(1)); }\n",
        );
    let args = ["test", "--timeout", "2", "--results", "results.json"];
    let out = p.fails(&args);
    assert!(out.contains("hangs_test ... TIMEOUT"), "{out}");
    assert!(
        out.contains("---- fails_test (exit code 1) ----\nboom"),
        "{out}"
    );
    assert!(out.contains("1 passed; 2 failed"), "{out}");
    let path = p.dir.join("results.json");
    let written = fs::read(&path).unwrap();
    let results: serde_json::Value = serde_json::from_slice(&written).unwrap();
    assert_eq!(results["schema_version"], 1);
    assert_eq!(results["status"], "completed");
    assert_eq!(results["passed"], false);
    assert_eq!(results["not_run"], 0);
    let tests = results["tests"].as_array().unwrap();
    assert_eq!(tests.len(), 3);
    assert_eq!(tests[0]["name"], "fails_test");
    assert_eq!(tests[0]["outcome"], "failed");
    assert_eq!(tests[0]["exit_code"], 1);
    assert_eq!(tests[0]["output"], "boom\n");
    assert_eq!(tests[1]["name"], "greeting_test");
    assert_eq!(tests[1]["outcome"], "passed");
    assert_eq!(tests[2]["name"], "hangs_test");
    assert_eq!(tests[2]["outcome"], "timed_out");
    assert!(tests[2]["exit_code"].is_null());

    let out = p.fails(&args);
    assert!(out.contains("test results file already exists"), "{out}");
    assert!(!out.contains("running 3 tests"), "{out}");
    assert_eq!(fs::read(path).unwrap(), written);

    p.fails(&["test", "--timeout", "2", "--results", "feedback.md"]);
    let feedback = fs::read_to_string(p.dir.join("feedback.md")).unwrap();
    assert!(feedback.starts_with("# Test results\n\n**Failed**"));
    assert!(feedback.contains("1 passed, 1 failed, 1 timed out"));
    assert!(feedback.contains("### fails\\_test\n\nFailed (exit code 1)"));
    assert!(feedback.contains("\n    boom\n"));
    assert!(feedback.contains("### greeting\\_test\n\nPassed"));
    assert!(feedback.contains("### hangs\\_test\n\nTimed out"));
}

#[test]
fn interruption_stops_helpers_and_reports_unstarted_tests() {
    let p = Project::temporary("interrupt-tests");
    p.write("src/tests/b.c", "int main(void) { return 0; }\n");
    let mut cmd = Command::new(easypp());
    cmd.args(["test", "--release", "-j1"]);
    interrupt_test(&p, cmd, 1);
}

pub(super) fn interrupt_after_ready(p: &Project, mut cmd: Command) -> (serde_json::Value, Output) {
    use rustix::process::{Pid, Signal, kill_process};
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let mut runner = cmd
        .args(["--timeout", "5", "--results", "results.json"])
        .current_dir(&p.dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    while !p.exists("ready") && Instant::now() < deadline && runner.try_wait().unwrap().is_none() {
        std::thread::sleep(Duration::from_millis(10));
    }
    if p.exists("ready") {
        kill_process(Pid::from_child(&runner), Signal::TERM).unwrap();
    }
    let out = runner.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    let results = read_json(p.dir.join("results.json"));
    assert_eq!(results["interrupted"], true, "{results}");
    (results, out)
}

pub(super) fn interrupt_test(p: &Project, cmd: Command, not_run: usize) {
    use std::time::{Duration, Instant};

    p.write(
        "src/tests/a.c",
        r#"#include <fcntl.h>
#include <sys/file.h>
#include <unistd.h>
int main(void) {
    int fd = open("active", O_CREAT | O_RDWR, 0600);
    if (fd < 0 || flock(fd, LOCK_EX) != 0) return 1;
    int child = fork();
    if (child < 0) return 2;
    if (child == 0) close(creat("ready", 0600));
    sleep(10);
    return 3;
}
"#,
    );
    let (results, out) = interrupt_after_ready(p, cmd);
    assert_eq!(
        results["tests"][0]["outcome"],
        "interrupted",
        "{results}\n{}",
        text(&out)
    );
    assert_eq!(results["not_run"], not_run);
    assert!(
        fs::read_dir(p.dir.join(".easypp-runtime"))
            .unwrap()
            .all(|entry| !entry.unwrap().path().is_dir())
    );
    // Both processes inherited the lock. A surviving helper would keep it.
    let active = fs::File::open(p.dir.join("active")).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while active.try_lock().is_err() {
        assert!(Instant::now() < deadline, "test group is still running");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        text(&out).contains(&format!("0 failed; 1 interrupted; {not_run} not run")),
        "{}",
        text(&out)
    );
}

#[test]
fn tests_reap_helpers_without_waiting_for_inherited_output_pipes() {
    if !have("timeout") {
        return;
    }
    let p = Project::new("test-helpers");
    p.remove("src/tests");
    let helper = "#include <sys/types.h>\n#include <unistd.h>\nint main(void) {\n\
        pid_t child = fork();\n\
        if (child < 0) return 1;\n\
        if (child == 0) { sleep(12); return 0; }\n";
    p.write("src/tests/returns.c", &format!("{helper}return 0;\n}}\n"))
        .write(
            "src/tests/waits.c",
            &format!("{helper}sleep(12);\nreturn 0;\n}}\n"),
        );
    let out = Command::new("timeout")
        .args([
            "8s",
            easypp(),
            "test",
            "--no-sanitize",
            "--timeout",
            "1",
            "-j2",
        ])
        .current_dir(&p.dir)
        .output()
        .unwrap();
    let output = text(&out);
    assert_eq!(out.status.code(), Some(1), "{output}");
    assert!(output.contains("waits ... TIMEOUT"), "{output}");
    assert!(output.contains("1 passed; 1 failed"), "{output}");
}

#[test]
fn test_failure_output_is_bounded_per_stream() {
    let p = Project::new("test-output");
    p.write(
        "src/tests/noisy.c",
        r#"
#include <stdio.h>
int main(void) {
    static char block[4096];
    if (fputs("stdout prefix\n", stdout) == EOF || fputs("stderr prefix\n", stderr) == EOF) return 2;
    for (int i = 0; i < 8192; ++i) {
        if (fwrite(block, 1, sizeof block, stdout) != sizeof block) return 2;
    }
    return 1;
}
"#,
    );
    // A fixed delay after each read batch can turn 32 MiB of output into a timeout.
    let out = p.fails(&["test", "noisy", "--no-sanitize", "--timeout", "1"]);
    assert!(
        out.contains("noisy (exit code 1)"),
        "{}",
        out.lines().take(12).collect::<Vec<_>>().join("\n")
    );
    assert!(out.contains("stdout prefix") && out.contains("stderr prefix"));
    assert!(out.contains("[easypp: stdout truncated"));
    assert!(out.len() < 300 * 1024);
}

/// A small stand-in for Unity with its headers in `src/`, as in the upstream repository.
const UNITY_STUB_HEADER: &str = r#"#ifndef UNITY_STUB_H
#define UNITY_STUB_H
#include <stdio.h>
typedef void (*UnityTestFunction)(void);
struct UNITY_STORAGE_T { const char *TestFile; const char *CurrentTest; int Failed; int Failures; };
extern struct UNITY_STORAGE_T Unity;
void setUp(void);
void tearDown(void);
void UnityBegin(const char *file);
void UnityDefaultTestRun(UnityTestFunction func, const char *name, int line);
int UnityEnd(void);
#define TEST_ASSERT_EQUAL_INT(expected, actual) \
    do { if ((expected) != (actual)) { printf("%s:%d:%s:FAIL\n", Unity.TestFile, __LINE__, Unity.CurrentTest); Unity.Failed = 1; return; } } while (0)
#endif
"#;

const UNITY_STUB_SOURCE: &str = r#"#include "unity.h"
struct UNITY_STORAGE_T Unity;
void UnityBegin(const char *file) { Unity.TestFile = file; }
void UnityDefaultTestRun(UnityTestFunction func, const char *name, int line)
{
    Unity.CurrentTest = name;
    Unity.Failed = 0;
    setUp();
    func();
    tearDown();
    Unity.Failures += Unity.Failed;
    printf("%s:%d:%s:%s\n", Unity.TestFile, line, name, Unity.Failed ? "FAIL" : "PASS");
}
int UnityEnd(void) { return Unity.Failures; }
"#;

#[test]
fn unity_tests_without_main_get_a_generated_runner() {
    let p = Project::temporary("unity-runner");
    p.write("src/thirdparty/unity/src/unity.h", UNITY_STUB_HEADER);
    p.write("src/thirdparty/unity/src/unity.c", UNITY_STUB_SOURCE);
    p.write("src/thirdparty/unity/README.md", "Unity\n");
    p.write(
        "src/tests/arithmetic.c",
        r#"#include <unity.h>

static int base;

void setUp(void) { base = 40; }

void test_adds(void) { TEST_ASSERT_EQUAL_INT(42, base + 2); }

/* void test_commented_out(void) {} */
void test_subtracts(void)
{
    TEST_ASSERT_EQUAL_INT(38, base - 2);
}
"#,
    );
    let out = p.ok(&["test"]);
    assert!(out.contains("1 passed; 0 failed"), "{out}");
    let runner = std::fs::read_to_string(
        p.dir
            .join("build/debug/gen/tests/arithmetic/unity_runner.c"),
    )
    .unwrap();
    assert!(
        runner.contains("UnityDefaultTestRun(test_adds, \"test_adds\", 7);"),
        "{runner}"
    );
    assert!(runner.contains("UnityDefaultTestRun(test_subtracts, \"test_subtracts\", 10);"));
    assert!(!runner.contains("test_commented_out"), "{runner}");

    p.write(
        "src/tests/arithmetic.c",
        "#include <unity.h>\n\nvoid test_fails(void)\n{\n    TEST_ASSERT_EQUAL_INT(1, 2);\n}\n",
    );
    let output = p.run(&["test"]);
    assert_eq!(output.status.code(), Some(1), "{}", text(&output));
    // The failure names the test file and the assertion's line, not the runner.
    assert!(
        text(&output).contains("src/tests/arithmetic.c:5:test_fails:FAIL"),
        "{}",
        text(&output)
    );
}

#[test]
fn unity_tests_with_main_keep_their_own_runner() {
    let p = Project::temporary("unity-main");
    p.write("src/thirdparty/unity/src/unity.h", UNITY_STUB_HEADER);
    p.write("src/thirdparty/unity/src/unity.c", UNITY_STUB_SOURCE);
    p.write(
        "src/tests/own.c",
        r#"#include <unity.h>
void setUp(void) {}
void tearDown(void) {}
static void test_static(void) { TEST_ASSERT_EQUAL_INT(1, 1); }
int main(void)
{
    UnityBegin(__FILE__);
    UnityDefaultTestRun(test_static, "test_static", 4);
    return UnityEnd();
}
"#,
    );
    let out = p.ok(&["test"]);
    assert!(out.contains("1 passed; 0 failed"), "{out}");
    assert!(!p.exists("build/debug/gen/tests/own/unity_runner.c"));
}
