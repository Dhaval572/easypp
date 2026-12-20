use super::support::*;

#[test]
fn frozen_build_rejects_an_unsupported_report_schema_before_compiling() {
    let project = Project::temporary("frozen-schema");
    project.write("src/bin/check.cpp", "int main() { # }\n");
    project.write("expected.json", r#"{"schema_version":999}"#);

    let diagnostics = project.fails(&["build", "--frozen", "expected.json"]);
    assert!(
        diagnostics.contains("expected schema version 1"),
        "{diagnostics}"
    );
    assert!(!diagnostics.contains("Compiling"), "{diagnostics}");
}

#[test]
fn frozen_commands_reject_project_generators_before_planning() {
    let project = Project::temporary("frozen-project-generator");
    project
        .write("src/bin/check.cpp", "int main() {}\n")
        .write("src/tests/check.cpp", "int main() {}\n")
        .write("expected.json", r#"{"schema_version":1}"#)
        .write(
            "easypp/generate.py",
            "from pathlib import Path\nPath('generator-ran').touch()\nprint('[]')\n",
        );
    for action in ["build", "test"] {
        let diagnostics = project.fails(&[action, "--frozen", "expected.json"]);
        assert!(
            diagnostics.contains("--frozen cannot verify projects that use easypp/generate.py"),
            "{diagnostics}"
        );
        assert!(!project.exists("generator-ran"));
    }
}

#[test]
fn frozen_build_detects_flag_changes_in_cached_package_metadata() {
    if !have("pkg-config") {
        return;
    }
    let project = Project::temporary("frozen-cached-flags");
    let metadata = "pkgconfig/frozenflags.pc";
    let package = |value| {
        format!(
            "Name: frozenflags\nDescription: fixture\nVersion: 1\nCflags: -I${{pcfiledir}}/../sdk/vendor/frozenflags/include -DFIXTURE_VALUE={value}\n"
        )
    };
    project
        .write(
            "src/bin/check.cpp",
            "#include <frozenflags.h>\nint main() { return FIXTURE_VALUE != 42; }\n",
        )
        .write("sdk/vendor/frozenflags/include/frozenflags.h", "")
        .write(metadata, &package(42));
    let build = |args: &[&str]| {
        Command::new(easypp())
            .current_dir(&project.dir)
            .env("PKG_CONFIG_PATH", project.dir.join("pkgconfig"))
            .env("PKG_CONFIG_LIBDIR", project.dir.join("pkgconfig"))
            .args(["build", "--release"])
            .args(args)
            .output()
            .unwrap()
    };
    for args in [&[][..], &["--report"][..]] {
        let output = build(args);
        assert!(output.status.success(), "{}", text(&output));
    }
    let directory = project.dir.join("pkgconfig");
    let original_mtime = fs::metadata(&directory).unwrap().modified().unwrap();
    project.write(metadata, &package(17));
    assert_eq!(
        fs::metadata(directory).unwrap().modified().unwrap(),
        original_mtime
    );

    let output = build(&["--frozen", "build/release/build-report.json"]);
    assert!(!output.status.success(), "{}", text(&output));
    assert!(
        text(&output).contains("programs[0].compile_flags"),
        "{}",
        text(&output)
    );
    assert!(!text(&output).contains("Compiling"), "{}", text(&output));
}

#[test]
fn test_results_survive_pruning_before_the_tests_run() {
    let p = Project::temporary("results-pruning");
    p.write("src/tests/check.c", "int main(void) { return 0; }\n");
    fs::create_dir_all(p.dir.join("build/release/tests")).unwrap();
    let report = "build/release/tests/results.json";
    p.ok(&["test", "--release", "--results", report]);
    let results = read_json(p.dir.join(report));
    assert_eq!(results["passed"], true);
}

#[test]
fn test_results_never_replace_a_file_created_during_the_run() {
    let p = Project::temporary("results-race");
    p.write(
        "src/tests/check.c",
        "#include <stdio.h>\nint main(void) { FILE *f = fopen(\"results.json\", \"w\"); if (!f) return 1; fputs(\"keep\", f); return fclose(f); }\n",
    );
    let out = p.fails(&["test", "--release", "--results", "results.json"]);
    assert!(out.contains("cannot write test results"), "{out}");
    assert_eq!(
        fs::read_to_string(p.dir.join("results.json")).unwrap(),
        "keep"
    );
}

#[test]
fn test_result_directory_must_be_writable_before_building() {
    let p = Project::new("results-parent");
    let output = p.fails(&["test", "--results", "missing/results.json"]);
    assert!(
        output.contains("cannot prepare test results file"),
        "{output}"
    );
    assert!(!p.exists("build"));
}

#[test]
fn frozen_tests_reject_a_changed_compiler_search_path() {
    let p = Project::temporary("frozen-cpath");
    p.write(
        "src/tests/check.c",
        "#include <frozen_search_fixture.h>\nint main(void) { return SETTINGS != 1; }\n",
    );
    p.write("first/frozen_search_fixture.h", "#define SETTINGS 1\n");
    p.write("second/frozen_search_fixture.h", "#define SETTINGS 2\n");
    let test = |args: &[&str], include: &str| {
        Command::new(easypp())
            .args(["test", "--release"])
            .args(args)
            .current_dir(&p.dir)
            .env("CPATH", p.dir.join(include))
            .output()
            .unwrap()
    };
    let output = test(&["--report"], "first");
    assert!(output.status.success(), "{}", text(&output));
    let output = test(
        &["--frozen", "build/release/test-build-report.json"],
        "second",
    );
    assert!(!output.status.success());
    assert!(
        text(&output).contains("toolchain_environment.CPATH differs"),
        "{}",
        text(&output)
    );
    assert!(!text(&output).contains("running 1 test"));
}

#[test]
fn build_report_records_the_selected_package_and_compiler() {
    if !have("pkg-config") {
        return;
    }
    let p = Project::temporary("build-report");
    p.write(
        "src/bin/main.cpp",
        "#include <reportfixture.h>\nint main() { return VALUE != 42; }\n",
    );
    p.write("fixture/include/reportfixture.h", "#define VALUE 42\n");
    p.write(
        "fixture/pkgconfig/reportfixture.pc",
        "Name: reportfixture\nDescription: build report fixture\nVersion: 1.2.3\nCflags: -I${pcfiledir}/../include\n",
    );
    let build = |args: &[&str]| {
        let output = Command::new(easypp())
            .args(args)
            .current_dir(&p.dir)
            .env("PKG_CONFIG_PATH", p.dir.join("fixture/pkgconfig"))
            .env_remove("LMOD_CMD")
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output));
    };
    let report_path = "build/release/build-report.json";
    build(&["build", "--release"]);
    assert!(!p.exists(report_path));
    build(&["build", "--release", "--report"]);
    let first = fs::read_to_string(p.dir.join(report_path)).unwrap();
    let report: serde_json::Value = serde_json::from_str(&first).unwrap();
    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["profile"], "release");
    assert_eq!(report["programs"][0]["name"], "main");
    assert_eq!(report["programs"][0]["dependencies"][0], "reportfixture");
    let package = &report["dependencies"][0];
    assert_eq!(package["provider"], "pkg-config");
    assert_eq!(package["version"], "1.2.3");
    assert!(
        package["metadata"]
            .as_str()
            .unwrap()
            .ends_with("/fixture/pkgconfig/reportfixture.pc")
    );
    assert!(
        report["compilers"]["cpp"]["version"]
            .as_str()
            .is_some_and(|version| !version.is_empty())
    );
    build(&["build", "--release", "--report"]);
    assert_eq!(fs::read_to_string(p.dir.join(report_path)).unwrap(), first);
}

#[test]
fn frozen_build_checks_a_relocated_report_before_compiling() {
    if !have("pkg-config") {
        return;
    }
    let original = Project::temporary("frozen-original");
    let moved = Project::temporary("frozen-moved");
    let source = "src/bin/main.cpp";
    let pc = "fixture/pkgconfig/frozenfixture.pc";
    let package = |version| {
        format!(
            "Name: frozenfixture\nDescription: frozen fixture\nVersion: {version}\nCflags: -I${{pcfiledir}}/../include\n"
        )
    };
    for project in [&original, &moved] {
        project.write(
            source,
            "#include <frozenfixture.h>\nint main() { return VALUE != 42; }\n",
        );
        project.write("fixture/include/frozenfixture.h", "#define VALUE 42\n");
        project.write(pc, &package("1.2.3"));
    }
    let command = |project: &Project| {
        let mut command = Command::new(easypp());
        command
            .args(["build", "--release"])
            .current_dir(&project.dir)
            .env("PKG_CONFIG_PATH", project.dir.join("fixture/pkgconfig"))
            .env_remove("LMOD_CMD")
            .env_remove("LOADEDMODULES");
        command
    };
    let output = command(&original).arg("--report").output().unwrap();
    assert!(output.status.success(), "{}", text(&output));
    fs::copy(
        original.dir.join("build/release/build-report.json"),
        moved.dir.join("expected.json"),
    )
    .unwrap();
    let frozen = || {
        command(&moved)
            .current_dir(moved.dir.join("src/bin"))
            .env("LMOD_CMD", "/missing-lmod")
            .args(["--frozen", "../../expected.json"])
            .output()
            .unwrap()
    };
    let output = frozen();
    assert!(output.status.success(), "{}", text(&output));

    moved.write(source, "#include <frozenfixture.h>\nint main() { # }\n");
    moved.write(pc, &package("1.2.4"));
    let output = frozen();
    let diagnostics = text(&output);
    assert!(!output.status.success(), "{diagnostics}");
    assert!(
        diagnostics.contains("dependencies[0].version differs"),
        "{diagnostics}"
    );
    assert!(!diagnostics.contains("Compiling"), "{diagnostics}");

    moved.write("conanfile.txt", "[requires]\nzlib/1.3.1\n");
    let output = frozen();
    let diagnostics = text(&output);
    assert!(!output.status.success(), "{diagnostics}");
    assert!(
        diagnostics.contains("frozen build: Conan metadata is missing"),
        "{diagnostics}"
    );
    assert!(
        !diagnostics.contains("Installing Conan dependencies"),
        "{diagnostics}"
    );
}

#[test]
fn frozen_tests_check_the_test_build_before_execution() {
    let p = Project::temporary("frozen-tests");
    p.write("src/bin/check.cpp", "int main() { return 0; }\n");
    p.write(
        "src/tests/check.cpp",
        "#include <cstdio>\nint main() { auto *file = std::fopen(\"test-ran\", \"w\"); return file ? std::fclose(file) : 1; }\n",
    );
    p.write("src/tests/other.cpp", "int main() { return 0; }\n");
    p.write("src/tests/fixture.txt", "expected input\n");
    let program_report = "build/release/build-report.json";
    let test_report = "build/release/test-build-report.json";
    p.ok(&["build", "--release", "--report"]);
    assert!(!p.exists(test_report));
    p.ok(&["test", "check", "--release", "--report"]);
    let report = read_json(p.dir.join(test_report));
    assert_eq!(report["tests"].as_array().unwrap().len(), 1);
    assert_eq!(report["tests"][0]["name"], "check");
    assert_eq!(
        report["test_files"]["src/tests/fixture.txt"]
            .as_str()
            .unwrap()
            .len(),
        64
    );
    assert!(p.exists("test-ran"));
    p.remove("test-ran");

    for (filter, reference, diagnostic) in [
        ("check", program_report, "report is missing test_files"),
        ("other", test_report, "tests[0].name differs"),
        ("missing", test_report, "no tests found matching 'missing'"),
    ] {
        let output = p.run(&["test", filter, "--release", "--frozen", reference]);
        let diagnostics = text(&output);
        assert!(!output.status.success(), "{diagnostics}");
        assert!(diagnostics.contains(diagnostic), "{diagnostics}");
        assert!(!diagnostics.contains("Compiling"), "{diagnostics}");
        assert!(!p.exists("test-ran"));
    }

    p.write("src/tests/fixture.txt", "changed input\n");
    let diagnostics = p.fails(&["test", "check", "--release", "--frozen", test_report]);
    assert!(
        diagnostics.contains("test_files.src/tests/fixture.txt differs"),
        "{diagnostics}"
    );
    assert!(!diagnostics.contains("Compiling"), "{diagnostics}");
    assert!(!p.exists("test-ran"));
    p.write("src/tests/fixture.txt", "expected input\n");

    let output = p.ok(&["test", "check", "--release", "--frozen", test_report]);
    assert!(output.contains("1 passed; 0 failed"), "{output}");
    assert!(p.exists("test-ran"));
}

#[test]
fn test_reports_require_a_complete_listing_of_visible_fixtures() {
    use std::os::unix::fs::symlink;
    let p = Project::temporary("incomplete-fixtures");
    p.write("src/tests/check.c", "int main(void) { return 0; }\n");
    symlink("missing", p.dir.join("src/tests/.hidden")).unwrap();
    p.ok(&["test", "--release", "--report"]);
    let report = "build/release/test-build-report.json";
    let saved = fs::read(p.dir.join(report)).unwrap();
    symlink("missing", p.dir.join("src/tests/fixture.txt")).unwrap();
    for args in [&["--report"][..], &["--frozen", report]] {
        let log = p.fails(&[&["test", "--release"][..], args].concat());
        assert!(log.contains("src/tests/fixture.txt"), "{log}");
        assert!(!log.contains("running 1 test"), "{log}");
        assert_eq!(fs::read(p.dir.join(report)).unwrap(), saved);
    }
}

#[test]
fn reported_and_frozen_tests_reject_edits_during_compilation() {
    use std::os::unix::fs::PermissionsExt;
    let p = Project::temporary("test-input-changed");
    p.write(
        "src/tests/check.c",
        "#include <stdio.h>\nint main(void) { return !fopen(\"test-ran\", \"w\"); }\n",
    )
    .write("src/tests/fixture.txt", "original")
    .write(
        "tools/clang",
        r#"#!/bin/sh
clang "$@" || exit 1
case " $* " in
    *" -c src/tests/check.c "*) if test -f edit; then echo changed > src/tests/fixture.txt; fi ;;
esac
"#,
    );
    let compiler = p.dir.join("tools/clang");
    fs::set_permissions(&compiler, fs::Permissions::from_mode(0o755)).unwrap();
    let run = |args: &[&str]| {
        Command::new(easypp())
            .current_dir(&p.dir)
            .env("CC", &compiler)
            .env("CCACHE_DISABLE", "1")
            .args(["test", "--release"])
            .args(args)
            .output()
            .unwrap()
    };
    let report = "build/release/test-build-report.json";
    let first = run(&["--report"]);
    assert!(first.status.success(), "{}", text(&first));
    p.remove("test-ran");
    fs::copy(p.dir.join(report), p.dir.join("expected.json")).unwrap();
    p.write("edit", "");
    for args in [&["--frozen", "expected.json"][..], &["--report"]] {
        p.ok(&["clean"]);
        p.write("src/tests/fixture.txt", "original");
        let output = run(args);
        let log = text(&output);
        assert!(log.contains("Compiling"), "{log}");
        assert!(!output.status.success(), "{log}");
        assert!(log.contains("src/tests/fixture.txt"), "{log}");
        assert!(!p.exists("test-ran") && !p.exists(report));
    }
}

#[test]
fn frozen_tests_require_the_recorded_arguments_and_timeout() {
    let p = Project::temporary("frozen-test-invocation");
    p.write(
        "src/tests/check.cpp",
        "#include <cstdio>\n#include <cstring>\nint main(int argc, char **argv) { if (argc != 2 || std::strcmp(argv[1], \"expected value\")) return 1; auto *file = std::fopen(\"test-ran\", \"w\"); return file ? std::fclose(file) : 1; }\n",
    );
    p.ok(&[
        "test",
        "--release",
        "--report",
        "--timeout",
        "4",
        "--",
        "expected value",
    ]);
    assert!(p.exists("test-ran"));
    p.remove("test-ran");
    let reference = "build/release/test-build-report.json";
    for (timeout, argument, field) in [
        ("5", "expected value", "test_invocation.timeout_seconds"),
        ("4", "different value", "test_invocation.arguments[0]"),
    ] {
        let output = p.fails(&[
            "test",
            "--release",
            "--frozen",
            reference,
            "--timeout",
            timeout,
            "--",
            argument,
        ]);
        assert!(output.contains(&format!("{field} differs")), "{output}");
        assert!(!output.contains("Compiling"), "{output}");
        assert!(!p.exists("test-ran"));
    }

    p.ok(&[
        "test",
        "--release",
        "--frozen",
        reference,
        "--timeout",
        "4",
        "--",
        "expected value",
    ]);
    assert!(p.exists("test-ran"));
}

#[test]
fn test_results_record_setup_and_build_errors() {
    let p = Project::temporary("test-results-errors");
    p.write("src/tests/check.cpp", "int main() { # }\n");
    for (args, path, phase, message) in [
        (
            &[
                "test",
                "--frozen",
                "missing.json",
                "--results",
                "setup.json",
            ][..],
            "setup.json",
            "setup",
            "cannot read frozen build report",
        ),
        (
            &["test", "--release", "--results", "build.json"][..],
            "build.json",
            "build",
            "failed to compile",
        ),
    ] {
        let output = p.fails(args);
        assert!(output.contains(message), "{output}");
        assert!(!output.contains("running 1 test"), "{output}");
        let report = read_json(p.dir.join(path));
        assert_eq!(report["status"], "error");
        assert_eq!(report["passed"], false);
        assert_eq!(report["error"]["phase"], phase);
        assert!(
            report["error"]["message"]
                .as_str()
                .unwrap()
                .contains(message)
        );
        assert_eq!(report["tests"], serde_json::json!([]));

        let markdown = format!("{phase}.md");
        let mut args = args.to_vec();
        *args.last_mut().unwrap() = &markdown;
        p.fails(&args);
        let feedback = fs::read_to_string(p.dir.join(markdown)).unwrap();
        assert!(feedback.contains(&format!("**Error during {phase}**")));
        assert!(
            feedback
                .lines()
                .any(|line| line.starts_with("    ") && line.contains(message))
        );
    }
}

#[test]
fn switching_sdk_prefixes_updates_the_client_abi_without_cleaning() {
    if !have("pkg-config") {
        return;
    }
    let p = Project::temporary("switch-sdk");
    p.write("src/libs/api/api.h", "enum Status { idle, ready };\nint status_size();\n")
        .write(
            "src/libs/api/api.cpp",
            "#include \"api.h\"\n#include <choicesdk/codec.h>\nint status_size() { return sizeof(Status); }\n",
        )
        .write(
            "src/bin/client.cpp",
            r#"#include <api/api.h>
#include <cstdio>
#ifdef SDK_INTERNAL
#error Private definition leaked to the client
#endif
int main() {
    std::puts(sizeof(Status) == 1 ? "small" : "large");
    return status_size() != static_cast<int>(sizeof(Status));
}
"#,
        );
    for (prefix, flag) in [("small", "-fshort-enums"), ("large", "-fno-short-enums")] {
        p.write(&format!("{prefix}/include/choicesdk/codec.h"), "")
            .write(
                &format!("{prefix}/pc/choicesdk.pc"),
                &format!("Name: choicesdk\nDescription: enum ABI\nVersion: 1\nCflags: -I${{pcfiledir}}/../include -DSDK_INTERNAL {flag}\n"),
            );
    }
    for (linkage, dir) in [
        ("static", "build/release"),
        ("shared", "build/shared/release"),
    ] {
        let run = |first: &str, second: &str, args: &[&str]| {
            Command::new(easypp())
                .args(["build", "--release", "--linkage", linkage])
                .args(args)
                .current_dir(&p.dir)
                .env(
                    "PKG_CONFIG_PATH",
                    std::env::join_paths([first, second].map(|sdk| p.dir.join(sdk).join("pc")))
                        .unwrap(),
                )
                .env_remove("LMOD_CMD")
                .output()
                .unwrap()
        };
        let report = format!("{dir}/build-report.json");
        for (first, second, flag) in [
            ("small", "large", "-fshort-enums"),
            ("large", "small", "-fno-short-enums"),
            ("small", "large", "-fshort-enums"),
        ] {
            let build = run(first, second, &["--report"]);
            assert!(build.status.success(), "{}", text(&build));
            let data = read_json(p.dir.join(&report));
            assert!(
                data["dependencies"][0]["metadata"]
                    .as_str()
                    .unwrap()
                    .ends_with(&format!("/{first}/pc/choicesdk.pc"))
            );
            let flags = data["programs"][0]["compile_flags"].as_array().unwrap();
            assert!(flags.iter().any(|f| f == flag), "{flags:?}");
            let client = Command::new(p.dir.join(dir).join("bin/client"))
                .output()
                .unwrap();
            assert!(client.status.success(), "{}", text(&client));
            assert_eq!(String::from_utf8_lossy(&client.stdout).trim(), first);

            let frozen = run(second, first, &["--frozen", &report]);
            let messages = text(&frozen);
            assert!(
                !frozen.status.success() && messages.contains("dependencies[0].metadata differs"),
                "{messages}"
            );
            assert!(!messages.contains("Compiling"), "{messages}");
        }
    }
}
