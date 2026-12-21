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
    let invoke = |action| {
        Command::new(env!("CARGO_BIN_EXE_easypp"))
            .current_dir(root)
            .env("CPPFLAGS", "-Isdk/include")
            .env("LDFLAGS", "-Llink")
            .args([action, "--release"])
            .output()
            .unwrap()
    };
    library("link", 7);
    library("sdk/lib", 7);
    let matched = invoke("build");
    assert!(
        matched.status.success(),
        "{}",
        String::from_utf8_lossy(&matched.stderr)
    );
    library("sdk/lib", 8);
    let mismatch = invoke("build");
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
    let repaired = invoke("build");
    assert!(
        repaired.status.success(),
        "{}",
        String::from_utf8_lossy(&repaired.stderr)
    );
    #[cfg(target_os = "macos")]
    {
        let installed = invoke("install");
        assert!(
            installed.status.success(),
            "{}",
            String::from_utf8_lossy(&installed.stderr)
        );
        let moved = root.join("moved install");
        fs::rename(root.join("install"), &moved).unwrap();
        for dir in ["link", "sdk", "build"] {
            fs::rename(root.join(dir), root.join(format!("old-{dir}"))).unwrap();
        }
        let exe = moved.join("bin/check");
        let dylib = moved.join("lib/libeasyppidentity.8.dylib");
        for binary in [&exe, &dylib] {
            let verify = Command::new("/usr/bin/codesign")
                .arg("--verify")
                .arg(binary)
                .output()
                .unwrap();
            assert!(verify.status.success(), "{verify:?}");
        }
        let out = Command::new(exe)
            .env_remove("DYLD_LIBRARY_PATH")
            .current_dir(root)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }
}

#[cfg(windows)]
#[test]
fn both_catalog_commands_read_the_machine_settings_from_program_data() {
    let workspace = tempfile::tempdir().unwrap();
    let data = workspace.path().join("Program Data");
    let settings = data.join("easypp/easypp.conf");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    // Fail during configuration, before Git or the network is needed.
    fs::write(&settings, "[templates]\nrevision = 'invalid'\n").unwrap();
    for args in [
        &["new", "--list"][..],
        &["new", "--example", "default/cli/hello"],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_easypp"))
            .current_dir(workspace.path())
            .env("ProgramData", &data)
            .env("PATH", "")
            .args(args)
            .output()
            .unwrap();
        let message = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{message}");
        assert!(
            message.contains("templates.revision must be a full Git commit ID"),
            "{message}"
        );
    }
}

#[cfg(windows)]
#[test]
fn moved_install_uses_the_dll_from_the_importing_sdk() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().join("project");
    for dir in ["shadow", "sdk/include", "sdk/lib", "sdk/bin", "src/bin"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    let dll = |source: &str, output: &str, flags: &[&str]| {
        let out = easypp_core::toolchain::host(easypp_core::source::Lang::C)
            .command()
            .current_dir(&root)
            .args(["-shared", source, "-o", output])
            .args(flags)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    fs::write(
        root.join("codec.c"),
        "__declspec(dllexport) int codec(void) { return VALUE; }\n",
    )
    .unwrap();
    dll("codec.c", "shadow/easyppcodec.dll", &["-DVALUE=7"]);
    dll(
        "codec.c",
        "sdk/bin/easyppcodec.dll",
        &["-DVALUE=42", "-Wl,--out-implib,codec.dll.a"],
    );
    fs::write(
        root.join("wrapper.c"),
        "int codec(void); __declspec(dllexport) int answer(void) { return codec(); }\n",
    )
    .unwrap();
    dll(
        "wrapper.c",
        "sdk/bin/easyppwrapper.dll",
        &[
            "codec.dll.a",
            "-Wl,--out-implib,sdk/lib/libeasyppwrapper.dll.a",
        ],
    );
    fs::write(
        root.join("sdk/include/easyppwrapper.h"),
        "int answer(void);\n",
    )
    .unwrap();
    fs::write(
        root.join("src/bin/check.c"),
        "#include <easyppwrapper.h>\nint main(void) { return answer() != 42; }\n",
    )
    .unwrap();

    let mut install = Command::new(env!("CARGO_BIN_EXE_easypp"));
    install
        .current_dir(&root)
        .env("CPPFLAGS", "-Isdk/include")
        .env("LDFLAGS", "-Lshadow -Lsdk/lib")
        .args(["install", "--release"]);
    let installed = install.output().unwrap();
    assert!(
        installed.status.success(),
        "{}",
        String::from_utf8_lossy(&installed.stderr)
    );
    // A bad SDK update must leave the previous installation runnable.
    let manifest = root.join("install/.easypp-installed.json");
    let previous = fs::read(&manifest).unwrap();
    fs::remove_file(root.join("shadow/easyppcodec.dll")).unwrap();
    fs::write(root.join("sdk/bin/easyppcodec.dll"), "invalid DLL").unwrap();
    let failed = install.arg("--override").output().unwrap();
    let log = String::from_utf8_lossy(&failed.stderr);
    assert!(
        !failed.status.success() && log.contains("easyppcodec.dll") && log.contains("PE"),
        "{log}"
    );
    assert_eq!(fs::read(manifest).unwrap(), previous);

    let moved = workspace.path().join("moved install");
    fs::rename(root.join("install"), &moved).unwrap();
    fs::rename(&root, workspace.path().join("old project")).unwrap();
    let out = Command::new(moved.join("bin/check.exe"))
        .current_dir(workspace.path())
        .env_remove("PATH")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
}

#[test]
fn shared_project_libraries_work_for_programs_and_tests() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().join("shared project");
    for dir in ["src/libs/numbers", "src/libs/calc", "src/bin", "src/tests"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    fs::write(
        root.join("src/libs/numbers/numbers.h"),
        "int number(void);\n",
    )
    .unwrap();
    let update = |n| {
        fs::write(root.join("src/libs/numbers/numbers.c"), format!(
            "#include \"numbers.h\"\n#ifdef numbers_EXPORTS\nint number(void) {{ return {n}; }}\n#else\nint number(void) {{ return 0; }}\n#endif\n"
        )).unwrap();
    };
    update(41);
    fs::write(root.join("src/libs/calc/calc.hpp"), "int answer();\n").unwrap();
    fs::write(
        root.join("src/libs/calc/calc.cpp"),
        r#"#include "calc.hpp"
extern "C" {
#include "numbers/numbers.h"
}
#ifdef numbers_EXPORTS
#error private export symbol leaked
#endif
int answer() { return number() + 1; }
"#,
    )
    .unwrap();
    fs::write(
        root.join("src/bin/client.cpp"),
        r#"#include "calc/calc.hpp"
#include <iostream>
#ifdef calc_EXPORTS
#error private export symbol leaked
#endif
int main() { std::cout << answer() << '\n'; }
"#,
    )
    .unwrap();
    fs::write(
        root.join("src/tests/verify.cpp"),
        "#include \"calc/calc.hpp\"\nint main() { return answer() != 42; }\n",
    )
    .unwrap();

    let shared = |cmd| run(&root, &[cmd, "--release", "--linkage", "shared"], true);
    assert_eq!(
        run(&root, &["run", "--release", "--linkage", "static"], true)
            .0
            .trim(),
        "1"
    );
    shared("build");
    let dir = root.join("build/shared/release");
    for name in ["calc", "numbers"] {
        if cfg!(windows) {
            assert!(dir.join(format!("bin/lib{name}.dll")).is_file());
            assert!(dir.join(format!("lib/lib{name}.dll.a")).is_file());
        } else {
            assert!(
                dir.join(format!("lib/lib{name}{}", std::env::consts::DLL_SUFFIX))
                    .is_file()
            );
        }
    }
    let (_, log) = shared("build");
    assert!(
        !log.contains("Linking") && !log.contains("Compiling"),
        "{log}"
    );
    assert_eq!(shared("run").0.trim(), "42");
    shared("test");
    let test = dir.join(format!("tests/verify{}", std::env::consts::EXE_SUFFIX));
    assert!(
        Command::new(&test)
            .current_dir(workspace.path())
            .status()
            .unwrap()
            .success()
    );
    if cfg!(windows) {
        fs::remove_file(dir.join("lib/libnumbers.dll.a")).unwrap();
        fs::remove_file(dir.join("tests/libnumbers.dll")).unwrap();
        shared("test");
        assert!(dir.join("lib/libnumbers.dll.a").is_file());
        assert!(dir.join("tests/libnumbers.dll").is_file());
    }
    update(123);
    assert_eq!(shared("run").0.trim(), "124");
    run(&root, &["export-cmake", "--linkage", "shared"], true);
    let calc = fs::read_to_string(root.join("src/libs/calc/CMakeLists.txt")).unwrap();
    assert!(calc.contains("add_library(calc SHARED"), "{calc}");
    fs::create_dir_all(root.join("data/client")).unwrap();
    fs::write(root.join("data/client/message"), "installed").unwrap();
    let prefix = root.join("install");
    if cfg!(target_os = "linux") {
        run(
            &root,
            &[
                "install",
                "--release",
                "--linkage",
                "shared",
                "--prefix",
                prefix.to_str().unwrap(),
            ],
            true,
        );
    } else {
        shared("install");
    }
    run(&root, &["clean", "--linkage", "shared"], true);
    assert!(!root.join("build/shared").exists());
    assert!(root.join("build/release/lib/libnumbers.a").is_file());

    let moved = workspace
        .path()
        .canonicalize()
        .unwrap()
        .join("moved folder");
    fs::rename(prefix, &moved).unwrap();
    assert!(moved.join("include/calc/calc.hpp").is_file());
    assert!(moved.join("lib/pkgconfig/calc.pc").is_file());
    assert!(!moved.join("tests").exists());
    let config =
        fs::read_to_string(moved.join("lib/cmake/shared_project/shared_projectConfig.cmake"))
            .unwrap();
    if cfg!(windows) {
        assert!(config.contains("IMPORTED_IMPLIB") && config.contains("/bin/libcalc.dll"));
        assert!(moved.join("lib/libcalc.dll.a").is_file());
        assert!(moved.join("bin/libnumbers.dll").is_file());
    } else {
        assert!(config.contains(&format!("/lib/libcalc{}", std::env::consts::DLL_SUFFIX)));
    }
    let run_installed = || {
        let exe = moved.join(format!("bin/client{}", std::env::consts::EXE_SUFFIX));
        let out = Command::new(exe)
            .current_dir(workspace.path())
            .env_remove("PATH")
            .env_remove("LD_LIBRARY_PATH")
            .env_remove("DYLD_LIBRARY_PATH")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    assert_eq!(run_installed(), "124");
    let prefix = moved.to_str().unwrap();
    run(
        &root,
        &["install", "--release", "--prefix", prefix, "--override"],
        true,
    );
    assert_eq!(run_installed(), "1");
    assert!(moved.join("lib/libcalc.a").is_file());
    assert!(!moved.join("bin/libcalc.dll").exists());
    assert!(!moved.join("lib/libcalc.dll.a").exists());
    assert!(
        !moved
            .join(format!("lib/libcalc{}", std::env::consts::DLL_SUFFIX))
            .exists()
    );
    let asset = moved.join("share/client/message");
    assert_eq!(fs::read(&asset).unwrap(), b"installed");
    fs::write(&asset, "local edit").unwrap();
    run(&root, &["uninstall", "--prefix", prefix], true);
    assert!(!moved.join("lib/libcalc.a").exists());
    assert_eq!(fs::read(asset).unwrap(), b"local edit");
}
