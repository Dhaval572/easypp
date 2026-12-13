use super::support::*;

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
    assert!(
        text(&out).contains("tests passed out of 2"),
        "{}",
        text(&out)
    );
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
