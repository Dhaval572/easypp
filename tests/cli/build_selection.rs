use super::support::*;

#[test]
fn list_tests_previews_the_filter_without_preparing_a_build() {
    let p = Project::temporary("list-tests");
    p.write("src/tests/alpha.c", "int main(void) { return 0; }\n");
    p.write(
        "src/tests/group/check.cpp",
        "#include <missing_dependency_header.h>\nint main() { return 0; }\n",
    );
    p.write("src/tests/group/helper.h", "");
    p.write("src/tests/support/fixture.txt", "test data\n");
    p.write("conanfile.txt", "[requires]\nmissing-package/1.0\n");
    let list = |args: &[&str]| {
        Command::new(easypp())
            .args(["test", "--list"])
            .args(args)
            .current_dir(p.dir.join("src/tests/group"))
            .env("CC", "/missing-compiler")
            .env("CXX", "/missing-compiler")
            .output()
            .unwrap()
    };
    let output = list(&[]);
    assert!(output.status.success(), "{}", text(&output));
    assert_eq!(output.stdout, b"alpha\ngroup\n");
    let output = list(&["--verbose", "--environment", "local"]);
    assert_eq!(output.stdout, b"alpha\ngroup\n");
    assert!(String::from_utf8_lossy(&output.stderr).contains("Environment"));
    for args in [
        &["--jobs", "2", "test", "--list"][..],
        &["test", "--list", "--no-sanitize"],
        &["--no-provision", "test", "--list"],
    ] {
        let out = p.run(args);
        assert_eq!(out.status.code(), Some(2), "{}", text(&out));
        assert!(text(&out).contains("does not apply to easypp test --list"));
    }
    let output = list(&["rou"]);
    assert!(output.status.success(), "{}", text(&output));
    assert_eq!(output.stdout, b"group\n");
    let output = list(&["missing"]);
    assert!(output.status.success(), "{}", text(&output));
    assert!(output.stdout.is_empty());
    assert!(text(&output).contains("no tests found matching 'missing'"));
    let output = list(&["--report"]);
    assert!(!output.status.success());
    assert!(text(&output).contains("cannot be used with"));
    assert!(!p.exists("build"));
    assert!(!p.exists("compile_commands.json"));

    p.write("src/tests/alpha.cpp", "int main() { return 0; }\n");
    let output = list(&[]);
    assert!(!output.status.success());
    assert!(text(&output).contains("would both produce an executable named 'alpha'"));
}

#[test]
fn test_filter_limits_discovery_and_preserves_unselected_tests() {
    let p = Project::temporary("test-filter");
    let source = "int main(void) { return 0; }\n";
    p.write("src/tests/extra.c", source);
    p.ok(&["build", "--tests", "--release"]);
    p.write("src/tests/extra.cpp", source)
        .write("src/tests/first_score.c", source)
        .write("src/tests/score_two/main.c", source);
    assert_eq!(
        p.ok(&["test", "score", "--list"]).trim(),
        "first_score\nscore_two"
    );
    let result = p.ok(&["test", "score", "--release", "--report"]);
    assert!(result.contains("2 passed"), "{result}");
    assert!(p.exists("build/release/tests/extra"));
    let database = fs::read_to_string(p.dir.join("compile_commands.json")).unwrap();
    assert!(database.contains("src/tests/extra.c"));
    let report = read_json(p.dir.join("build/release/test-build-report.json"));
    assert_eq!(report["tests"].as_array().unwrap().len(), 2);
    for args in [&["test", "extra", "--list"][..], &["test", "--release"]] {
        assert!(
            p.fails(args)
                .contains("would both produce an executable named 'extra'")
        );
    }
}

#[test]
fn build_selects_libraries_programs_and_tests_without_running_them() {
    let p = Project::temporary("build-selection");
    p.write("src/firmware/unknown/placeholder.txt", "");
    p.write("src/kernel-module/placeholder.txt", "");
    p.write(
        "src/libs/helper/helper.c",
        "int helper(void) { return 0; }\n",
    );
    p.write("src/bin/check.cpp", "int main() { return 0; }\n");
    p.write(
        "src/tests/check.cpp",
        "#include <cstdio>\nint main() { if (auto *file = std::fopen(\"test-ran\", \"w\")) std::fclose(file); return 1; }\n",
    );
    p.ok(&["build", "--release", "--libs"]);
    assert!(p.exists("build/release/lib/libhelper.a"));
    assert!(!p.exists("build/release/bin/check"));
    assert!(!p.exists("build/release/tests/check"));
    p.ok(&["build", "--release", "--tests", "--report"]);
    assert!(p.exists("build/release/tests/check"));
    assert!(!p.exists("build/release/bin/check"));
    let report = "build/release/build-report.json";
    assert!(!p.exists("test-ran"));
    p.ok(&["build", "--release", "--tests", "--frozen", report]);
    assert!(!p.exists("test-ran"));
    p.ok(&["build", "--release", "--binaries", "--tests", "--report"]);
    assert!(p.exists("build/release/bin/check"));
    let manifest = read_json(p.dir.join(report));
    assert_eq!(manifest["programs"][0]["name"], "check");
    assert_eq!(manifest["tests"][0]["name"], "check");
    assert!(!p.exists("test-ran"));

    p.fails(&["test", "check", "--release"]);
    assert!(p.exists("test-ran"));

    p.write("src/tests/check.c", "int main(void) { return 0; }\n");
    p.ok(&["build", "--release", "--libs"]);
    p.ok(&["build", "--release", "--binaries"]);
    assert!(p.exists("build/release/tests/check"));
    assert!(
        p.fails(&["build", "--release", "--tests"])
            .contains("would both produce an executable named 'check'")
    );

    p.remove("src/tests/check.c");
    p.write("src/bin/check.c", "int main(void) { return 0; }\n");
    p.ok(&["build", "--release", "--tests"]);
    assert!(p.exists("build/release/bin/check"));

    p.remove("test-ran");
    let output = p.fails(&["test", "check", "--release"]);
    assert!(output.contains("1 failed"), "{output}");
    assert!(p.exists("test-ran"));
}

#[test]
fn selective_cleanup_preserves_outputs_from_unselected_targets() {
    let p = Project::temporary("selective-cleanup");
    p.write(
        "src/libs/helper/helper.c",
        "int helper(void) { return 0; }\n",
    );
    p.write("src/bin/example.c", "int main(void) { return 0; }\n");
    p.write("src/bin/other.c", "int main(void) { return 0; }\n");
    p.write("src/tests/check.c", "int main(void) { return 0; }\n");
    p.ok(&["build", "--release", "--binaries", "--tests"]);
    for path in ["src/libs/helper", "src/bin/example.c", "src/tests/check.c"] {
        p.remove(path);
    }

    p.ok(&["build", "--release", "--binaries"]);
    assert!(!p.exists("build/release/lib/libhelper.a"));
    assert!(!p.exists("build/release/obj/libs/helper/helper.c.o"));
    assert!(!p.exists("build/release/bin/example"));
    assert!(!p.exists("build/release/obj/bin/example.c.o"));
    assert!(p.exists("build/release/bin/other"));
    assert!(p.exists("build/release/tests/check"));
    assert!(p.exists("build/release/obj/tests/check.c.o"));
}

#[test]
fn selective_build_keeps_compile_commands_for_unselected_sources() {
    let p = Project::temporary("selective-compile-commands");
    let library = "src/libs/helper/helper.c";
    let deleted = "src/libs/helper/extra.c";
    let program = "src/bin/check.c";
    let test = "src/tests/check.c";
    p.write(library, "int helper(void) { return 0; }\n");
    p.write(deleted, "int extra(void) { return 0; }\n");
    p.write(program, "int main(void) { return 0; }\n");
    p.write(test, "int main(void) { return 0; }\n");
    let entries = || {
        let contents = fs::read(p.dir.join("compile_commands.json")).unwrap();
        serde_json::from_slice::<Vec<serde_json::Value>>(&contents)
            .unwrap()
            .into_iter()
            .map(|entry| (entry["file"].as_str().unwrap().to_owned(), entry))
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    p.ok(&["build", "--release", "--binaries", "--tests"]);
    let before = entries();
    assert_eq!(before.len(), 4);

    p.remove(deleted);
    p.ok(&["build", "--libs"]);
    let after = entries();
    assert_eq!(after.len(), 3);
    assert_eq!(after[program], before[program]);
    assert_eq!(after[test], before[test]);
    assert_ne!(after[library], before[library]);
    assert!(
        after[library]["output"]
            .as_str()
            .unwrap()
            .starts_with("build/debug/")
    );
    assert!(!after.contains_key(deleted));

    p.ok(&["build", "--libs"]);
    p.remove(test);
    p.ok(&["build", "--libs"]);
    assert_eq!(entries().len(), 2);
    assert!(!entries().contains_key(test));

    // Unselected sources must not retain flags from a different environment.
    p.write("easypp.conf", "[environment.lab]\n");
    p.ok(&["build", "--environment", "lab", "--libs"]);
    assert!(!entries().contains_key(program));
    p.ok(&["build", "--environment", "lab", "--binaries"]);
    assert!(entries().contains_key(program));
    p.ok(&["build", "--environment", "local", "--libs"]);
    assert!(!entries().contains_key(program));
}

#[test]
fn named_run_and_debug_skip_unrelated_executable_discovery() {
    use std::os::unix::fs::PermissionsExt;

    let p = Project::temporary("named-executable");
    p.write("src/bin/main.c", "int main(void) { return 0; }\n");
    p.write("src/bin/unrelated.c", "int main(void) { return 0; }\n");
    p.write("src/tests/check.c", "int main(void) { return 0; }\n");
    p.ok(&["build", "--release", "--binaries", "--tests"]);
    p.write("src/bin/unrelated.cpp", "int main() { # }\n");
    p.ok(&["run", "main", "--release"]);
    assert!(p.exists("build/release/bin/unrelated"));
    let database = fs::read_to_string(p.dir.join("compile_commands.json")).unwrap();
    assert!(database.contains("src/bin/unrelated.c"));
    assert!(database.contains("src/tests/check.c"));

    p.write("tools/lldb", "#!/bin/sh\nprintf '%s\\n' \"$@\"\n");
    fs::set_permissions(p.dir.join("tools/lldb"), fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::join_paths(
        std::iter::once(p.dir.join("tools"))
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let output = Command::new(easypp())
        .args(["debug", "check", "--release"])
        .current_dir(&p.dir)
        .env("PATH", path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output));
    assert!(text(&output).contains("build/release/tests/check"));
}

#[test]
fn compile_database_keeps_program_and_test_with_the_same_name() {
    let p = Project::new("shared-name");
    p.remove("src");
    let program = "src/bin/check \"quoted\".cpp";
    let test = "src/tests/check \"quoted\".cpp";
    p.write(program, "int main() {}\n")
        .write(test, "int main() {}\n");

    p.ok(&["test"]);
    p.ok(&["run"]);
    assert!(p.exists("build/debug/tests/check \"quoted\""));

    let database = fs::read_to_string(p.dir.join("compile_commands.json")).unwrap();
    let entries: Vec<serde_json::Value> = serde_json::from_str(&database).unwrap();
    assert_eq!(entries.len(), 2);
    for (entry, source) in entries.iter().zip([program, test]) {
        assert_eq!(entry["file"], source);
        assert!(
            entry["arguments"]
                .as_array()
                .unwrap()
                .iter()
                .any(|argument| argument == source)
        );
    }
}
