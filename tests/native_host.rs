#![cfg(not(miri))]

use std::fs;
use std::path::Path;
use std::process::Command;

fn run(root: &Path, args: &[&str], success: bool) -> (String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_easypp"))
        .current_dir(root)
        .env_remove("EASYPP_NATIVE_GREETING")
        .args(args)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(
        output.status.success(),
        success,
        "easypp {args:?} exited {}\n{stdout}{stderr}",
        output.status
    );
    (stdout, stderr)
}

#[test]
fn creates_builds_runs_tests_and_cleans_a_native_project() {
    let workspace = tempfile::tempdir().unwrap();
    run(workspace.path(), &["new", "native project"], true);
    let root = workspace.path().join("native project");
    fs::write(
        root.join(".env"),
        "EASYPP_NATIVE_GREETING=\"Hello from C\"\n",
    )
    .unwrap();
    fs::write(
        root.join("src/bin/native_c.c"),
        "#include <stdio.h>\n#include <stdlib.h>\nint main(void) { const char *greeting = getenv(\"EASYPP_NATIVE_GREETING\"); if (!greeting) return 1; puts(greeting); return 0; }\n",
    )
    .unwrap();

    run(&root, &["build"], true);
    let (_, second_build) = run(&root, &["build"], true);
    assert!(!second_build.contains("Compiling"), "{second_build}");
    let (stdout, _) = run(&root, &["run", "hello", "--", "learner"], true);
    assert!(stdout.contains("Hello, learner!"), "{stdout}");
    let (stdout, _) = run(&root, &["run", "native_c"], true);
    assert!(stdout.contains("Hello from C"), "{stdout}");

    run(&root, &["test", "--results", "results.json"], true);
    let results: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("results.json")).unwrap()).unwrap();
    assert_eq!(results["tests"][0]["outcome"], "passed");

    fs::write(
        root.join("src/tests/failure.c"),
        "#include <stdio.h>\nint main(void) { fputs(\"failed on purpose\", stderr); return 42; }\n",
    )
    .unwrap();
    let (_, stderr) = run(&root, &["test", "--results", "failure.json"], false);
    assert!(stderr.contains("failed on purpose"), "{stderr}");
    let results: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("failure.json")).unwrap()).unwrap();
    assert_eq!(results["tests"][0]["exit_code"], 42);

    fs::write(
        root.join("src/tests/timeout.c"),
        "int main(void) { for (;;) {} }\n",
    )
    .unwrap();
    run(
        &root,
        &[
            "test",
            "timeout",
            "--timeout",
            "1",
            "--results",
            "timeout.json",
        ],
        false,
    );
    let results: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("timeout.json")).unwrap()).unwrap();
    assert_eq!(results["tests"][0]["outcome"], "timed_out");

    assert!(root.join("compile_commands.json").is_file());
    run(&root, &["clean"], true);
    assert!(!root.join("build").exists());
    run(&root, &["build", "--release"], true);
}

#[test]
fn rejects_a_different_shared_library_from_the_linker_search_path() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    for dir in ["sdk/include", "sdk/lib", "link", "src/bin"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    fs::write(
        root.join("sdk/include/easyppidentity.h"),
        "int sdk_value(void);\n",
    )
    .unwrap();
    fs::write(
        root.join("value.c"),
        "#ifdef _WIN32\n__declspec(dllexport)\n#endif\nint sdk_value(void) { return 42; }\n",
    )
    .unwrap();
    fs::write(
        root.join("src/bin/check.c"),
        "#include <easyppidentity.h>\nint main(void) { return sdk_value() != 42; }\n",
    )
    .unwrap();

    let library = |dir: &str, abi| {
        let mut cmd = easypp_core::toolchain::host(easypp_core::source::Lang::C).command();
        cmd.current_dir(root).arg("value.c");
        if cfg!(target_os = "macos") {
            cmd.args([
                "-dynamiclib",
                &format!("-Wl,-install_name,@rpath/libeasyppidentity.{abi}.dylib"),
                "-o",
                &format!("{dir}/libeasyppidentity.dylib"),
            ]);
        } else if cfg!(windows) {
            cmd.args([
                "-shared",
                &format!("-Wl,--out-implib,{dir}/libeasyppidentity.dll.a"),
                "-o",
                &format!("{dir}/easyppidentity-{abi}.dll"),
            ]);
        } else {
            cmd.args([
                "-shared",
                "-fPIC",
                &format!("-Wl,-soname,libeasyppidentity.so.{abi}"),
                "-o",
                &format!("{dir}/libeasyppidentity.so"),
            ]);
        }
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    let build = || {
        Command::new(env!("CARGO_BIN_EXE_easypp"))
            .current_dir(root)
            .env("CPPFLAGS", "-Isdk/include")
            .env("LDFLAGS", "-Llink")
            .args(["build", "--release"])
            .output()
            .unwrap()
    };
    library("link", 7);
    library("sdk/lib", 7);
    let matched = build();
    assert!(
        matched.status.success(),
        "{}",
        String::from_utf8_lossy(&matched.stderr)
    );
    library("sdk/lib", 8);
    let mismatch = build();
    let log = String::from_utf8_lossy(&mismatch.stderr);
    assert!(
        !mismatch.status.success() && log.contains("Shared library mismatch"),
        "{log}"
    );
    for abi in ["7", "8"] {
        assert!(
            log.contains(&format!("easyppidentity-{abi}.dll"))
                || log.contains(&format!("easyppidentity.{abi}.dylib"))
                || log.contains(&format!("easyppidentity.so.{abi}")),
            "{log}"
        );
    }
    library("link", 8);
    let repaired = build();
    assert!(
        repaired.status.success(),
        "{}",
        String::from_utf8_lossy(&repaired.stderr)
    );
}
