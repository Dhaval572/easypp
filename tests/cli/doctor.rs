use super::support::*;

#[test]
fn fresh_checkouts_reuse_host_discovery_with_the_same_toolchain() {
    use std::os::unix::fs::PermissionsExt;

    let Some(compiler) = easypp_core::process::executable_in_path("clang") else {
        return;
    };
    let shared = Project::temporary("shared-toolchain-host");
    shared.write(
        "clang",
        "#!/bin/sh\nprintf 'probe\\n' >> \"$HOST_PROBES\"\nexec \"$REAL_CLANG\" \"$@\"\n",
    );
    shared.write(
        "pc/fixture.pc",
        "Name: fixture\nDescription: fixture\nVersion: 1\n",
    );
    fs::set_permissions(shared.dir.join("clang"), fs::Permissions::from_mode(0o755)).unwrap();
    let log = shared.dir.join("probe.log");
    let run = |project: &Project, args: &[&str]| {
        let out = Command::new(easypp())
            .current_dir(&project.dir)
            .env("XDG_CACHE_HOME", shared.dir.join("cache"))
            .env("CC", shared.dir.join("clang"))
            .env("REAL_CLANG", &compiler)
            .env("HOST_PROBES", &log)
            .env_remove("CPPFLAGS")
            .env_remove("CFLAGS")
            .env_remove("CXXFLAGS")
            .env_remove("LDFLAGS")
            .env_remove("CPATH")
            .env_remove("C_INCLUDE_PATH")
            .env_remove("CPLUS_INCLUDE_PATH")
            .env_remove("LIBRARY_PATH")
            .env_remove("PKG_CONFIG_PATH")
            .env("PKG_CONFIG_LIBDIR", shared.dir.join("pc"))
            .env_remove("COMPILER_PATH")
            .args(["info", "--release"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
    };
    let one = Project::temporary("shared-toolchain-first");
    let two = Project::temporary("shared-toolchain-second");
    one.write("src/bin/main.c", "int main(void) {}\n");
    two.write("src/bin/main.c", "int main(void) {}\n");
    run(&one, &[]);
    let first = fs::read_to_string(&log).unwrap();
    assert!(!first.is_empty());
    run(&two, &[]);
    assert_eq!(fs::read_to_string(&log).unwrap(), first);
    shared.write(
        "pc/fixture.pc",
        "Name: fixture\nDescription: fixture\nVersion: 2.0\n",
    );
    let three = Project::temporary("shared-toolchain-invalidated");
    three.write("src/bin/main.c", "int main(void) {}\n");
    run(&three, &[]);
    let invalidated = fs::read_to_string(&log).unwrap();
    assert!(invalidated.len() > first.len());
    run(&two, &["--no-cache"]);
    assert!(fs::read_to_string(&log).unwrap().len() > invalidated.len());
}

#[test]
fn doctor_checks_the_toolchain_inside_and_outside_projects() {
    let standalone = Project::temporary("doctor-standalone");
    fs::create_dir(&standalone.dir).unwrap();
    assert!(standalone.ok(&["doctor"]).contains("local toolchain"));
    assert!(!standalone.exists("build"));

    let project = Project::new("doctor");
    project
        .write("src/bin/config.h", "#define VALUE 42\n")
        .write(
            "src/bin/hello.cpp",
            "#define CONFIG_HEADER \"config.h\"\n#include CONFIG_HEADER\n\
             int main() { return VALUE != 42; }\n",
        );
    let report = project.ok(&["doctor"]);
    assert!(
        report.contains("C++23 standard library and linker"),
        "{report}"
    );
    assert!(report.contains("1 executable(s)"), "{report}");
    assert!(!project.exists("build") && !project.exists("compile_commands.json"));
}

#[test]
fn doctor_explains_installed_header_providers_and_alternatives() {
    if !have("pkg-config") {
        return;
    }
    let p = Project::temporary("doctor-explain");
    p.write(
        "src/bin/main.cpp",
        "#include \"bridge.hpp\"\n#include <auditfixture.h>\n#include <missing_doctor_fixture_xyz.h>\nint main() {}\n",
    );
    p.write("src/bin/bridge.hpp", "#include <auditfixture.h>\n");
    for version in [1, 2] {
        p.write(&format!("include/audit-{version}.0/auditfixture.h"), "");
        p.write(&format!("pc/audit{version}.pc"), &format!(
            "Name: audit{version}\nDescription: Doctor fixture\nVersion: {version}.0\nCflags: -I${{pcfiledir}}/../include/audit-{version}.0\n"
        ));
    }
    let output = Command::new(easypp())
        .args(["doctor", "--explain"])
        .current_dir(&p.dir)
        .env("PKG_CONFIG_PATH", p.dir.join("pc"))
        .env("LOADEDMODULES", "compiler/1:math/2")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output));
    let diagnostics = text(&output);
    for expected in [
        "#include <auditfixture.h>",
        "Used by src/bin/bridge.hpp",
        "Used by src/bin/main.cpp",
        "package header match ranked by include path specificity and version",
        "Provider audit2",
        "Version 2.0",
        "/pc/audit2.pc",
        "Other installed packages with this header",
        "#include <missing_doctor_fixture_xyz.h>",
        "no compiler header or eligible package supplied this include",
        "compiler/1, math/2",
    ] {
        assert!(diagnostics.contains(expected), "{diagnostics}");
    }
    let audit = diagnostics
        .split_once("#include <auditfixture.h>")
        .unwrap()
        .1
        .split_once("#include <missing_doctor_fixture_xyz.h>")
        .unwrap()
        .0;
    assert!(audit.contains("Used by src/bin/bridge.hpp"));
    assert!(audit.contains("Used by src/bin/main.cpp"));
    assert!(audit.lines().any(|line| line.contains("Provider header")
        && line.ends_with("/include/audit-2.0/auditfixture.h")));
    assert!(
        audit.lines().any(|line| line.contains("audit1 at")
            && line.ends_with("/include/audit-1.0/auditfixture.h"))
    );
    assert_eq!(diagnostics.matches("#include <auditfixture.h>").count(), 1);
    assert!(!p.exists("build"));
}

#[test]
fn pins_an_exact_header_provider_across_cached_builds() {
    if !have("pkg-config") {
        return;
    }
    let project = Project::temporary("pinned-provider");
    project
        .write(
            "src/bin/check.cpp",
            "#include <choicefixture.h>\n#include <aaa_otherfixture.h>\n#include <cstdio>\nextern \"C\" int library_provider();\nint main() { if (library_provider() != PROVIDER) return 1; std::printf(\"provider %d\\n\", PROVIDER); }\n",
        )
        .write("sdk/choice-1.0/choicefixture.h", "#define PROVIDER 1\n")
        .write("sdk/choice-2.0/choicefixture.h", "#define PROVIDER 2\n")
        .write("sdk/choice-2.0/aaa_otherfixture.h", "");
    for (name, version) in [("z-choice", 1), ("a-choice", 2)] {
        let directory = format!("sdk/choice-{version}.0");
        project.write(
            &format!("{directory}/choice.c"),
            &format!("int library_provider(void) {{ return {version}; }}\n"),
        );
        let library = easypp_core::toolchain::host(easypp_core::source::Lang::C)
            .command()
            .current_dir(project.dir.join(&directory))
            .args(["-shared", "-fPIC", "choice.c", "-o", "libchoicefixture.so"])
            .output()
            .unwrap();
        assert!(library.status.success(), "{}", text(&library));
        project.write(
            &format!("pc/{name}.pc"),
            &format!("Name: {name}\nDescription: Provider fixture\nVersion: {version}\nroot=${{pcfiledir}}/../{directory}\nCflags: -I${{root}}\nLibs: -L${{root}} -Wl,-rpath,${{root}} -lchoicefixture\n"),
        );
    }
    let invoke = |args: &[&str], pin: &str| {
        Command::new(easypp())
            .current_dir(&project.dir)
            .env("PKG_CONFIG_LIBDIR", project.dir.join("pc"))
            .env_remove("PKG_CONFIG_PATH")
            .env("EASYPP_HEADER_PROVIDERS", pin)
            .args(args)
            .output()
            .unwrap()
    };
    let run = ["run", "--release"];
    let pin = r#"{"choicefixture.h":"z-choice"}"#;
    for (selection, expected) in [("", "provider 2"), (pin, "provider 1"), ("", "provider 2")] {
        let output = invoke(&run, selection);
        assert!(output.status.success(), "{}", text(&output));
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), expected);
    }
    let explanation = invoke(&["doctor", "--explain"], pin);
    let diagnostics = text(&explanation);
    assert!(explanation.status.success(), "{diagnostics}");
    assert!(
        diagnostics.contains("provider pinned by EASYPP_HEADER_PROVIDERS"),
        "{diagnostics}"
    );
    assert!(diagnostics.contains("Provider z-choice"), "{diagnostics}");
    assert!(
        diagnostics.contains("/sdk/choice-1.0/choicefixture.h"),
        "{diagnostics}"
    );
    let output = invoke(&["build", "--release", "--report"], pin);
    assert!(output.status.success(), "{}", text(&output));
    let frozen = [
        "build",
        "--release",
        "--frozen",
        "build/release/build-report.json",
    ];
    let output = invoke(&frozen, pin);
    assert!(output.status.success(), "{}", text(&output));
    let output = invoke(&frozen, "");
    assert!(!output.status.success(), "{}", text(&output));
    assert!(!text(&output).contains("Compiling"), "{}", text(&output));

    for (pin, message) in [
        (r#"{"choicefixture.h":"z_choice"}"#, "is unavailable"),
        (
            r#"{"aaa_otherfixture.h":"z-choice"}"#,
            "does not expose that header",
        ),
        ("not JSON", "must be a JSON object"),
    ] {
        let output = invoke(&run, pin);
        let diagnostics = text(&output);
        assert!(!output.status.success(), "{diagnostics}");
        assert!(diagnostics.contains(message), "{diagnostics}");
        assert!(!diagnostics.contains("Compiling"), "{diagnostics}");
    }
}

#[test]
fn doctor_reports_missing_cuda_and_conan_without_installing_or_building() {
    let project = Project::new("doctor-missing");
    project.write("src/bin/kernel.cu", "int main() { return 0; }\n");
    project.write("conanfile.txt", "[requires]\nzlib/1.3.1\n");
    let tools = project.dir.join("empty-path");
    fs::create_dir(&tools).unwrap();
    let out = Command::new(easypp())
        .arg("doctor")
        .current_dir(&project.dir)
        .env("PATH", tools)
        .output()
        .unwrap();
    assert!(!out.status.success());
    let report = text(&out);
    for diagnostic in [
        "Cannot run clang",
        "Conan 2 is missing",
        "CUDA sources require nvcc",
    ] {
        assert!(report.contains(diagnostic), "{report}");
    }
    assert!(!project.exists("build") && !project.exists("compile_commands.json"));
}
