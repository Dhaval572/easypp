use super::support::*;

#[test]
fn watch_reloads_environment_files_and_restores_inherited_flags() {
    let p = Project::temporary("watch-env");
    p.write("src/bin/check.c", "int main(void) { return 0; }\n")
        .write(".env", "CFLAGS=-DFROM_PROJECT\n")
        .write("profile.env", "CFLAGS=-DFROM_PROFILE\n");
    let mut command = Command::new(easypp());
    command
        .current_dir(p.dir.join("src/bin"))
        .env("CFLAGS", "-DFROM_SHELL")
        .args(["--env", "../../profile.env"]);
    let mut watch = Watch::start(&p, command);
    let db = || fs::read_to_string(p.dir.join("compile_commands.json")).unwrap_or_default();
    watch.until(|_| db().contains("-DFROM_PROFILE"));
    let previous = db();
    p.write("profile.env", "CFLAGS='unfinished\n");
    watch.until(|log| log.contains("unterminated quoted value"));
    assert_eq!(db(), previous);
    p.write("profile.env", "CFLAGS=-DNAME='unfinished\n");
    watch.until(|log| log.contains("invalid quoting in CFLAGS") && log.contains("Waiting"));
    assert_eq!(db(), previous);
    p.write("profile.env", "# inherit the project profile\n");
    watch.until(|_| db().contains("-DFROM_PROJECT"));
    p.remove(".env");
    watch.until(|_| db().contains("-DFROM_SHELL"));
    p.write(".env", "CFLAGS=-DFROM_NEW_PROJECT\n");
    watch.until(|_| db().contains("-DFROM_NEW_PROJECT"));
}

#[test]
fn watch_refreshes_external_pkg_config_flags_and_search_order() {
    if !have("pkg-config") {
        return;
    }
    let p = Project::temporary("watch-sdk");
    let package = |value| {
        format!(
            "Name: watchsdk\nDescription: fixture\nVersion: 1\nCflags: -I\"{}/sdk/include\" -DSDK_VERSION={value}\n",
            p.dir.display()
        )
    };
    p.write(
        "src/bin/check.c",
        "#include <watchsdk.h>\nint main(void) { return 0; }\n",
    )
    .write("sdk/include/watchsdk.h", "")
    .write("base/watchsdk.pc", &package(11));
    let mut command = Command::new(easypp());
    command
        .env("PKG_CONFIG_LIBDIR", p.dir.join("base"))
        .env("PKG_CONFIG_PATH", p.dir.join("overlay"));
    let mut watch = Watch::start(&p, command);
    let has = |version| {
        fs::read_to_string(p.dir.join("compile_commands.json"))
            .is_ok_and(|db| db.contains(&format!("-DSDK_VERSION={version}")))
    };
    watch.until(|_| has(11));
    p.write("base/watchsdk.pc", &package(22));
    watch.until(|_| has(22));
    p.write("overlay/watchsdk.pc", &package(33));
    watch.until(|_| has(33));
    p.remove("overlay/watchsdk.pc");
    watch.until(|_| has(22));
}

#[test]
fn watch_rediscovers_libraries_from_nested_response_files() {
    if !have("pkg-config") {
        return;
    }
    let p = Project::temporary("watch-response");
    p.write("src/bin/main.c", "#include HEADER\nint main(void) { return 0; }\n")
        .write("src/libs/left/value.h", "#include <rspdemo.h>\n")
        .write("src/libs/right/value.h", "int value(void);\n")
        .write("sdk/include/rspdemo.h", "")
        .write("sdk/pkgconfig/rspdemo.pc", "Name: rspdemo\nDescription: fixture\nVersion: 1\nCflags: -I${pcfiledir}/../include -DUSES_LEFT\n")
        .write("flags.rsp", "@nested.rsp\n")
        .write("nested.rsp", "-DHEADER='<left/value.h>'\n");
    let mut command = Command::new(easypp());
    command
        .env("PKG_CONFIG_PATH", p.dir.join("sdk/pkgconfig"))
        .env("CFLAGS", "@flags.rsp");
    let mut watch = Watch::start(&p, command);
    let uses_left = |expected| {
        fs::read_to_string(p.dir.join("compile_commands.json"))
            .is_ok_and(|db| db.contains("-DUSES_LEFT") == expected)
    };
    watch.until(|_| uses_left(true));
    p.write("nested.rsp", "-DHEADER='<right/value.h>'\n");
    watch.until(|_| uses_left(false));
    p.write("nested.rsp", "-DHEADER='<left/value.h>'\n");
    watch.until(|_| uses_left(true));
}

#[test]
fn fmt_check_reports_and_fmt_fixes() {
    if !have("clang-format") {
        return;
    }
    let p = Project::new("fmt");
    p.ok(&["fmt", "--check"]);
    p.write(
        "src/bin/hello.cpp",
        "int main(){if(true)return 0;return 1;}\n",
    );
    p.fails(&["fmt", "--check"]);
    p.ok(&["fmt"]);
    p.ok(&["fmt", "--check"]);
    let code = fs::read_to_string(p.dir.join("src/bin/hello.cpp")).unwrap();
    assert!(code.contains("if (true) {"), "{code}");

    p.write(".clang-format", "UnknownEasyppOption: true\n");
    let error = p.fails(&["fmt", "--check"]);
    assert!(error.contains("UnknownEasyppOption"), "{error}");
}

#[test]
fn fmt_includes_firmware_and_kernel_sources_and_headers() {
    if !have("clang-format") {
        return;
    }
    let p = Project::temporary("fmt-platforms");
    let files = [
        "src/firmware/demo/main.cpp",
        "src/firmware/demo/startup/reset.c",
        "src/firmware/demo/board.hpp",
        "src/kernel-module/single.c",
        "src/kernel-module/demo/helpers.h",
    ];
    let code = "int value(){return 42;}\n";
    for path in files {
        p.write(path, code);
    }
    p.write("src/thirdparty/vendor.c", code);
    std::os::unix::fs::symlink(
        p.dir.join("src/thirdparty"),
        p.dir.join("src/firmware/demo/sdk"),
    )
    .unwrap();
    let report = p.fails(&["fmt", "--check"]);
    assert!(!report.contains("vendor.c"), "{report}");
    for file in files {
        assert!(report.contains(file), "{report}");
    }
    p.ok(&["fmt"]);
    p.ok(&["fmt", "--check"]);
    for file in files {
        assert_ne!(
            fs::read_to_string(p.dir.join(file)).unwrap(),
            code,
            "{file}"
        );
    }
    assert_eq!(
        fs::read_to_string(p.dir.join("src/thirdparty/vendor.c")).unwrap(),
        code
    );
}

#[test]
fn fmt_preserves_excluded_sources_and_headers() {
    if !have("clang-format") {
        return;
    }
    let p = Project::temporary("fmt-exclude");
    p.write(
        "easypp.conf",
        r#"exclude = ["src/libs/**/examples", "src/firmware/demo/reset.c", "src/kernel-module/old *.h"]
[[soap]]
wsdl = "src/bin/client/missing.wsdl"
backend = "gsoap"
"#,
    );
    let excluded = [
        "src/libs/math/examples/sub/demo.cpp",
        "src/firmware/demo/reset.c",
        "src/kernel-module/old api.h",
    ];
    let code = "int value(){return 42;}\n";
    for path in excluded {
        p.write(path, code);
    }
    p.write("src/firmware/demo/main.c", code);
    let report = p.fails(&["fmt", "--check"]);
    assert!(report.contains("main.c"), "{report}");
    p.ok(&["fmt"]);
    p.ok(&["fmt", "--check"]);
    p.write("easypp.conf", r#"exclude = ["../outside"]"#);
    assert!(
        p.fails(&["fmt"])
            .contains("project-relative source pattern")
    );
    for path in excluded {
        assert!(!report.contains(path), "{report}");
        assert_eq!(
            fs::read_to_string(p.dir.join(path)).unwrap(),
            code,
            "{path}"
        );
    }
}

#[test]
fn lint_respects_exclusions_and_keeps_warnings_from_relative_includes() {
    if !have("clang-tidy") {
        return;
    }
    let p = Project::temporary("lint-exclude");
    p.write(
        "easypp.conf",
        r#"exclude = ["src/libs/**/examples", "src/firmware/demo/reset.c", "src/firmware/demo/old *.h"]"#,
    )
    .write("src/libs/math/examples/demo.cpp", "#error excluded example\n")
    .write("src/firmware/demo/board.toml", "triple = 'arm-none-eabi'\n")
    .write("src/firmware/demo/reset.c", "#error excluded source\n")
    .write("src/firmware/demo/startup/main.c", "#include \"../old api.h\"\n#include \"../sdk/vendor.h\"\n#include \"../local.h\"\n");
    for (header, name) in [
        ("src/firmware/demo/old api.h", "old"),
        ("src/thirdparty/vendor.h", "vendor"),
        ("src/firmware/demo/local.h", "local"),
    ] {
        p.write(
            header,
            &format!("static inline int {name}(int x) {{ return x == x; }}\n"),
        );
    }
    std::os::unix::fs::symlink(
        p.dir.join("src/thirdparty"),
        p.dir.join("src/firmware/demo/sdk"),
    )
    .unwrap();
    let report = p.fails(&["lint"]);
    assert!(
        report.contains("local.h") && report.contains("misc-redundant-expression"),
        "{report}"
    );
    for ignored in ["demo.cpp", "reset.c", "old api.h", "vendor.h"] {
        assert!(!report.contains(ignored), "{report}");
    }
    p.write("src/firmware/demo/local.h", "#pragma once\n");
    assert!(p.ok(&["lint"]).contains("1 files, no warnings"));
    p.write(
        "src/firmware/demo/old api.h",
        "#error cannot parse included header\n",
    );
    assert!(p.fails(&["lint"]).contains("cannot parse included header"));
}

#[test]
fn lint_keeps_warnings_for_non_utf8_source_names() {
    use std::os::unix::ffi::OsStrExt;
    if !have("clang-tidy") {
        return;
    }
    let p = Project::temporary("lint-bytes");
    p.write("src/firmware/demo/board.toml", "triple = 'arm-none-eabi'\n");
    let file = std::ffi::OsStr::from_bytes(b"src/firmware/demo/check_\xfe.c");
    fs::write(p.dir.join(file), "int same(int x) { return x == x; }\n").unwrap();
    let report = p.fails(&["lint"]);
    assert!(report.contains("misc-redundant-expression"), "{report}");
}

#[test]
fn lint_checks_board_and_kernel_headers_without_host_compile_commands() {
    if !have("clang-tidy") {
        return;
    }
    let p = Project::temporary("lint-platforms");
    let board = "src/firmware/demo";
    let module = "src/kernel-module/demo";
    p.write(&format!("{board}/board.toml"), "triple = 'arm-none-eabi'\ncflags = ['-DBOARD_ID=42']\n")
        .write(&format!("{board}/startup/reset.c"), "#if BOARD_ID != 42 || !defined(__arm__)\n#error wrong board flags\n#endif\n#include <board.h>\n")
        .write(&format!("{module}/entry.c"), "#if !defined(__KERNEL__) || !defined(MODULE)\n#error missing module flags\n#endif\n#include \"helpers.h\"\n")
        .write("src/thirdparty/vendor.c", "#error should not lint vendor code\n");
    let headers = [format!("{board}/board.h"), format!("{module}/helpers.h")];
    for path in &headers {
        p.write(path, "static inline int same(int x) { return x == x; }\n");
    }
    let report = p.fails(&["lint"]);
    for header in &headers {
        assert!(
            report.contains(header) && report.contains("misc-redundant-expression"),
            "{report}"
        );
        p.write(
            header,
            "static inline int same(int x) { return x == 42; }\n",
        );
    }
    assert!(!report.contains("clang-tidy failed"), "{report}");
    assert!(p.ok(&["lint"]).contains("2 files, no warnings"));
}

#[test]
fn lint_reports_tool_failures_even_without_source_warnings() {
    if !have("clang-tidy") {
        return;
    }
    let p = Project::temporary("lint-config");
    p.write("src/bin/hello.cpp", "int main() { return 0; }\n");
    p.write(".clang-tidy", "Checks: '-*'\n");
    let error = p.fails(&["lint"]);
    assert!(
        error.contains("no checks enabled") && !error.contains("no warnings"),
        "{error}"
    );
}

#[test]
fn generated_project_files_replace_links_without_overwriting_their_targets() {
    use std::os::unix::fs::symlink;

    let p = Project::new("generated-links");
    p.write("notes.txt", "keep these notes");
    for name in ["compile_commands.json", "CMakeLists.txt"] {
        symlink("notes.txt", p.dir.join(name)).unwrap();
    }
    p.ok(&["build"]);
    assert!(
        p.fails(&["export-cmake"])
            .contains("CMakeLists.txt already exists")
    );
    p.ok(&["export-cmake", "--force"]);
    assert_eq!(
        fs::read_to_string(p.dir.join("notes.txt")).unwrap(),
        "keep these notes"
    );
    for name in ["compile_commands.json", "CMakeLists.txt"] {
        assert!(fs::symlink_metadata(p.dir.join(name)).unwrap().is_file());
    }
}

#[test]
fn component_export_resolves_each_prefix_and_keeps_private_definitions_local() {
    if !have("cmake") || !have("ninja") {
        return;
    }
    let p = Project::temporary("component-prefix");
    p.write(
        "src/bin/check.cpp",
        r#"#include <mosaic/stream.hpp>
#include "wire/wire.hpp"
#if defined(WRONG_PROVIDER) || defined(PRIVATE_VERSION)
#error Unrelated or private flags reached the client
#endif
static_assert(HEADER_VERSION == TARGET_VERSION);
int main() { return wire(); }
"#,
    )
    .write("src/libs/wire/wire.hpp", "int wire();\n")
    .write(
        "src/libs/wire/wire.cpp",
        r#"#include "wire.hpp"
#include <mosaic/json.hpp>
static_assert(JSON_VERSION == PRIVATE_VERSION);
int wire() { return 0; }
"#,
    )
    .write(
        "pc/stream.pc",
        "Name: stream\nDescription: unrelated\nVersion: 1\nCflags: -DWRONG_PROVIDER\n",
    );
    for (sdk, version, number) in [("first", "1.81.0", 108100), ("second", "1.92.0", 109200)] {
        let config = format!("{sdk}/lib/cmake/Mosaic-{version}");
        p.write(
            &format!("{sdk}/include/mosaic/stream.hpp"),
            &format!("#define HEADER_VERSION {number}\n"),
        )
        .write(
            &format!("{sdk}/include/mosaic/json.hpp"),
            &format!("#define JSON_VERSION {number}\n"),
        )
        .write(
            &format!("{config}/MosaicConfig.cmake"),
            &format!(
                r#"
set(Mosaic_VERSION {version})
if("stream" IN_LIST Mosaic_FIND_COMPONENTS)
  add_library(Mosaic::stream INTERFACE IMPORTED)
  set_target_properties(Mosaic::stream PROPERTIES
    INTERFACE_INCLUDE_DIRECTORIES "${{CMAKE_CURRENT_LIST_DIR}}/../../../include"
    INTERFACE_COMPILE_DEFINITIONS "TARGET_VERSION={number}")
endif()
if("json" IN_LIST Mosaic_FIND_COMPONENTS)
  add_library(Mosaic::core INTERFACE IMPORTED)
  set_property(TARGET Mosaic::core PROPERTY INTERFACE_COMPILE_DEFINITIONS "PRIVATE_VERSION={number}")
  add_library(Mosaic::json INTERFACE IMPORTED)
  set_target_properties(Mosaic::json PROPERTIES
    INTERFACE_INCLUDE_DIRECTORIES "${{CMAKE_CURRENT_LIST_DIR}}/../../../include"
    INTERFACE_LINK_LIBRARIES Mosaic::core)
endif()
"#
            ),
        );
        let run = |program: &str, args: &[&str]| {
            let mut command = Command::new(program);
            if program == easypp() {
                command
                    .env("CPLUS_INCLUDE_PATH", p.dir.join(sdk).join("include"))
                    .env("PKG_CONFIG_LIBDIR", p.dir.join("pc"))
                    .env_remove("PKG_CONFIG_PATH");
            }
            let out = command.args(args).current_dir(&p.dir).output().unwrap();
            assert!(out.status.success(), "{program} {args:?}: {}", text(&out));
            text(&out)
        };
        let explanation = run(easypp(), &["info", "--explain"]);
        assert!(
            explanation.contains("CMake target candidate Mosaic::json"),
            "{explanation}"
        );
        if sdk == "first" {
            run(easypp(), &["export-cmake"]);
        }
        let build = format!("build-{sdk}");
        run(
            "cmake",
            &[
                "-S",
                ".",
                "-B",
                &build,
                "-G",
                "Ninja",
                "-DCMAKE_BUILD_TYPE=Release",
                &format!("-DCMAKE_PREFIX_PATH={}", p.dir.join(sdk).display()),
            ],
        );
        run("cmake", &["--build", &build]);
    }
}

#[test]
fn cmake_export_keeps_distinct_pkg_config_names() {
    if !["pkg-config", "cmake", "ninja"].into_iter().all(have) {
        return;
    }
    let p = Project::temporary("cmake-pkg-names");
    for (name, header) in [
        ("fixture-api", "first"),
        ("fixture_api", "second"),
        ("fixture++-1.0", "third"),
    ] {
        p.write(&format!("sdk/{header}/{header}.h"), "")
            .write(&format!("pc/{name}.pc"), &format!(
                "Name: {name}\nDescription: fixture\nVersion: 1\nCflags: -I${{pcfiledir}}/../sdk/{header}\n"
            ));
    }
    p.write(
        "src/bin/check.c",
        "#include <first.h>\n#include <second.h>\n#include <third.h>\nint main(void) { return 0; }\n",
    );
    let run = |program: &str, args: &[&str]| {
        let out = Command::new(program)
            .args(args)
            .current_dir(&p.dir)
            .env("PKG_CONFIG_PATH", p.dir.join("pc"))
            .output()
            .unwrap();
        assert!(out.status.success(), "{program} {args:?}: {}", text(&out));
    };
    run(easypp(), &["export-cmake"]);
    run(
        "cmake",
        &[
            "-S",
            ".",
            "-B",
            "out",
            "-G",
            "Ninja",
            "-DCMAKE_BUILD_TYPE=Release",
        ],
    );
    run("cmake", &["--build", "out"]);
}

#[test]
fn export_cmake_builds() {
    if !have("cmake") || !have("ninja") {
        return;
    }
    let p = Project::new("cmake");
    p.write(
        "src/libs/greeting/extra (notes) \"copy\".cpp",
        "int exported_helper() { return 1; }\n",
    );
    p.write("src/bin/tool/main.c", "int main(void) { return 0; }\n")
        // A single "_lib" suffix would still collide with another library.
        .write("src/libs/tool/tool.c", "int tool(void) { return 1; }\n")
        .write("src/libs/tool_lib/other.c", "int other(void) { return 2; }\n")
        .write(
            "src/tests/check-root/main.c",
            "#include <stdio.h>\nint main(void) { FILE *file = fopen(\"root.marker\", \"r\"); return file ? fclose(file) : 1; }\n",
        )
        .write("root.marker", "")
        .write("cmake/Custom.cmake", "# Keep this file.\n");
    let library = "src/libs/greeting/CMakeLists.txt";
    p.write(library, "# Existing library build.\n");
    assert!(p.fails(&["export-cmake"]).contains(library));
    assert!(!p.exists("CMakeLists.txt"));
    assert!(!p.exists("cmake/EasyppSanitizers.cmake"));
    assert_eq!(
        fs::read_to_string(p.dir.join(library)).unwrap(),
        "# Existing library build.\n"
    );
    p.ok(&["export-cmake", "--force"]);
    p.fails(&["export-cmake"]); // no overwrite without --force
    for (file, entry) in [
        ("CMakeLists.txt", "add_subdirectory(\"src\")"),
        ("src/CMakeLists.txt", "add_subdirectory(\"libs/greeting\")"),
        (library, "add_library(greeting STATIC"),
        ("src/bin/CMakeLists.txt", "add_executable(hello"),
        (
            "src/bin/tool/CMakeLists.txt",
            "add_executable(tool \"main.c\")",
        ),
        (
            "src/tests/CMakeLists.txt",
            "add_subdirectory(\"check-root\")",
        ),
        (
            "src/tests/check-root/CMakeLists.txt",
            "add_test(NAME check-root",
        ),
        (
            "cmake/EasyppSanitizers.cmake",
            "function(easypp_enable_sanitizers",
        ),
        ("cmake/Custom.cmake", "# Keep this file."),
    ] {
        let content = fs::read_to_string(p.dir.join(file)).unwrap();
        assert!(content.contains(entry), "{file}:\n{content}");
    }
    let cmake = |args: &[&str]| {
        let out = Command::new("cmake")
            .args(args)
            .current_dir(&p.dir)
            .env("CC", "clang")
            .env("CXX", "clang++")
            .output()
            .unwrap();
        assert!(out.status.success(), "cmake {args:?}:\n{}", text(&out));
    };
    cmake(&["-S", ".", "-B", "build-cmake", "-G", "Ninja"]);
    cmake(&["--build", "build-cmake"]);
    let out = Command::new("ctest")
        .args(["--test-dir", "build-cmake", "--output-on-failure"])
        .current_dir(&p.dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    let output = text(&out);
    assert!(
        output.contains("100% tests passed") && output.contains("out of 2"),
        "{output}"
    );
}

#[test]
fn selects_sources_and_applies_scoped_flags_in_native_and_cmake_builds() {
    let p = Project::temporary("source-options");
    p.write(
        "easypp.conf",
        r#"exclude = ["src/libs/**/examples", "src/tests/unsupported.c"]

[[compile]]
path = "src/libs/port"
flags = ["-DPORT_VALUE=10"]
"#,
    );
    let configure = |offset| {
        p.write(
            "src/libs/port/easypp.conf",
            &format!(
                r#"[[compile]]
path = "**"
flags = ["-DPORT_LOCAL=1"]

[[compile]]
path = "answer.c"
flags = ["-DANSWER_OFFSET={offset}"]
"#
            ),
        );
    };
    configure(32);
    p.write("src/libs/port/answer.h", "int answer(void);\n")
        .write(
            "src/libs/port/answer.c",
            "#include \"answer.h\"\n#ifndef PORT_LOCAL\n#error missing library options\n#endif\nint answer(void) { return PORT_VALUE + ANSWER_OFFSET; }\n",
        )
        .write(
            "src/libs/port/examples/nested/example.c",
            "#error this example is not part of the library\n",
        )
        .write("src/tests/unsupported.c", "#error this test is excluded\n")
        .write("src/libs/other/answer.h", "int unrelated(void);\n")
        .write(
            "src/libs/other/answer.c",
            "#include \"answer.h\"\n#if defined(PORT_LOCAL) || defined(ANSWER_OFFSET)\n#error library options leaked\n#endif\nint unrelated(void) { return 0; }\n",
        )
        .write(
            "src/bin/probe.c",
            "#include <stdio.h>\n#include \"port/answer.h\"\n#include \"other/answer.h\"\n#ifdef PORT_VALUE\n#error library options leaked\n#endif\nint main(void) { printf(\"%d\\n\", answer() + unrelated()); }\n",
        );
    assert!(p.ok(&["run", "--release"]).lines().any(|line| line == "42"));
    assert!(!p.ok(&["test", "--list"]).contains("unsupported"));
    assert!(!p.ok(&["build", "--release"]).contains("Compiling "));
    p.ok(&["build", "--release", "--report"]);

    configure(89);
    assert!(
        p.fails(&[
            "build",
            "--release",
            "--frozen",
            "build/release/build-report.json"
        ])
        .contains("source_compile_flags")
    );
    let rebuilt = p.ok(&["run", "--release"]);
    assert!(
        rebuilt.contains("Compiling src/libs/port/answer.c"),
        "{rebuilt}"
    );
    assert!(!rebuilt.contains("Compiling src/bin/probe.c"), "{rebuilt}");
    assert!(!rebuilt.contains("Compiling src/libs/other/"), "{rebuilt}");
    assert!(rebuilt.lines().any(|line| line == "99"), "{rebuilt}");
    let database = fs::read_to_string(p.dir.join("compile_commands.json")).unwrap();
    assert!(database.contains("-DANSWER_OFFSET=89"), "{database}");
    assert!(!database.contains("-DANSWER_OFFSET=32"), "{database}");

    if have("cmake") && have("ninja") {
        p.ok(&["export-cmake"]);
        for args in [
            &[
                "-S",
                ".",
                "-B",
                "build-cmake",
                "-G",
                "Ninja",
                "-DCMAKE_BUILD_TYPE=Release",
            ][..],
            &["--build", "build-cmake"],
        ] {
            let out = Command::new("cmake")
                .args(args)
                .current_dir(&p.dir)
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", text(&out));
        }
        let out = Command::new(p.dir.join("build-cmake/probe"))
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "99");
    }
}

#[test]
fn cmake_export_rejects_names_cmake_cannot_represent() {
    let p = Project::new("cmake-names");
    p.write("src/bin/another program.cpp", "int main() {}\n");
    let out = p.fails(&["export-cmake"]);
    assert!(out.contains("cannot export \"another program\" as a CMake name"));
    assert!(!p.exists("CMakeLists.txt"));

    p.remove("src/bin/another program.cpp");
    p.write(
        "src/libs/greeting/chapter;notes.cpp",
        "int helper() { return 1; }\n",
    );
    let out = p.fails(&["export-cmake"]);
    assert!(out.contains("as a literal CMake argument"));
    assert!(!p.exists("CMakeLists.txt"));
}
