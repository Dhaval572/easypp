use super::support::*;
use easypp_core::cross;

#[test]
fn info_discovers_platform_targets_before_building() {
    let p = Project::temporary("platform-info");
    p.write(
        "src/firmware/demo/board.toml",
        "triple = 'demo-none-eabi'\noutputs = ['hex']\n",
    )
    .write("src/firmware/.hidden/board.toml", "invalid")
    .write(
        "easypp/generate.py",
        "raise RuntimeError('info ran the hook')",
    );
    let output = Command::new(easypp())
        .current_dir(&p.dir)
        .env("PATH", "")
        .arg("info")
        .output()
        .unwrap();
    let info = text(&output);
    assert!(output.status.success(), "{info}");
    assert!(
        info.contains("demo-none-eabi") && info.contains("firmware.elf, firmware.hex"),
        "{info}"
    );
    assert!(
        !info.contains("executables:") && !p.exists("build"),
        "{info}"
    );

    let entry = r#"module_init(start); module_exit(stop); MODULE_LICENSE("GPL");"#;
    p.write("src/kernel-module/sample/entry.c", entry)
        .write("src/kernel-module/standalone.c", entry)
        .write("src/kernel-module/generated/.keep", "")
        .write("src/kernel-module/helper.c", &format!("/* {entry} */"))
        .write("src/bin/client.c", "int main(void) {}");
    let info = p.ok(&["info", "--no-cache"]);
    for target in ["sample.ko", "standalone.ko", "client", "firmware.hex"] {
        assert!(info.contains(target), "missing {target}: {info}");
    }
    assert!(
        info.contains("generated sources omitted") && !info.contains("generated.ko"),
        "{info}"
    );
    assert!(!info.contains("helper.ko") && !p.exists("build"), "{info}");
}

#[test]
fn excluded_platform_components_do_not_enter_discovery_or_the_build() {
    let p = Project::temporary("platform-exclusions");
    let entry = r#"module_init(start); module_exit(stop); MODULE_LICENSE("GPL");"#;
    p.write("src/bin/client.c", "int main(void) { return 0; }\n")
        .write("src/firmware/skipped/board.toml", "invalid board\n")
        .write("src/kernel-module/old.c", entry)
        .write("src/kernel-module/disabled/main.c", entry)
        .write("easypp.conf", r#"exclude = ["src/firmware/skipped", "src/kernel-module/old.c", "src/kernel-module/disabled", "src/kernel-module/demo/alt.c"]"#);
    let info = p.ok(&["info"]);
    assert!(
        info.contains("client") && !info.contains(".ko") && !info.contains("skipped"),
        "{info}"
    );
    p.ok(&["info", "--check"]);
    p.ok(&["build"]);
    assert!(
        p.fails(&["build", "--board", "skipped"])
            .contains("excluded")
    );
    p.write(
        "src/firmware/active/board.toml",
        "triple = 'arm-none-eabi'\n",
    )
    .write("src/kernel-module/demo/entry.c", entry)
    .write("src/kernel-module/demo/alt.c", entry);
    let info = p.ok(&["info"]);
    assert!(
        info.contains("active") && info.contains("demo.ko") && !info.contains("skipped"),
        "{info}"
    );
}

#[test]
fn info_checks_board_tools_without_requiring_a_host_linker_or_runner() {
    let p = Project::temporary("check-board-tools");
    p.write("src/firmware/demo/main.c", "int main(void) {}");
    let board = "src/firmware/demo/board.toml";
    let config = "toolchain = 'clang'\ntriple = 'arm-none-eabi'\nstartup = 'driver'\nrun = {command = ['missing-test-flasher']}\n";
    p.write(
        board,
        &format!("{config}ldflags = ['-lm', 'sdk/runtime.a']\n"),
    );
    let missing = p.fails(&["info", "--check"]);
    assert!(
        missing.contains("Missing linker input") && missing.contains("sdk/runtime.a"),
        "{missing}"
    );
    p.write("sdk/runtime.a", "");
    let checked = p.ok(&["info", "--check"]);
    assert!(
        checked.contains("arm-none-eabi") && !checked.contains("C++23"),
        "{checked}"
    );
    assert!(
        p.fails(&["info", "--board", "demo"])
            .contains("missing-test-flasher")
    );

    p.write(
        board,
        "toolchain = 'clang'\ntriple = 'unavailable-arch-none'\nstartup = 'driver'\n",
    );
    for args in [&["info", "--check"][..], &["info", "--board", "demo"]] {
        let missing = p.fails(args);
        assert!(
            missing.contains("Clang target unavailable-arch-none check failed"),
            "{missing}"
        );
    }

    p.write(board, "toolchain = 'clang'\ntriple = 'arm-none-eabi'\nstartup = 'external'\nlinker_script = 'missing.ld'\n");
    let missing = p.fails(&["info", "--check"]);
    assert!(
        missing.contains("missing.ld") && !missing.contains("Ready"),
        "{missing}"
    );
    p.write("src/bin/client.c", "int main(void) {}");
    let mixed = p.fails(&["info", "--check"]);
    assert!(
        mixed.contains("missing.ld") && mixed.contains("C++23"),
        "{mixed}"
    );
    assert!(!p.exists("build"));
}

#[test]
fn info_checks_the_selected_kernel_tree_without_building() {
    let p = Project::temporary("check-kernel-tree");
    p.write(
        "src/kernel-module/demo.c",
        r#"module_init(a); module_exit(b); MODULE_LICENSE("GPL");"#,
    )
    .write("kernel/Makefile", "$(error should not run make)\n")
    .write("kernel/include/config/kernel.release", "6.12.0\n");
    let config = "kernel/include/config/auto.conf";
    let args = [
        "info",
        "--check",
        "--target",
        "aarch64-linux-gnu",
        "--kernel-build",
        "kernel",
    ];
    p.write(config, "CONFIG_X86_64=y\n");
    assert!(
        p.fails(&args)
            .contains("not configured for aarch64-linux-gnu")
    );
    p.write(config, "CONFIG_ARM64=y\nCONFIG_CC_IS_CLANG=y\n");
    let checked = p.ok(&args);
    assert!(
        checked.contains("Kernel") && checked.contains("make") && !checked.contains("C++23"),
        "{checked}"
    );
    assert!(!p.exists("build"));
}

fn have_arm64_qemu() -> bool {
    have("aarch64-linux-gnu-g++")
        && Path::new("/usr/aarch64-linux-gnu").is_dir()
        && (have("qemu-aarch64") || have("qemu-aarch64-static"))
}

#[test]
fn arm64_linux_build_run_and_tests_use_qemu() {
    if !have_arm64_qemu() {
        return;
    }
    let p = Project::new("qemu-arm64");
    p.remove("src");
    p.write("src/libs/sum/sum.h", "#pragma once\n#ifdef __cplusplus\nextern \"C\" {\n#endif\nint sum(int left, int right);\n#ifdef __cplusplus\n}\n#endif\n");
    p.write(
        "src/libs/sum/sum.c",
        "#include \"sum.h\"\nint sum(int left, int right) { return left + right; }\n",
    );
    p.write(
        "src/bin/check.cpp",
        r#"
#include "sum/sum.h"
#include <iostream>
#include <string_view>
int main(int argc, char** argv) {
    if (argc != 2 || std::string_view(argv[1]) != "passed through") return 1;
#ifdef __aarch64__
    std::cout << "ARM64 " << sum(19, 23) << '\n';
#else
    std::cout << "host " << sum(19, 23) << '\n';
#endif
}
"#,
    );
    p.write("src/tests/target_test.cpp", "#include \"sum/sum.h\"\nint main() {\n#ifdef __aarch64__\nreturn sum(19, 23) != 42;\n#else\nreturn 1;\n#endif\n}\n");
    assert!(
        p.ok(&["info", "--check", "--target", "aarch64-linux-gnu"])
            .contains("qemu-aarch64")
    );
    assert!(!p.exists("build"));
    assert!(
        p.ok(&[
            "run",
            "--target",
            "aarch64-linux-gnu",
            "--",
            "passed through"
        ])
        .contains("ARM64 42")
    );
    let built = p.ok(&["build", "--target", "aarch64-linux-gnu", "--tests"]);
    assert!(built.contains("Compiling"), "{built}");
    assert!(!built.contains("running 1 test"), "{built}");
    assert!(
        p.ok(&["test", "--target", "aarch64-linux-gnu"])
            .contains("1 passed")
    );
    assert!(
        !p.ok(&["build", "--target", "aarch64-linux-gnu"])
            .contains("Compiling")
    );
    let native = if std::env::consts::ARCH == "aarch64" {
        "ARM64 42"
    } else {
        "host 42"
    };
    assert!(p.ok(&["run", "--", "passed through"]).contains(native));
    assert!(
        p.ok(&[
            "run",
            "--target",
            "aarch64-linux-gnu",
            "--",
            "passed through"
        ])
        .contains("ARM64 42")
    );
    p.ok(&["clean", "--target", "aarch64-linux-gnu"]);
    assert!(p.exists("build/debug/bin/check"));
}

#[test]
fn qemu_cpp_example_runs_and_passes_its_test_on_arm64() {
    if !have_arm64_qemu() {
        return;
    }
    let example = example_path("systems/qemu/qemu-cpp");
    let project = Project::copy_example(&example);
    assert!(
        project
            .ok(&["run", "--target", "aarch64-linux-gnu"])
            .contains("ARM64 checksum: 42")
    );
    assert!(
        project
            .ok(&["test", "--target", "aarch64-linux-gnu"])
            .contains("1 passed")
    );
    assert!(
        project
            .ok(&[
                "run",
                "--target",
                "aarch64-linux-gnu",
                "--linkage",
                "shared"
            ])
            .contains("ARM64 checksum: 42")
    );
    assert!(
        project
            .ok(&[
                "test",
                "--target",
                "aarch64-linux-gnu",
                "--linkage",
                "shared"
            ])
            .contains("1 passed")
    );
}

#[test]
fn arm64_package_runs_from_the_staged_files() {
    if !have_arm64_qemu() {
        return;
    }
    let example = example_path("systems/qemu/qemu-cpp");
    let project = Project::copy_example(&example);
    let install = || {
        let mut command = Command::new(easypp());
        command.current_dir(&project.dir).args([
            "install",
            "--target",
            "aarch64-linux-gnu",
            "--release",
            "--linkage",
            "shared",
        ]);
        command
    };

    let host_prefix = project.dir.join("host-prefix");
    let rejected = install()
        .env_remove("DESTDIR")
        .arg("--prefix")
        .arg(&host_prefix)
        .output()
        .unwrap();
    assert!(!rejected.status.success());
    assert!(
        text(&rejected).contains("set DESTDIR"),
        "{}",
        text(&rejected)
    );
    assert!(!host_prefix.exists());
    assert!(!project.exists("build"));

    let stage = project.dir.join("package-root");
    let staged = install()
        .env("DESTDIR", &stage)
        .args(["--prefix", "/usr"])
        .output()
        .unwrap();
    assert!(staged.status.success(), "{}", text(&staged));
    let prefix = stage.join("usr");
    let executable = prefix.join("bin/checksum");
    let library = prefix.join("lib/libchecksum.so");
    assert!(prefix.join("include/checksum/checksum.hpp").is_file());
    for artifact in [&executable, &library] {
        let header = fs::read(artifact).unwrap();
        assert_eq!(&header[..4], b"\x7fELF", "{}", artifact.display());
        assert_eq!(
            &header[18..20],
            &[183, 0],
            "expected AArch64: {}",
            artifact.display()
        );
    }

    project.remove("build");
    let target = cross::Target::new("aarch64-linux-gnu".into(), None, false).unwrap();
    let output = cross::command(Some(&target), &executable)
        .unwrap()
        .current_dir(&prefix)
        .env_remove("LD_LIBRARY_PATH")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output));
    assert_eq!(output.stdout, b"ARM64 checksum: 42\n");
}

#[test]
fn kernel_tests_reject_portable_runner_options_before_building() {
    let p = Project::new("kernel-test-options");
    for args in [
        &["--kernel-build", ".", "test", "--results", "results.json"][..],
        &["test", "--kernel-build", ".", "--backend", "reframe"],
        &["test", "--kernel-build", ".", "filter"],
        &["test", "--kernel-build", ".", "--", "arg"],
    ] {
        let out = p.fails(&[&["--target", "aarch64-linux-gnu"][..], args].concat());
        assert!(out.contains("QEMU module test"), "{out}");
    }
    assert!(
        p.fails(&["test", "--program", "roll"])
            .contains("--kernel-build")
    );
    p.fails(&["kernel-test", "--help"]);
    assert!(!p.exists("build") && !p.exists("results.json"));
}

#[test]
fn target_options_are_validated_across_the_subcommand_boundary() {
    let p = Project::temporary("global-target-options");
    p.write("src/tests/check.c", "int main(void) { return 0; }\n");
    let target = ["--target", "aarch64-linux-gnu"];
    let sysroot = ["--sysroot", "."];
    let list = ["test", "--list"];
    for (before, after) in [(target, sysroot), (sysroot, target)] {
        let out = p.ok(&[before, list, after].concat());
        assert!(out.contains("check"), "{out}");
    }
    let board = ["--board", "mps2-an385"];
    for flags in [
        &["--jobs", "2"][..],
        &["--release"],
        &["--linkage", "shared"],
        &["--no-cache"],
        &["--no-sanitize"],
    ] {
        let out = p.fails(&[flags, &["info"], &board].concat());
        assert!(
            out.contains("does not apply to easypp info --board"),
            "{out}"
        );
    }
    let out = p.fails(&[&board[..], &["info", "--explain"]].concat());
    assert!(
        out.contains("--explain does not apply to easypp info --board"),
        "{out}"
    );
    for (before, after) in [(target, board), (board, target)] {
        let out = p.fails(&[before, list, after].concat());
        assert!(out.contains("--board") && out.contains("--target"), "{out}");
    }
    for option in ["--sysroot", "--kernel-build"] {
        assert!(
            p.fails(&["test", "--list", option, "."])
                .contains("--target")
        );
    }
    for args in [
        &["--board", "demo", "test", "--list"][..],
        &["uninstall", "--board", "demo", "--prefix", "/nonexistent"],
        &["jobs", "clean", "--dry-run", "--board", "demo"],
    ] {
        assert!(p.fails(args).contains("--board"));
    }
    let out = p.fails(&[target, ["jobs", "clean"]].concat());
    assert!(
        out.contains("--target") && out.contains("jobs clean"),
        "{out}"
    );
    assert!(!p.exists("build"));
}

#[test]
fn clean_only_removes_the_selected_target_sdk() {
    let p = Project::temporary("clean-sdk");
    p.write("src/libs/num/num.c", "int number(void) { return 12; }\n")
        .write("first/.keep", "")
        .write("second/.keep", "")
        .write("build/debug/keep", "");
    let triple = "aarch64-linux-gnu";
    let build = |sdk| p.ok(&["build", "--libs", "--target", triple, "--sysroot", sdk]);
    build("first");
    build("second");
    p.ok(&["--sysroot", "first", "clean", "--target", triple]);
    assert!(p.exists("build/debug/keep"));
    assert!(!build("second").contains("Compiling"));
    assert!(build("first").contains("Compiling"));
}

#[test]
fn clean_rejects_board_selection_before_removing_outputs() {
    let p = Project::new("clean-board");
    p.write("build/debug/bin/host-program", "existing build");
    let out = p.fails(&["clean", "--board", "mps2-an385"]);
    assert!(
        out.contains("--board does not apply to easypp clean"),
        "{out}"
    );
    assert!(p.exists("build/debug/bin/host-program"));
}

#[test]
fn explicit_kernel_build_requires_a_module_and_a_full_build() {
    let p = Project::temporary("explicit-kernel");
    p.write("src/libs/num/num.c", "int number(void) { return 12; }\n");
    let kernel = ["--target", "aarch64-linux-gnu", "--kernel-build", "."];
    for command in ["build", "test"] {
        let out = p.fails(&[&kernel[..], &[command]].concat());
        assert!(out.contains("src/kernel-module"), "{out}");
    }
    p.write("src/kernel-module/helpers.h", "/* No entry point. */\n");
    for only in ["--libs", "--tests", "--binaries"] {
        let out = p.fails(&[&["build", only][..], &kernel].concat());
        assert!(out.contains("--kernel-build cannot be combined"), "{out}");
    }
    assert!(!p.exists("build"));
    let out = p.fails(&[&["build"][..], &kernel].concat());
    assert!(out.contains("no kernel modules found"), "{out}");
    p.ok(&["build", "--libs"]);
}

#[test]
fn kernel_build_checks_paths_before_running_make() {
    let p = Project::temporary("kernel-paths");
    p.write(
        "src/kernel-module/sample.c",
        "module_init(start); module_exit(stop); MODULE_LICENSE(\"GPL\");",
    );
    p.write("kernel tree/include/config/auto.conf", "CONFIG_ARM64=y\n");
    p.write("kernel tree/include/config/kernel.release", "6.12.0\n");
    let kernel = p.dir.join("kernel tree");
    let sysroot = p.dir.to_str().unwrap();
    let output = p.fails(&[
        "build",
        "--target",
        "aarch64-linux-gnu",
        "--kernel-build",
        kernel.to_str().unwrap(),
        "--sysroot",
        sysroot,
    ]);
    assert!(
        output.contains("Kbuild cannot safely use directory") && output.contains("kernel tree"),
        "{output}"
    );
    assert!(!p.exists("build"));
}

#[test]
fn kernel_build_rejects_a_linked_staging_parent() {
    let p = Project::temporary("linked-kbuild");
    let outside = tempfile::tempdir().unwrap();
    p.write(
        "src/kernel-module/sample.c",
        "module_init(start); module_exit(stop); MODULE_LICENSE(\"GPL\");",
    );
    p.write("kernel/include/config/auto.conf", "CONFIG_ARM64=y\n");
    p.write("kernel/include/config/kernel.release", "6.12.0\n");
    std::os::unix::fs::symlink(outside.path(), p.dir.join("build")).unwrap();
    let output = Command::new(easypp())
        .args(["build", "--target", "aarch64-linux-gnu", "--kernel-build"])
        .arg(p.dir.join("kernel"))
        .arg("--sysroot")
        .arg(&p.dir)
        .current_dir(&p.dir)
        .output()
        .unwrap();
    assert!(!output.status.success() && text(&output).contains("cannot prepare"));
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
}

#[test]
fn kernel_build_replaces_incomplete_kbuild_outputs() {
    use std::os::unix::fs::PermissionsExt;

    let p = Project::temporary("kernel-recovery");
    p.write(
        "src/kernel-module/sample.c",
        "module_init(start); module_exit(stop); MODULE_LICENSE(\"GPL\");",
    );
    p.write("kernel/include/config/auto.conf", "CONFIG_ARM64=y\n");
    p.write("kernel/include/config/kernel.release", "6.12.0\n");
    p.write(
        "tools/make",
        r#"#!/bin/sh
set -eu
for arg do
    case "$arg" in M=*) stage=${arg#M=} ;; esac
done
if [ "$FAIL_KBUILD" = 1 ]; then
    : >"$stage/incomplete.o"
    exit 1
fi
[ ! -e "$stage/incomplete.o" ]
printf '%s' "$stage" > kernel-stage
if [ -f link-module ]; then
    ln -sf sources/sample.c "$stage/sample.ko"
    exit 0
fi
: >"$stage/sample.ko"
printf 'built\n' >>"$stage/reused"
cp "$stage/reused" kernel-build-calls
"#,
    );
    fs::set_permissions(p.dir.join("tools/make"), fs::Permissions::from_mode(0o755)).unwrap();
    let original_path = std::env::var_os("PATH").unwrap();
    let path = std::env::join_paths(
        std::iter::once(p.dir.join("tools")).chain(std::env::split_paths(&original_path)),
    )
    .unwrap();
    let build = |fail| {
        Command::new(easypp())
            .args(["build", "--target", "aarch64-linux-gnu", "--kernel-build"])
            .arg(p.dir.join("kernel"))
            .arg("--sysroot")
            .arg(&p.dir)
            .current_dir(&p.dir)
            .env("PATH", &path)
            .env("FAIL_KBUILD", if fail { "1" } else { "0" })
            .output()
            .unwrap()
    };
    let failed = build(true);
    assert!(!failed.status.success() && text(&failed).contains("Kbuild failed"));
    for _ in 0..2 {
        let recovered = build(false);
        assert!(recovered.status.success(), "{}", text(&recovered));
    }
    assert_eq!(
        fs::read_to_string(p.dir.join("kernel-build-calls")).unwrap(),
        "built\nbuilt\n"
    );
    let stage = PathBuf::from(fs::read_to_string(p.dir.join("kernel-stage")).unwrap());
    for file in ["Kbuild", "sources/sample.c"] {
        let path = stage.join(file);
        let original = fs::read(&path).unwrap();
        fs::write(&path, "incomplete staged input").unwrap();
        let recovered = build(false);
        assert!(recovered.status.success(), "{}", text(&recovered));
        assert_eq!(fs::read(path).unwrap(), original, "{file}");
    }
    p.write("link-module", "");
    let linked = build(false);
    assert!(!linked.status.success() && text(&linked).contains("Kbuild did not produce"));
}

#[test]
fn firmware_runs_cpp_constructors_and_allows_custom_startup() {
    if ![
        "arm-none-eabi-gcc",
        "arm-none-eabi-g++",
        "qemu-system-arm",
        "timeout",
    ]
    .into_iter()
    .all(have)
    {
        return;
    }
    let example = example_path("embedded/arm/firmware-ticker");
    let project = Project::copy_example(&example);
    let run_qemu = || {
        let out = Command::new("timeout")
            .args(["5s", easypp(), "run", "--board", "mps2-an385"])
            .current_dir(&project.dir)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(124), "{}", text(&out));
        text(&out)
    };
    project.ok(&["build", "--board", "mps2-an385"]);
    let first = run_qemu();
    assert!(
        first.contains("startup checks passed") && first.contains("tick\r\n"),
        "{first}"
    );

    project.write(
        "src/firmware/mps2-an385/startup/reset.s",
        r#"
        .syntax unified
        .thumb
        .section .isr_vector,"a",%progbits
        .word __stack_top, Reset_Handler
        .text
        .global Reset_Handler
        .thumb_func
    Reset_Handler:
        movs r0, #42
        bl main
    1:  wfi
        b 1b
    "#,
    );
    project.write(
        "src/firmware/mps2-an385/main.cpp",
        r#"
        #include "registers.hpp"
        int main(unsigned marker) {
            register_at(uart0::baud_divider) = 217;
            register_at(uart0::control) = uart0::tx_enable;
            register_at(uart0::data) = marker == 42 ? 'Y' : 'N';
            return 0;
        }
    "#,
    );
    project.ok(&["build"]);
    assert!(run_qemu().starts_with('Y'));
}

#[test]
fn project_boards_extend_built_in_boards_and_run_custom_commands() {
    if ![
        "arm-none-eabi-gcc",
        "arm-none-eabi-objcopy",
        "qemu-system-arm",
        "timeout",
    ]
    .into_iter()
    .all(have)
    {
        return;
    }
    let p = Project::temporary("student-board");
    let firmware = r#"
#define UART0 0x40004000u
#define REG(offset) (*(volatile unsigned *)(UART0 + (offset)))
int main(void) {
    REG(0x10) = 16;
    REG(0x08) = 1;
    for (const char *s = "student board\n"; *s; ++s) REG(0) = *s;
    return 0;
}
"#;
    p.write("src/firmware/student/main.c", firmware);
    p.write(
        "src/firmware/student/board.toml",
        "extends = \"mps2-an385\"\ndescription = \"Course board\"\noutputs = [\"bin\"]\n",
    );
    let doctor = p.ok(&["info", "--board", "student"]);
    assert!(
        doctor.contains("extends:    mps2-an385")
            && doctor.contains("triple:     arm-none-eabi")
            && doctor.contains("linker:     built-in default"),
        "{doctor}"
    );
    let out = Command::new("timeout")
        .args(["5s", easypp(), "run", "--board", "student"])
        .current_dir(&p.dir)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(124), "{}", text(&out));
    assert!(text(&out).contains("student board"), "{}", text(&out));
    assert!(p.exists("build/firmware/student/debug/firmware.bin"));

    p.write(
        "src/firmware/student/board.toml",
        "extends = \"mps2-an385\"\noutputs = [\"bin\"]\nrun = { command = [\"sh\", \"-c\", \"test -s \\\"$0\\\" && echo flashed $0\", \"{bin}\"] }\n",
    );
    let flashed = p.ok(&["run", "--board", "student"]);
    assert!(
        flashed.contains("flashed") && flashed.contains("firmware.bin"),
        "{flashed}"
    );

    p.write(
        "src/firmware/student/board.toml",
        "extends = \"mps2-an385\"\nrun = { command = [\"true\", \"{hex}\"] }\n",
    );
    let missing = p.fails(&["run", "--board", "student"]);
    assert!(missing.contains("add outputs = [\"hex\"]"), "{missing}");

    p.write(
        "src/firmware/student/board.toml",
        "triple = \"arm-none-eabi\"\ncflags = [\"-mcpu=cortex-m4\", \"-mthumb\"]\n",
    );
    let bare = p.fails(&["build", "--board", "student"]);
    assert!(bare.contains("has no default startup code"), "{bare}");
    let unknown = p.fails(&["build", "--board", "nope"]);
    assert!(
        unknown.contains("unknown firmware board 'nope'") && unknown.contains("board.toml"),
        "{unknown}"
    );
}

#[cfg(unix)]
#[test]
fn cross_sdk_discovery_and_override() {
    use std::os::unix::fs::PermissionsExt;
    let p = Project::temporary("compiler-sdk");
    p.write("src/bin/demo.c", "int main(void) { return 0; }\n")
        .write("resource/include/stddef.h", "")
        .write("resource/lib/.keep", "")
        .write(
            "driver",
            r#"#!/bin/sh
echo "$*" >> driver.log
case "$*" in
  "--target=aarch64-linux-customabi -print-resource-dir") echo "$PWD/resource";;
  "--target=aarch64-linux-customabi -print-sysroot") test -d sdk && echo "$PWD/sdk";;
esac
"#,
        );
    let driver = p.dir.join("driver");
    fs::set_permissions(&driver, fs::Permissions::from_mode(0o755)).unwrap();
    let info = |args: &[&str]| {
        p.write("driver.log", "");
        let out = Command::new(easypp())
            .current_dir(&p.dir)
            .env("CC", &driver)
            .env("CXX", &driver)
            .args(["info", "--target", "aarch64-linux-customabi"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
        (
            text(&out),
            fs::read_to_string(p.dir.join("driver.log")).unwrap(),
        )
    };
    let (out, log) = info(&[]);
    assert!(out.contains("No external sysroot"), "{out}");
    assert!(!log.contains("--sysroot="), "{log}");
    p.write("resource/include/stdlib.h", "");
    let (out, log) = info(&[]);
    assert!(out.contains("/resource)"), "{out}");
    assert!(
        log.contains(&format!("--sysroot={}/resource", p.dir.display())),
        "{log}"
    );
    p.write("sdk/.keep", "");
    assert!(info(&[]).0.contains("/sdk)"));
    let (out, log) = info(&["--sysroot", "resource"]);
    assert!(out.contains("/resource)"), "{out}");
    assert!(!log.contains("-print-sysroot"), "{log}");
}

#[test]
fn matching_gnu_cross_drivers_select_the_target_themselves() {
    if !have_arm64_qemu() || !have("aarch64-linux-gnu-gcc") {
        return;
    }
    let p = Project::temporary("gnu-cross");
    p.write("src/bin/demo/a.c", "int answer(void) { return 42; }\n")
        .write(
            "src/bin/demo/b.cpp",
            "extern \"C\" int answer();\nint main() { return answer() != 42; }\n",
        );
    let out = Command::new(easypp())
        .current_dir(&p.dir)
        .env("CC", "aarch64-linux-gnu-gcc")
        .env("CXX", "aarch64-linux-gnu-g++")
        .args(["run", "--target", "aarch64-linux-gnu"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
}

#[test]
fn firmware_and_userspace_share_generator_jobs() {
    if !have("arm-none-eabi-gcc") || !have("python3") {
        return;
    }
    let p = Project::temporary("firmware-generator");
    p.write("src/firmware/demo/board.toml", "extends = \"mps2-an385\"\nrun = { command = [\"true\", \"{elf}\"] }\n")
        .write("src/firmware/demo/main.c", "#include \"board.h\"\n#include <message/value.h>\nint APP(void) { return value() + board(); }\n")
        .write("src/libs/message/base.h", "#pragma once\n")
        .write("src/bin/demo.c", "#include \"host.h\"\nint main(void) { return HOST; }\n")
        .write("input", "42")
        .write("easypp/generate.py", r##"import json, sys
from pathlib import Path
if sys.argv[1] == "plan":
    print("planning", file=sys.stderr)
    print(json.dumps([
        dict(name="board", component="src/firmware/demo", outputs=["board.h", "board.c"]),
        dict(name="library", component="src/libs/message", inputs=["input"], outputs=["value.h", "value.c"]),
        dict(name="host", component="src/bin/demo.c", outputs=["host.h"])]))
else:
    job, out = sys.argv[2], Path(sys.argv[3])
    if job == "host":
        (out/"host.h").write_text("#define HOST 0\n")
    else:
        f = "board" if job == "board" else "value"
        (out/(f+".h")).write_text(f"int {f}(void);\n")
        (out/(f+".c")).write_text("int "+f+"(void) { return "+(Path("input").read_text() if job == "library" else "0")+"; }\n")
"##);
    p.write("src/firmware/demo/ignored.c", "#error excluded source\n")
        .write("src/firmware/other/board.toml", "invalid board\n")
        .write(
            "easypp.conf",
            r#"exclude = ["src/firmware/demo/ignored.c", "src/firmware/other"]
[[compile]]
path = "src/firmware/demo/main.c"
flags = ["-DAPP=main"]
[environment.lab]
"#,
        );
    let first = p.ok(&["run", "--board", "demo"]);
    assert!(!first.contains("(host)"), "{first}");
    assert!(p.exists("build/firmware/demo/debug/firmware.elf"));
    let full = p.ok(&["build"]);
    assert_eq!(full.matches("planning").count(), 1, "{full}");
    assert!(full.contains("(host)"), "{full}");
    let cached = p.ok(&["build", "--board", "demo"]);
    assert!(
        !cached.contains("Generating") && !cached.contains("Compiling"),
        "{cached}"
    );
    p.write("input", "101");
    let changed = p.ok(&["build", "--board", "demo"]);
    assert!(
        changed.contains("(library)") && changed.contains("Linking"),
        "{changed}"
    );

    p.ok(&["build", "--environment", "lab"]);
    let image = "build/environment/lab/firmware/demo/debug/firmware.elf";
    assert!(p.exists(image));
    let commands = fs::read_to_string(p.dir.join("compile_commands.json")).unwrap();
    assert!(commands.contains("build/environment/lab/firmware/demo/"));
    assert!(!commands.contains("build/firmware/"));
    p.ok(&["clean", "--environment", "lab"]);
    assert!(!p.exists(image));
    assert!(p.exists("build/firmware/demo/debug/firmware.elf"));
}

#[test]
fn kernel_generators_feed_single_file_and_directory_modules() {
    if !have("python3") || !have("make") {
        return;
    }
    let release = Command::new("uname").arg("-r").output().unwrap();
    let release = std::str::from_utf8(&release.stdout).unwrap().trim();
    if !Path::new("/lib/modules")
        .join(release)
        .join("build/Makefile")
        .is_file()
    {
        return;
    }
    let p = Project::temporary("kernel-generator");
    let module = r#"#include <linux/module.h>
#include "api.h"
static int __init demo_init(void) { return demo_status(); }
static void __exit demo_exit(void) {}
module_init(demo_init);
module_exit(demo_exit);
MODULE_LICENSE("GPL");
"#;
    p.write("src/kernel-module/sample/entry.c", module)
        .write(
            "src/kernel-module/sample/unused.c",
            "#error excluded source\n",
        )
        .write(
            "src/kernel-module/sample/unused header.h",
            "#error excluded header\n",
        )
        .write(
            "easypp.conf",
            r#"exclude = ["src/kernel-module/sample/unused*"]"#,
        )
        .write("src/kernel-module/standalone.c", module)
        .write(
            "easypp/generate.py",
            r#"import json, sys
from pathlib import Path
if sys.argv[1] == "plan":
    print(json.dumps([dict(component="src/kernel-module/"+key, name=name,
        outputs=["api.h", "nested/helper.c"])
        for name, key in [("single", "standalone.c"), ("folder", "sample")]]))
else:
    out = Path(sys.argv[3])
    (out/"api.h").write_text("int demo_status(void);\n")
    (out/"nested").mkdir(exist_ok=True)
    (out/"nested/helper.c").write_text('#include "api.h"\nint demo_status(void) { return 0; }\n')
"#,
        );
    p.ok(&["build"]);
    for name in ["sample", "standalone"] {
        assert!(p.exists(&format!("build/kernel-module/{release}/{name}.ko")));
    }
    assert!(!p.ok(&["build"]).contains("Generating"));
}

#[test]
fn clang_firmware_targets_armv4t_and_records_the_driver() {
    if !["clang", "clang++", "ld.lld", "llvm-objcopy"]
        .into_iter()
        .all(have)
    {
        return;
    }
    let p = Project::temporary("clang-gba");
    p.write("src/firmware/gba/board.toml", r#"toolchain = "clang"
triple = "armv4t-none-unknown-eabi"
startup = "external"
linker_script = "sdk/cart.ld"
cflags = ["-mthumb", "-mfpu=none", "-fhosted"]
outputs = [{ format = "copy", extension = "image" }, "bin", { format = "binary", extension = "rom" }, { format = "ihex", extension = "flash" }]
run = { command = ["test", "-s", "{rom}"] }
"#)
    .write("src/firmware/gba/sdk/cart.ld", "ENTRY(main)\nSECTIONS { . = 0x08000000; .text : { *(.text*) } }\n")
    .write("src/firmware/gba/main.cc", "static_assert(__STDC_HOSTED__);\nint main() { for (;;) {} }\n")
    .write("src/bin/app.c", "int main(void) { return 0; }\n");
    let doctor = p.ok(&["info", "--board", "gba"]);
    assert!(
        doctor.contains("llvm-objcopy") && doctor.contains("external runtime"),
        "{doctor}"
    );
    p.ok(&["build"]);
    let rom = "build/firmware/gba/debug/firmware.rom";
    let read = |extension: &str| fs::read(p.dir.join(rom).with_extension(extension)).unwrap();
    assert_eq!(read("image"), read("elf"));
    assert_eq!(read("rom"), read("bin"));
    assert_eq!(read("flash")[0], b':');
    p.remove("compile_commands.json");
    p.ok(&["build", "--binaries"]);
    let run = p.ok(&["run", "--board", "gba"]);
    assert!(!run.contains("Compiling"), "{run}");
    let entries: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(p.dir.join("compile_commands.json")).unwrap()).unwrap();
    assert!(entries.iter().any(|e| e["file"] == "src/bin/app.c"));
    let entry = entries
        .iter()
        .find(|e| e["file"] == "src/firmware/gba/main.cc")
        .unwrap();
    let args = entry["arguments"].as_array().unwrap();
    assert!(args[0].as_str().unwrap().ends_with("clang++"));
    for flag in [
        "--target=armv4t-none-unknown-eabi",
        "-std=c++23",
        "-mthumb",
        "-fhosted",
    ] {
        assert!(args.iter().any(|arg| arg == flag), "{args:?}");
    }
    assert!(!args.iter().any(|arg| arg == "-ffreestanding"));
    assert!(p.exists(entry["output"].as_str().unwrap()));

    // Projects can still override the default standard for an individual source.
    p.write(
        "easypp.conf",
        "[[compile]]\npath = \"src/firmware/gba/main.cc\"\nflags = [\"-std=gnu++20\"]\n",
    )
    .write(
        "src/firmware/gba/main.cc",
        "static_assert(__cplusplus == 202002L);\nint main() { for (;;) {} }\n",
    );
    p.ok(&["build", "--board", "gba"]);
}

#[test]
fn firmware_runner_keeps_its_images_across_clean_and_returns_the_tool_status() {
    if !have("clang") || !have("ld.lld") {
        return;
    }
    let p = Project::temporary("firmware-clean");
    p.write(
        "src/firmware/demo/board.toml",
        r#"toolchain = "clang"
triple = "arm-none-eabi"
startup = "external"
linker_script = "cart.ld"
outputs = [{ format = "copy", extension = "rom" }]
run = { command = ["sh", "flash", "{elf}", "{rom}"] }
"#,
    )
    .write(
        "src/firmware/demo/cart.ld",
        "ENTRY(main)\nSECTIONS { .text : { *(.text*) } }\n",
    )
    .write("src/firmware/demo/main.c", "int main(void) { return 1; }\n")
    .write(
        "flash",
        "set -eu\n\"$EASYPP\" clean\ntest -s \"$1\"\ncmp \"$1\" \"$2\"\nexit 17\n",
    );
    let out = Command::new("timeout")
        .args(["15", easypp(), "run", "--board", "demo"])
        .env("EASYPP", easypp())
        .current_dir(&p.dir)
        .output()
        .unwrap();
    assert!(!p.exists("build"), "{}", text(&out));
    assert_eq!(out.status.code(), Some(17), "{}", text(&out));
}

#[test]
fn firmware_copy_uses_regular_outputs_and_skips_objcopy() {
    if !["clang", "clang++", "ld.lld"].into_iter().all(have) {
        return;
    }
    let p = Project::temporary("copy-board");
    p.write(
        "src/firmware/demo/board.toml",
        r#"toolchain = "clang"
triple = "arm-none-eabi"
startup = "external"
linker_script = "cart.ld"
outputs = [{ format = "copy", extension = "rom" }]
"#,
    )
    .write(
        "src/firmware/demo/cart.ld",
        "ENTRY(main)\nSECTIONS { . = 0x08000000; .text : { *(.text*) } }\n",
    )
    .write("src/firmware/demo/main.c", "int main(void) { return 1; }\n");

    let build = || p.ok(&["build", "--board", "demo"]);
    let rom = p.dir.join("build/firmware/demo/debug/firmware.rom");
    let elf = rom.with_extension("elf");
    build();
    assert_eq!(fs::read(&rom).unwrap(), fs::read(&elf).unwrap());
    assert!(!build().contains("Copying"));

    // Even a newer symlink target must not count as a cached output.
    fs::remove_file(&rom).unwrap();
    p.write("unrelated", "untouched");
    std::os::unix::fs::symlink(p.dir.join("unrelated"), &rom).unwrap();
    build();
    assert!(!rom.is_symlink());
    assert_eq!(
        fs::read_to_string(p.dir.join("unrelated")).unwrap(),
        "untouched"
    );

    // A failed replacement must leave no stamp claiming the copy succeeded.
    fs::remove_file(&rom).unwrap();
    fs::create_dir(&rom).unwrap();
    p.fails(&["build", "--board", "demo"]);
    assert!(!rom.with_file_name(".easypp-stamps/firmware.rom").exists());
    fs::remove_dir(&rom).unwrap();
    build();
    assert_eq!(fs::read(&rom).unwrap(), fs::read(&elf).unwrap());
    let doctor = p.ok(&["info", "--board", "demo"]);
    assert!(!doctor.contains("objcopy"), "{doctor}");
}

#[test]
fn firmware_driver_links_cpp_libraries_without_board_startup_files() {
    if !have("clang") || !have("clang++") {
        return;
    }
    // A native driver makes this test independent of any cross SDK.
    let target = Command::new("clang").arg("-dumpmachine").output().unwrap();
    let triple = String::from_utf8(target.stdout).unwrap();
    let p = Project::temporary("driver-startup");
    p.write(
        "src/firmware/demo/board.toml",
        &format!(
            "toolchain = 'clang'\ntriple = '{}'\nstartup = 'driver'\nldflags = ['-lm']\n",
            triple.trim()
        ),
    )
    .write(
        "src/firmware/demo/main.c",
        "#include <answer/answer.h>\nint main(void) { return answer() != 42; }\n",
    )
    .write("src/libs/answer/answer.h", "int answer(void);\n")
    .write(
        "src/libs/answer/answer.cpp",
        "extern \"C\" int answer() { return 42; }\n",
    );
    let doctor = p.ok(&["info", "--board", "demo"]);
    assert!(
        doctor.contains("compiler driver") && !doctor.contains("ld.lld"),
        "{doctor}"
    );
    let log = p.ok(&["build", "--board", "demo", "-v"]);
    let link = log
        .lines()
        .find(|line| line.contains(" -o build/firmware/demo/debug/firmware.elf"))
        .unwrap();
    assert!(link.contains("clang++") && link.contains(" -lm "), "{link}");
    for flag in [
        "-nostdlib",
        "-ffreestanding",
        "-fuse-ld=",
        "-Wl,--gc-sections",
        " -T",
        " -lgcc",
    ] {
        assert!(!log.contains(flag), "{log}");
    }
    p.write("src/firmware/demo/startup/reset.c", "void reset(void) {}\n");
    assert!(p.fails(&["build"]).contains("contains startup sources"));
}
