use super::support::*;

#[test]
fn nested_response_files_cannot_override_a_package_abi() {
    let p = Project::temporary("response-abi");
    p.write("src/bin/main.cpp", "#include <choicesdk/codec.h>\nint main() {}\n")
        .write("sdk/include/choicesdk/codec.h", "")
        .write(
            "sdk/pc/choicesdk.pc",
            "Name: choicesdk\nDescription: enum ABI\nVersion: 1\nCflags: -I${pcfiledir}/../include -fshort-enums\n",
        )
        .write("outer.rsp", "@\"inner flags.rsp\"\n");
    for (variable, value, origin) in [
        ("CXXFLAGS", "@outer.rsp", "environment"),
        ("CPPFLAGS", "@outer.rsp", "environment"),
        ("CXX", "clang++ @outer.rsp", "compiler arguments"),
    ] {
        let build = || {
            Command::new(easypp())
                .current_dir(&p.dir)
                .env("PKG_CONFIG_PATH", p.dir.join("sdk/pc"))
                .env("CXX", "clang++")
                .env_remove("CPPFLAGS")
                .env_remove("CXXFLAGS")
                .env(variable, value)
                .args(["build", "--release"])
                .output()
                .unwrap()
        };
        p.write("inner flags.rsp", "-fshort-enums\n");
        let matching = build();
        assert!(matching.status.success(), "{variable}: {}", text(&matching));
        p.write("inner flags.rsp", "-fno-short-enums\n");
        let conflict = build();
        let message = text(&conflict);
        assert!(!conflict.status.success(), "{variable}: {message}");
        for expected in [
            "incompatible ABI settings",
            "choicesdk",
            "-fshort-enums",
            "-fno-short-enums",
            origin,
        ] {
            assert!(message.contains(expected), "{variable}: {message}");
        }
        assert!(!message.contains("Compiling"), "{variable}: {message}");
    }
}

#[test]
fn configured_include_root_resolves_the_owning_library() {
    let p = Project::temporary("configured-include-root");
    p.write(".env", "CPPFLAGS=-I src/libs/port/include\n")
        .write(
            "src/libs/port/include/board/answer.h",
            "int answer(void);\n",
        )
        .write(
            "src/libs/port/answer.c",
            "#include <board/answer.h>\nint answer(void) { return 42; }\n",
        )
        .write(
            "src/bin/probe.c",
            "#include <board/answer.h>\nint main(void) { return answer() != 42; }\n",
        );
    p.ok(&["run", "--release"]);
    p.ok(&["clean"]);
    p.write(".env", "CPPFLAGS=@flags.rsp\n")
        .write("flags.rsp", "-I src/libs/port/include\n");
    p.ok(&["run", "--release"]);
}

#[test]
fn targeted_static_commands_build_only_reachable_libraries() {
    let project = Project::temporary("targeted-libraries");
    project
        .write(
            "src/bin/demo.cpp",
            "#include <used/api.h>\nint main() { return result() != 42; }\n",
        )
        .write("src/libs/used/api.h", "int result();\n")
        .write(
            "src/libs/used/api.cpp",
            "#include <leaf/value.h>\nint result() { return value(); }\n",
        )
        .write("src/libs/leaf/value.h", "int value();\n")
        .write("src/libs/leaf/value.cpp", "int value() { return 42; }\n")
        .write(
            "src/libs/unrelated/other.cpp",
            "int other() { return 100; }\n",
        );
    let output = project.ok(&["run", "--release", "demo"]);
    assert!(
        output.contains("Compiling src/libs/leaf/value.cpp"),
        "{output}"
    );
    assert!(!output.contains("Compiling src/libs/unrelated"), "{output}");

    let all = project.ok(&["build", "--release", "--libs"]);
    assert!(
        all.contains("Compiling src/libs/unrelated/other.cpp"),
        "{all}"
    );
    project.ok(&["run", "--release", "demo"]);
    assert!(project.exists("build/release/lib/libunrelated.a"));
}

#[test]
fn shared_library_export_definition_is_private_and_available_during_discovery() {
    let p = Project::temporary("shared-export-symbol");
    p.write("src/libs/4codec-core/codec.h", "int codec_value(void);\n")
        .write(
            "src/libs/4codec-core/codec.c",
            r#"#include "codec.h"
#ifdef _4codec_core_EXPORTS
#define BACKEND_HEADER "backend/backend.h"
#include BACKEND_HEADER
int codec_value(void) { return backend_value(); }
#else
int codec_value(void) { return 17; }
#endif
"#,
        )
        .write("src/libs/backend/backend.h", "int backend_value(void);\n")
        .write(
            "src/libs/backend/backend.c",
            "int backend_value(void) { return 42; }\n",
        )
        .write("src/libs/client/client.h", "int client_value(void);\n")
        .write(
            "src/libs/client/client.c",
            r#"#include "client.h"
#include "4codec-core/codec.h"
#ifdef _4codec_core_EXPORTS
#error codec export definition leaked into a dependent library
#endif
int client_value(void) { return codec_value(); }
"#,
        )
        .write(
            "src/bin/4codec-core.c",
            r#"#include "client/client.h"
#include <stdio.h>
#if defined(_4codec_core_EXPORTS) || defined(client_EXPORTS)
#error a library export definition leaked into an executable
#endif
int main(void) { printf("%d\n", client_value()); }
"#,
        );

    for (linkage, expected) in [("shared", "42"), ("static", "17")] {
        let out = p.ok(&["run", "--release", "--linkage", linkage]);
        assert!(out.lines().any(|line| line == expected), "{out}");
        let db = read_json(p.dir.join("compile_commands.json"));
        for entry in db.as_array().unwrap() {
            let file = entry["file"].as_str().unwrap();
            let pic = entry["arguments"]
                .as_array()
                .unwrap()
                .iter()
                .any(|flag| flag == "-fPIC");
            assert_eq!(
                pic,
                linkage == "shared" && file.starts_with("src/libs/"),
                "{entry}"
            );
        }
    }
    p.ok(&["export-cmake", "--linkage", "shared"]);
    let cmake = fs::read_to_string(p.dir.join("src/libs/4codec-core/CMakeLists.txt")).unwrap();
    assert!(
        cmake.contains(
            "set_property(TARGET 4codec-core_lib PROPERTY DEFINE_SYMBOL _4codec_core_EXPORTS)"
        ),
        "{cmake}"
    );
}

#[test]
fn refreshed_pkg_config_flags_reach_cached_macro_probes() {
    if !have("pkg-config") {
        return;
    }
    let p = Project::temporary("pkg-flags");
    p.write("sdk/localfixture/config.h", "")
        .write(
            "src/bin/main.c",
            "#include <localfixture/config.h>\n#define IO <stdio.h>\n#include IO\nint main(void) { printf(\"%d\\n\", VALUE); }\n",
        );
    let run = || {
        let out = Command::new(easypp())
            .args(["run", "--release"])
            .current_dir(&p.dir)
            .env("PKG_CONFIG_LIBDIR", p.dir.join("pc"))
            .env_remove("PKG_CONFIG_PATH")
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
        text(&out)
    };
    for value in [11, 42] {
        // Overwrite the file without adding or removing directory entries.
        p.write("pc/localfixture.pc", &format!(
            "Name: localfixture\nDescription: fixture\nVersion: 1\nCflags: -I{}/sdk -DVALUE={value}\nLibs: -lm\n", p.dir.display()
        ));
        let rebuilt = run();
        assert!(
            rebuilt.lines().any(|line| line == value.to_string()),
            "{rebuilt}"
        );
        assert!(!run().contains("Compiling"));
    }
}

#[test]
fn links_used_components_of_a_split_pkg_config_library() {
    if !have("pkg-config") || !have("readelf") {
        return;
    }
    let p = Project::temporary("split-pkg-config");
    p.write("sdk/include/splitcodec/codec.h", "int codec_value(void);\n")
        .write("sdk/include/splitcodec/decoder.h", "int decode(void);\n")
        .write("src/libs/example/example.h", "int example(void);\n")
        .write("src/libs/example/example.c", "#include <splitcodec/codec.h>\n#include <splitcodec/decoder.h>\n#include \"example.h\"\nint example(void) { return decode() + codec_value(); }\n")
        .write("src/tests/client.c", "#include \"example/example.h\"\nint main(void) { return example() != 42; }\n");

    for (name, source, requires) in [
        ("splitcodec", "int codec_value(void) { return 1; }", ""),
        (
            "splitcodec-decode",
            "int decode(void) { return 41; }",
            "splitcodec",
        ),
        (
            "splitcodec-encode",
            "int encode(void) { return 0; }",
            "splitcodec",
        ),
        ("splitcodec-unrelated", "int decode(void) { return 0; }", ""),
        ("splitcodec-missing", "", "splitcodec"),
    ] {
        p.write(
            &format!("sdk/pc/{name}.pc"),
            &format!("Name: {name}\nDescription: fixture\nVersion: 1\nRequires: {requires}\nCflags: -I${{pcfiledir}}/../include\nLibs: -L${{pcfiledir}}/.. -l{name}\n"),
        );
        if source.is_empty() {
            continue;
        }
        p.write("sdk/fixture.c", source);
        let out = Command::new("clang")
            .current_dir(&p.dir)
            .args(["-shared", "-fPIC", "sdk/fixture.c", "-o"])
            .arg(format!("sdk/lib{name}.so"))
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
    }

    for (linkage, artifact) in [
        ("static", "build/release/tests/client"),
        ("shared", "build/shared/release/lib/libexample.so"),
    ] {
        let out = Command::new(easypp())
            .args(["test", "--release", "--linkage", linkage])
            .current_dir(&p.dir)
            .env("PKG_CONFIG_PATH", p.dir.join("sdk/pc"))
            .env("LD_LIBRARY_PATH", p.dir.join("sdk"))
            .env_remove("LMOD_CMD")
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
        let out = Command::new("readelf")
            .arg("-d")
            .arg(p.dir.join(artifact))
            .output()
            .unwrap();
        let dependencies = text(&out);
        assert!(out.status.success(), "{dependencies}");
        assert!(
            dependencies.contains("libsplitcodec-decode.so"),
            "{dependencies}"
        );
        assert!(
            !dependencies.contains("libsplitcodec-encode.so"),
            "{dependencies}"
        );
        assert!(
            !dependencies.contains("libsplitcodec-unrelated.so"),
            "{dependencies}"
        );
    }
}

#[test]
fn angled_includes_do_not_resolve_to_an_adjacent_header() {
    if !have("pkg-config") {
        return;
    }
    let p = Project::temporary("angled-header");
    p.write(
        "src/bin/main.c",
        "#include <easypp_angle_fixture.h>\nint main(void) { return VALUE != 42; }\n",
    );
    p.write("src/bin/easypp_angle_fixture.h", "#define VALUE 0\n");
    p.write(
        "fixture/include/easypp_angle_fixture.h",
        "#define VALUE 42\n",
    );
    p.write(
        "fixture/pc/angle.pc",
        "Name: angle\nDescription: fixture\nVersion: 1\nCflags: -I${pcfiledir}/../include\n",
    );
    for _ in 0..2 {
        let output = Command::new(easypp())
            .args(["run", "--release"])
            .current_dir(&p.dir)
            .env("PKG_CONFIG_PATH", p.dir.join("fixture/pc"))
            .env_remove("LMOD_CMD")
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output));
    }
}

#[test]
fn rejects_an_installed_library_whose_linker_name_matches_the_checkout() {
    if !have("pkg-config") || !have("ar") {
        return;
    }
    let p = Project::temporary("installed-library-shadowing");
    let test_source = "src/tests/client.c";
    p.write("src/libs/shadowcodec/shadowcodec.h", "int codec_value(void);\n")
        .write("src/libs/shadowcodec/codec.c", "int codec_value(void) { return 42; }\n")
        .write("sdk/include/shadowcodec.h", "#define SDK_VALUE 17\n")
        .write("sdk/bridge/bridge.h", "#define SDK_VALUE 17\n")
        .write(
            "sdk/pc/vendor-codec-sdk.pc",
            "Name: Vendor Codec SDK\nDescription: fixture\nVersion: 1\nCflags: -I${pcfiledir}/../include\nLibs: -L${pcfiledir}/.. -lshadowcodec\n",
        )
        .write(
            "sdk/pc/bridge.pc",
            "Name: Bridge\nDescription: fixture\nVersion: 1\nCflags: -I${pcfiledir}/../bridge\nRequires: vendor-codec-sdk\n",
        )
        .write(test_source, "#include <shadowcodec.h>\nint main(void) { return SDK_VALUE != 17; }\n");
    let archive = Command::new("ar")
        .arg("rcs")
        .arg(p.dir.join("sdk/libshadowcodec.a"))
        .output()
        .unwrap();
    assert!(archive.status.success(), "{}", text(&archive));

    let test = |pin: Option<&str>| {
        let mut command = Command::new(easypp());
        command
            .args(["test", "--release"])
            .current_dir(&p.dir)
            .env("PKG_CONFIG_PATH", p.dir.join("sdk/pc"))
            .env_remove("LMOD_CMD");
        match pin {
            Some(pin) => command.env("EASYPP_HEADER_PROVIDERS", pin),
            None => command.env_remove("EASYPP_HEADER_PROVIDERS"),
        };
        command.output().unwrap()
    };
    let out = test(None);
    let diagnostics = text(&out);
    assert!(!out.status.success(), "{diagnostics}");
    assert!(diagnostics.contains("provider vendor-codec-sdk links an installed library with the same name as 'shadowcodec'"), "{diagnostics}");
    assert!(
        diagnostics.contains("Use a header from src/libs/shadowcodec"),
        "{diagnostics}"
    );

    let out = test(Some(r#"{"shadowcodec.h":"vendor-codec-sdk"}"#));
    assert!(out.status.success(), "{}", text(&out));

    p.write(
        test_source,
        "#include <bridge.h>\nint main(void) { return SDK_VALUE != 17; }\n",
    );
    let out = test(None);
    assert!(out.status.success(), "{}", text(&out));

    p.write(
        test_source,
        "#include <shadowcodec/shadowcodec.h>\nint main(void) { return codec_value() != 42; }\n",
    );
    let out = test(None);
    assert!(out.status.success(), "{}", text(&out));
}

#[test]
fn rejects_an_inferred_archive_with_the_same_name_as_the_checkout() {
    if !have("gcc") || !have("g++") {
        return;
    }
    let p = Project::temporary("archive-shadowing");
    p.write(
        "src/libs/barecodec/local.c",
        "int codec_value(void) { return 42; }\n",
    )
    .write("sdk/include/barecodec.h", "")
    .write("sdk/lib/libbarecodec.a", "")
    .write(
        "src/bin/client.c",
        "#include <barecodec.h>\nint main(void) { return 0; }\n",
    );
    let out = Command::new(easypp())
        .args(["build", "--release"])
        .current_dir(&p.dir)
        .env("CC", "gcc")
        .env("CXX", "g++")
        .env("C_INCLUDE_PATH", p.dir.join("sdk/include"))
        .env("LIBRARY_PATH", p.dir.join("sdk/lib"))
        .env_remove("EASYPP_HEADER_PROVIDERS")
        .output()
        .unwrap();
    let diagnostics = text(&out);
    assert!(!out.status.success(), "{diagnostics}");
    assert!(
        diagnostics.contains("provider -lbarecodec"),
        "{diagnostics}"
    );
}

#[test]
fn links_a_chain_of_libraries_in_order() {
    let p = Project::new("chain");
    p.write("src/libs/c/c.hpp", "#pragma once\nint c();\n")
        .write("src/libs/c/c.cpp", "#include \"c.hpp\"\nint c() { return 1; }\n")
        .write("src/libs/b/b.hpp", "#pragma once\nint b();\n")
        .write("src/libs/b/b.cpp", "#include \"b.hpp\"\n#include \"c/c.hpp\"\nint b() { return c() + 1; }\n")
        .write("src/libs/a/a.hpp", "#pragma once\nint a();\n")
        .write("src/libs/a/a.cpp", "#include \"a.hpp\"\n#include \"b/b.hpp\"\nint a() { return b() + 1; }\n")
        .write(
            "src/bin/abc.cpp",
            "#include \"a/a.hpp\"\n#include <cstdio>\nint main() { std::printf(\"%d\\n\", a()); }\n",
        );
    assert!(p.ok(&["info"]).contains("links: a, b, c"));
    assert!(p.ok(&["run", "abc"]).contains('3'));
    p.ok(&["build", "--linkage", "shared"]);
    assert!(p.ok(&["run", "abc", "--linkage", "shared"]).contains('3'));
    for name in ["a", "b", "c"] {
        assert!(p.exists(&format!("build/debug/lib/lib{name}.a")));
        assert!(p.exists(&format!("build/shared/debug/lib/lib{name}.so")));
    }
    assert!(p.ok(&["test", "--linkage", "shared"]).contains("1 passed"));
    let incremental = p.ok(&["build", "--linkage", "shared"]);
    assert!(!incremental.contains("Compiling") && !incremental.contains("Linking"));
    p.ok(&["clean", "--linkage", "shared"]);
    assert!(!p.exists("build/shared"));
    assert!(p.exists("build/debug/lib/liba.a"));
}

#[test]
fn library_headers_need_their_folder() {
    let p = Project::new("include");
    p.write(
        "src/bin/hello.cpp",
        "#include \"greeting.hpp\"\nint main() { return 0; }\n",
    );
    let out = p.fails(&["build"]);
    assert!(
        out.contains("write #include \"greeting/greeting.hpp\""),
        "{out}"
    );
}

#[test]
fn library_cycles_are_errors() {
    let p = Project::new("cycle");
    p.write("src/libs/x/x.hpp", "#pragma once\n#include \"y/y.hpp\"\n")
        .write("src/libs/y/y.hpp", "#pragma once\n#include \"x/x.hpp\"\n");
    assert!(
        p.fails(&["build"])
            .contains("circular dependency between libraries")
    );
}

#[test]
fn skips_includes_for_other_platforms() {
    let p = Project::new("cond");
    p.write(
        "src/bin/hello.cpp",
        "#ifdef _WIN32\n#include <windows.h>\n#include \"nope/nope.hpp\"\n#endif\nint main() { return 0; }\n",
    );
    p.ok(&["build"]);
}

#[test]
fn debug_builds_catch_memory_errors() {
    let p = Project::new("asan");
    p.write(
        "src/bin/hello.cpp",
        "#include <vector>\nint main(int argc, char**) { std::vector<int> v(2); return v.data()[argc + 1]; }\n",
    );
    let out = p.fails(&["run"]);
    assert!(
        out.contains("AddressSanitizer: heap-buffer-overflow"),
        "{out}"
    );
    // Release builds have no sanitizers.
    p.ok(&["build", "--release"]);
}

#[test]
fn explains_undefined_references() {
    let p = Project::new("hints");
    p.write("src/libs/m/m.hpp", "#pragma once\nint twice(int);\n")
        .write("src/libs/m/m.cpp", "#include \"m.hpp\"\n")
        .write(
            "src/bin/hello.cpp",
            "#include \"m/m.hpp\"\n#include <math.h>\n#include <stdio.h>\nint main() { return twice(1); }\n",
        );
    let out = p.fails(&["build"]);
    assert!(
        out.contains("is declared in src/libs/m/m.hpp but no .cpp file defines it"),
        "{out}"
    );
    assert!(
        out.contains("System libraries inferred for this target: <math.h> → -lm."),
        "{out}"
    );
    assert!(
        out.contains("Headers found without an inferred library: <stdio.h>."),
        "{out}"
    );
}

#[test]
fn expands_macro_includes_for_rebuilds_and_project_library_discovery() {
    let p = Project::temporary("macro-includes");
    let macros = r#"
#define CONCAT_IMPL(a, b) a##b
#define CONCAT(a, b) CONCAT_IMPL(a, b)
#define STRINGIZE_IMPL(x) #x
#define STRINGIZE(x) STRINGIZE_IMPL(x)
#define MAKE_HEADER(base, suffix) STRINGIZE(CONCAT(base, suffix))
#define PLATFORM win32
"#;
    let local_header = "src/bin/driver_win32.h";
    p.write(local_header, "#define DRIVER_VALUE 42\n");
    p.write(
        "src/bin/local.c",
        &format!(
            "{macros}#include MAKE_HEADER(driver_, PLATFORM.h)\n\
             int main(void) {{ return DRIVER_VALUE != 42; }}\n"
        ),
    );
    let first = p.ok(&["run", "local", "--release"]);
    assert!(first.contains("Compiling src/bin/local.c"), "{first}");
    let unchanged = p.ok(&["run", "local", "--release"]);
    assert!(!unchanged.contains("Compiling "), "{unchanged}");
    fs::File::open(p.dir.join(local_header))
        .unwrap()
        .set_modified(std::time::SystemTime::now())
        .unwrap();
    let updated = p.ok(&["run", "local", "--release"]);
    assert!(updated.contains("Compiling src/bin/local.c"), "{updated}");

    // The macro is used in a header-only library and expanded in the program's
    // context. Only one of the two driver libraries should reach the link line.
    p.write(
        "src/libs/config/select.h",
        "#include MAKE_HEADER(PLATFORM/driver_, PLATFORM.h)\n",
    );
    for (platform, value) in [("win32", 42), ("unix_driver", 17)] {
        let header = format!("driver_{platform}.h");
        p.write(
            &format!("src/libs/{platform}/{header}"),
            "int driver_value(void);\n",
        );
        p.write(
            &format!("src/libs/{platform}/driver.c"),
            &format!("#include \"{header}\"\nint driver_value(void) {{ return {value}; }}\n"),
        );
    }
    let source = |macros| {
        format!(
            "{macros}#include \"config/select.h\"\n#include <stdio.h>\n\
             int main(void) {{ printf(\"%d\\n\", driver_value()); }}\n"
        )
    };
    p.write("src/bin/chooser.c", &source(macros));
    let windows = p.ok(&["run", "chooser", "--release"]);
    assert!(windows.lines().any(|line| line == "42"), "{windows}");

    p.write(
        "src/bin/chooser.c",
        &source(&macros.replace("#define PLATFORM win32", "#define PLATFORM unix_driver")),
    );
    let unix = p.ok(&["run", "chooser", "--release"]);
    assert!(unix.lines().any(|line| line == "17"), "{unix}");
}

fn probe_tracking_compiler(p: &Project) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    p.write(
        "compiler",
        r#"#!/bin/sh
for source do :; done
case "$source" in
    src/libs/*) stage=libs ;;
    *) stage=targets ;;
esac
for arg in "$@"; do
    [ "$arg" = -M ] || continue
    echo "$source" >> probes
    if mkdir "$stage-probe-active" 2>/dev/null; then
        tries=0
        while [ ! -f "$stage-probes-overlapped" ] && [ "$tries" -lt 100 ]; do
            sleep 0.02
            tries=$((tries + 1))
        done
        rmdir "$stage-probe-active"
    else
        touch "$stage-probes-overlapped"
    fi
    break
done
exec clang "$@"
"#,
    );
    let compiler = p.dir.join("compiler");
    fs::set_permissions(&compiler, fs::Permissions::from_mode(0o755)).unwrap();
    compiler
}

#[test]
fn caches_macro_probes_and_invalidates_changed_inputs() {
    let p = Project::temporary("cached-macro-includes");
    let compiler = probe_tracking_compiler(&p);
    p.write(
        "src/bin/demo/main.c",
        "#include \"select.h\"\n#include <stdio.h>\n\
         int main(void) { printf(\"%d\\n\", driver()); }\n",
    );
    p.write(
        "src/bin/demo/select.h",
        "#if __has_include(\"optional.h\")\n#define DRIVER \"new/driver.h\"\n\
         #else\n#define DRIVER \"old/driver.h\"\n#endif\n#include DRIVER\n",
    );
    p.write(
        "src/bin/demo/other.c",
        "#define VALUE_HEADER \"value.h\"\n#include VALUE_HEADER\nint value(void) { return VALUE; }\n",
    )
    .write("src/bin/demo/value.h", "#define VALUE 1\n");
    for (name, value) in [("old", 17), ("new", 42)] {
        p.write(&format!("src/libs/{name}/driver.h"), "int driver(void);\n");
        p.write(
            &format!("src/libs/{name}/driver.c"),
            &format!("int driver(void) {{ return {value}; }}\n"),
        );
    }

    let run = |expected: &str, flags, extra: &[&str]| {
        let out = Command::new(easypp())
            .args(["run", "demo", "--release", "-j4"])
            .args(extra)
            .current_dir(&p.dir)
            .env("CC", &compiler)
            .env("CFLAGS", flags)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), expected);
        fs::read_to_string(p.dir.join("probes"))
            .unwrap()
            .lines()
            .count()
    };

    assert_eq!(run("17", "-DOPTION=1", &[]), 2);
    assert!(p.exists("targets-probes-overlapped"));
    assert_eq!(run("17", "-DOPTION=1", &[]), 2);
    assert_eq!(run("17", "-DOPTION=1", &["--no-cache"]), 4);
    p.write("src/bin/demo/value.h", "#define VALUE 2\n");
    assert_eq!(run("17", "-DOPTION=1", &[]), 5);
    assert_eq!(run("17", "-DOPTION=1", &[]), 5);

    p.write("src/bin/demo/optional.h", "");
    assert_eq!(run("42", "-DOPTION=1", &[]), 7);
    assert_eq!(run("42", "-DOPTION=1", &[]), 7);
    assert_eq!(run("42", "-DOPTION=2", &[]), 9);
    assert_eq!(run("42", "-DOPTION=2", &[]), 9);

    // Drop a dependency from an otherwise parseable probe record.
    let path = p.dir.join("build/release/macro-includes.json");
    let before = fs::read_to_string(&path).unwrap();
    let damaged = before.replace("new/driver.h", "old/driver.h");
    assert_ne!(damaged, before);
    fs::write(path, damaged).unwrap();
    assert_eq!(run("42", "-DOPTION=2", &[]), 11);
    assert_eq!(run("42", "-DOPTION=2", &[]), 11);
}

#[test]
fn static_archives_can_run_concurrently_before_linking() {
    use std::os::unix::fs::PermissionsExt;

    let p = Project::temporary("parallel-archives");
    p.write("src/libs/base/base.h", "int base(void);\n")
        .write(
            "src/libs/base/base.c",
            "#include \"base.h\"\nint base(void) { return 41; }\n",
        )
        .write("src/libs/derived/derived.h", "int derived(void);\n")
        .write(
            "src/libs/derived/derived.c",
            "#include \"derived.h\"\n#include \"base/base.h\"\nint derived(void) { return base() + 1; }\n",
        )
        .write(
            "src/bin/main.c",
            "#include \"derived/derived.h\"\nint main(void) { return derived() != 42; }\n",
        );

    let archiver = easypp_core::process::executable_in_path("llvm-ar")
        .or_else(|| easypp_core::process::executable_in_path("ar"))
        .unwrap();
    p.write(
        "tools/llvm-ar",
        r#"#!/bin/sh
if mkdir archive-active 2>/dev/null; then
    tries=0
    while [ ! -f archives-overlapped ] && [ "$tries" -lt 100 ]; do
        sleep 0.02
        tries=$((tries + 1))
    done
    rmdir archive-active
else
    touch archives-overlapped
fi
exec "$ARCHIVER" "$@"
"#,
    );
    fs::set_permissions(
        p.dir.join("tools/llvm-ar"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let path = std::env::join_paths(
        std::iter::once(p.dir.join("tools"))
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let run = || {
        let out = Command::new(easypp())
            .args(["run", "--release", "-j2"])
            .current_dir(&p.dir)
            .env("ARCHIVER", &archiver)
            .env("PATH", &path)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
        text(&out)
    };

    let first = run();
    assert!(p.exists("archives-overlapped"), "{first}");
    assert!(first.contains("Linking build/release/bin/main"), "{first}");
    let warm = run();
    assert!(
        !warm.contains("Archiving") && !warm.contains("Linking"),
        "{warm}"
    );
}

#[test]
fn macro_probes_overlap_across_libraries_and_executables() {
    let p = Project::temporary("batched-macro-includes");
    let compiler = probe_tracking_compiler(&p);
    for (name, value) in [("left", 41), ("right", 42)] {
        p.write(
            &format!("src/libs/{name}/driver.h"),
            &format!("int {name}(void);\n"),
        )
        .write(
            &format!("src/libs/{name}/config.h"),
            &format!("#define VALUE {value}\n"),
        )
        .write(
            &format!("src/libs/{name}/driver.c"),
            &format!(
                "#define CONFIG_HEADER \"config.h\"\n#include CONFIG_HEADER\n\
                 int {name}(void) {{ return VALUE; }}\n"
            ),
        );
    }
    for (directory, name, value) in [("bin", "left", 41), ("tests", "right", 42)] {
        p.write(
            &format!("src/{directory}/{name}.c"),
            &format!(
                "#define DRIVER_HEADER \"{name}/driver.h\"\n#include DRIVER_HEADER\n\
                 int main(void) {{ return {name}() != {value}; }}\n"
            ),
        );
    }
    let run = |args: &[&str]| {
        let out = Command::new(easypp())
            .args(args)
            .current_dir(&p.dir)
            .env("CC", &compiler)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
        text(&out)
    };

    let first = run(&["-j2", "info", "--release"]);
    assert!(p.exists("libs-probes-overlapped"), "{first}");
    assert!(p.exists("targets-probes-overlapped"), "{first}");
    assert!(!p.exists("build/release/bin/left"));
    let build = || run(&["build", "--release", "--binaries", "--tests", "-j2"]);
    build();
    assert!(p.exists("build/release/bin/left"));
    assert!(p.exists("build/release/tests/right"));
    build();
    let probes = fs::read_to_string(p.dir.join("probes")).unwrap();
    assert_eq!(probes.lines().count(), 4, "{probes}");
}

#[test]
fn visibility_follows_header_edits_and_macro_expansion() {
    let p = Project::temporary("visibility-edits");
    p.write(
        "src/libs/types/types.hpp",
        "#pragma once\nstruct Value {};\n",
    )
    .write(
        "src/libs/wrapper/wrapper.hpp",
        "#include <types/types.hpp>\n",
    )
    .write("src/libs/api/api.hpp", "int value();\n")
    .write(
        "src/libs/api/api.cpp",
        "#include <wrapper/wrapper.hpp>\nint value() { return 1; }\n",
    )
    .write(
        "src/bin/client.cpp",
        "#include <api/api.hpp>\nint main() { return value() != 1; }\n",
    );
    let export = || {
        p.ok(&["export-cmake", "--force"]);
        let read = |dir: &str| fs::read_to_string(p.dir.join(dir).join("CMakeLists.txt")).unwrap();
        assert!(
            read("src/libs/wrapper").contains("target_link_libraries(wrapper INTERFACE types)")
        );
        read("src/libs/api")
    };
    assert!(export().contains("target_link_libraries(api PRIVATE wrapper)"));
    p.write(
        "src/libs/api/api.hpp",
        "#include <wrapper/wrapper.hpp>\nint value();\n",
    );
    assert!(export().contains("target_link_libraries(api PUBLIC wrapper)"));
    p.write("src/libs/api/api.hpp", "int value();\n");
    assert!(export().contains("target_link_libraries(api PRIVATE wrapper)"));
    p.write(
        "src/libs/api/api.hpp",
        "#define HEADER <wrapper/wrapper.hpp>\n#include HEADER\nint value();\n",
    );
    // The compiler reports the full include closure, including types.hpp.
    assert!(export().contains("target_link_libraries(api PUBLIC types wrapper)"));
    p.write(
        "src/libs/api/api.hpp",
        "#define HEADER <stddef.h>\n#include HEADER\nint value();\n",
    );
    assert!(export().contains("target_link_libraries(api PRIVATE wrapper)"));
}
