use super::support::*;

#[test]
fn module_scanner_cache_tracks_compiler_reported_headers() {
    use std::os::unix::fs::PermissionsExt;

    let Some(scanner) = easypp_core::process::executable_in_path("clang-scan-deps") else {
        return;
    };
    let p = Project::temporary("cached-module-scanner");
    p.write("src/libs/math/math.cppm", "export module math;\nexport int answer() { return 42; }\n")
        .write("src/libs/other/other.cppm", "export module other;\nexport int answer() { return 7; }\n")
        .write("src/bin/imports.hpp", "import math;\n")
        .write("src/bin/check.cpp", "#include \"imports.hpp\"\n#include <cstdio>\nint main() { std::printf(\"%d\\n\", answer()); }\n")
        .write(
            "tools/clang-scan-deps",
            "#!/bin/sh\nprintf 'scan\\n' >> \"$SCAN_LOG\"\nexec \"$REAL_SCANNER\" \"$@\"\n",
        );
    fs::set_permissions(
        p.dir.join("tools/clang-scan-deps"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let path = std::env::join_paths(
        std::iter::once(p.dir.join("tools"))
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let log = p.dir.join("scan.log");
    let invoke = |extra: &[&str]| {
        let out = Command::new(easypp())
            .current_dir(&p.dir)
            .env("PATH", &path)
            .env("SCAN_LOG", &log)
            .env("REAL_SCANNER", &scanner)
            .args(["run", "--release", "check"])
            .args(extra)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    let scans = || fs::read_to_string(&log).unwrap().lines().count();
    assert_eq!(invoke(&[]), "42");
    assert_eq!(scans(), 1);
    assert_eq!(invoke(&[]), "42");
    assert_eq!(scans(), 1);
    p.write("src/bin/imports.hpp", "import other;\n");
    assert_eq!(invoke(&[]), "7");
    assert_eq!(scans(), 2);
    assert_eq!(invoke(&["--no-cache"]), "7");
    assert_eq!(scans(), 3);
}

#[test]
fn named_modules_link_and_rebuild_importers() {
    let p = Project::new("cpp-modules");
    p.remove("src");
    let example = example_path("default/cpp/modules/src");
    assert!(
        Command::new("cp")
            .arg("-R")
            .arg(example)
            .arg(&p.dir)
            .status()
            .unwrap()
            .success()
    );
    let first = p.ok(&["run", "--release", "-j4"]);
    assert!(first.lines().any(|line| line == "35"), "{first}");
    assert!(!p.ok(&["build", "--release"]).contains("Compiling"));

    let interface = "src/libs/arithmetic/operations.cppm";
    p.write(
        interface,
        "export module arithmetic:operations;\nexport int double_value(int n) { return 3*n; }\n",
    );
    let updated = p.ok(&["run", "--release", "-j4"]);
    assert!(updated.lines().any(|line| line == "49"), "{updated}");
    assert!(updated.contains("Compiling src/bin/demo.cpp"), "{updated}");

    let bmi = "build/release/obj/libs/arithmetic/operations.cppm.o.pcm";
    p.remove(bmi);
    p.ok(&["build", "--release"]);
    assert!(p.exists(bmi));

    p.write(
        interface,
        "export module arithmetic:operations;\nimport report;\n",
    );
    assert!(
        p.fails(&["build", "--release"])
            .contains("module import cycle")
    );
}

#[test]
fn lint_prepares_headers_and_module_providers_without_compiling_importers() {
    let p = Project::temporary("lint-modules");
    p.write(
        "src/libs/math/math.cppm",
        "export module math;\nexport import <array>;\n",
    )
    .write(
        "src/bin/demo/value.hpp",
        "inline constexpr int value = 0;\n",
    )
    .write(
        "src/bin/demo/main.cpp",
        "import math;\nimport <array>;\nimport \"value.hpp\";\nint main() { return value; }\n",
    );
    // Only exercise editor preparation, independent of the installed clang-tidy.
    std::os::unix::fs::symlink("/bin/true", p.dir.join("clang-tidy")).unwrap();
    let path = std::env::join_paths(
        std::iter::once(p.dir.clone())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let lint = Command::new(easypp())
        .args(["lint", "--release", "-j4"])
        .env("PATH", path)
        .current_dir(&p.dir)
        .output()
        .unwrap();
    let log = text(&lint);
    assert!(lint.status.success(), "{log}");
    assert_eq!(
        log.matches("Precompiling header unit array").count(),
        1,
        "{log}"
    );
    assert!(log.contains("Precompiling header unit value.hpp"), "{log}");
    assert!(log.contains("Compiling src/libs/math/math.cppm"), "{log}");
    assert!(!log.contains("Compiling src/bin/demo/main.cpp"), "{log}");
    let build = p.ok(&["build", "--release"]);
    assert!(!build.contains("Precompiling"), "{build}");
    assert!(
        !build.contains("Compiling src/libs/math/math.cppm"),
        "{build}"
    );
    assert!(build.contains("Compiling src/bin/demo/main.cpp"), "{build}");
}

#[test]
fn header_units_rebuild_and_share_with_named_modules() {
    let p = Project::new("header-units");
    p.remove("src");
    let example = example_path("default/cpp/header-units/src");
    assert!(
        Command::new("cp")
            .arg("-R")
            .arg(example)
            .arg(&p.dir)
            .status()
            .unwrap()
            .success()
    );
    p.write(
        "src/libs/scale/arrays.cppm",
        "export module arrays;\nexport import <array>;\n",
    );
    let source = "src/bin/demo/main.cpp";
    let main = fs::read_to_string(p.dir.join(source))
        .unwrap()
        .replace("import <array>;", "import \"array\";");
    p.write(source, &format!("import arrays;\n{main}"));
    let header = "src/bin/demo/input.hpp";
    p.write(header, "inline constexpr int input = 21;\n");
    p.write("src/bin/demo/constants.hpp", "#include \"input.hpp\"\n");

    let first = p.ok(&["run", "--release", "-j4"]);
    assert_eq!(first.matches("Precompiling header unit array").count(), 1);
    assert!(!p.ok(&["build", "--release"]).contains("Precompiling"));

    p.write(header, "inline constexpr int input = 20 + 1;\n");
    let updated = p.ok(&["run", "--release", "-j4"]);
    assert!(updated.contains("Precompiling header unit constants.hpp"));
    assert!(updated.contains("Compiling src/bin/demo/main.cpp"));
    assert!(!updated.contains("Precompiling header unit array"));

    assert!(p.fails(&["export-cmake"]).contains("header units"));
}

#[test]
#[ignore = "requires a Clang-compatible standard library module manifest"]
fn standard_library_modules_build_on_demand() {
    let p = Project::new("std-module");
    p.remove("src");
    let example = example_path("default/cpp/std-module/src");
    assert!(
        Command::new("cp")
            .arg("-R")
            .arg(example)
            .arg(&p.dir)
            .status()
            .unwrap()
            .success()
    );

    let demo = p.ok(&["run", "--release", "-j4"]);
    assert!(demo.lines().any(|line| line == "42"), "{demo}");
    let outputs = || {
        fs::read_dir(p.dir.join("build/release/obj/standard-modules"))
            .unwrap()
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "pcm"))
            .count()
    };
    assert_eq!(outputs(), 1);
    assert!(p.ok(&["test", "--release", "-j4"]).contains("1 passed"));
    assert_eq!(outputs(), 2);
    assert!(!p.ok(&["build", "--release"]).contains("Compiling"));
}

#[test]
#[ignore = "requires clang-scan-deps"]
fn module_scanner_follows_headers_and_compiler_changes_rebuild_modules() {
    use std::os::unix::fs::PermissionsExt;

    let p = Project::temporary("module-scanner");
    p.write(
        "src/libs/math/math.cppm",
        "export module math;\nexport int answer() { return 42; }\n",
    );
    p.write(
        "src/bin/imports.hpp",
        "#ifdef NDEBUG\nimport math;\n#else\nimport debug_only;\n#endif\n",
    );
    p.write(
        "src/bin/check.cpp",
        "#include \"imports.hpp\"\nint main() { return answer() != 42; }\n",
    );
    p.ok(&["run", "--release"]);
    assert!(!p.ok(&["build", "--release"]).contains("Compiling"));
    assert!(p.fails(&["build"]).contains("debug_only"));

    let old = fs::read_to_string(p.dir.join("build/release/module-compiler")).unwrap();
    let compiler = Command::new("sh")
        .args(["-c", "command -v clang++"])
        .output()
        .unwrap();
    assert!(compiler.status.success());
    let compiler = std::str::from_utf8(&compiler.stdout).unwrap().trim();
    p.write(
        "tools/clang++",
        &format!("#!/bin/sh\nexec '{compiler}' \"$@\"\n"),
    );
    fs::set_permissions(
        p.dir.join("tools/clang++"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let original_path = std::env::var_os("PATH").unwrap();
    let path = std::env::join_paths(
        std::iter::once(p.dir.join("tools")).chain(std::env::split_paths(&original_path)),
    )
    .unwrap();
    let out = Command::new(easypp())
        .args(["build", "--release"])
        .current_dir(&p.dir)
        .env("PATH", path)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("Compiling src/libs/math/math.cppm"));
    assert!(text(&out).contains("Compiling src/bin/check.cpp"));
    assert_ne!(
        fs::read_to_string(p.dir.join("build/release/module-compiler")).unwrap(),
        old
    );
}

#[test]
fn ready_module_importer_can_compile_while_an_unrelated_module_is_building() {
    use std::os::unix::fs::PermissionsExt;

    let p = Project::temporary("module-ready-queue");
    p.write(
        "src/libs/modules/fast.cppm",
        "export module fast;\nexport int answer() { return 42; }\n",
    )
    .write(
        "src/libs/modules/slow.cppm",
        "export module slow;\nexport int unrelated() { return 0; }\n",
    )
    .write(
        "src/bin/main.cpp",
        "import fast;\nint main() { return answer() != 42; }\n",
    );
    p.write(
        "compiler",
        r#"#!/bin/sh
for arg do
    case "$arg" in
        src/libs/modules/slow.cppm)
            touch slow-started
            tries=0
            while [ ! -f importer-started ] && [ "$tries" -lt 150 ]; do
                sleep 0.02
                tries=$((tries + 1))
            done
            [ -f importer-started ] || exit 23
            ;;
        src/bin/main.cpp)
            tries=0
            while [ ! -f slow-started ] && [ "$tries" -lt 150 ]; do
                sleep 0.02
                tries=$((tries + 1))
            done
            [ -f slow-started ] || exit 24
            touch importer-started
            ;;
    esac
done
exec clang++ "$@"
"#,
    );
    let compiler = p.dir.join("compiler");
    fs::set_permissions(&compiler, fs::Permissions::from_mode(0o755)).unwrap();
    let run = || {
        Command::new(easypp())
            .args(["run", "--release", "-j2"])
            .current_dir(&p.dir)
            .env("CXX", &compiler)
            .output()
            .unwrap()
    };

    let first = run();
    assert!(first.status.success(), "{}", text(&first));
    assert!(p.exists("importer-started"));
    let warm = run();
    assert!(warm.status.success(), "{}", text(&warm));
    assert!(!text(&warm).contains("Compiling"));

    p.remove("importer-started");
    p.write(
        "src/libs/modules/fast.cppm",
        "export module fast;\n#error broken provider\n",
    );
    let failed = run();
    assert!(!failed.status.success(), "{}", text(&failed));
    assert!(
        text(&failed).contains("broken provider"),
        "{}",
        text(&failed)
    );
    assert!(!p.exists("importer-started"));
}

#[test]
fn visibility_distinguishes_module_interfaces_from_implementation_units() {
    let p = Project::temporary("module-visibility");
    p.write(
        "src/libs/types/types.cppm",
        "export module types;\nexport struct Value {};\n",
    )
    .write(
        "src/libs/helper/helper.cppm",
        "export module helper;\nexport int compute() { return 42; }\n",
    )
    .write(
        "src/libs/api/api.cppm",
        "export module api;\nexport import types;\nexport int answer();\n",
    )
    .write(
        "src/libs/api/api.cpp",
        "module api;\nimport helper;\nint answer() { return compute(); }\n",
    )
    .write(
        "src/bin/check.cpp",
        "import api;\nint main() { return answer() != 42; }\n",
    );
    p.ok(&["run", "--release"]);
    p.ok(&["export-cmake"]);
    let cmake = fs::read_to_string(p.dir.join("src/libs/api/CMakeLists.txt")).unwrap();
    assert!(
        cmake.contains("target_link_libraries(api PUBLIC types)"),
        "{cmake}"
    );
    assert!(
        cmake.contains("target_link_libraries(api PRIVATE helper)"),
        "{cmake}"
    );
}
