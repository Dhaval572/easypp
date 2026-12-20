use super::support::*;

#[test]
fn refuses_sudo_before_touching_the_project() {
    let p = Project::temporary("refuse-sudo");
    for (marker, value) in [
        ("SUDO_UID", "1000"),
        ("SUDO_USER", "builder"),
        ("SUDO_COMMAND", "easypp new created"),
    ] {
        let output = Command::new(easypp())
            .args(["new", "created"])
            .current_dir(p.dir.parent().unwrap())
            .env_remove("SUDO_UID")
            .env_remove("SUDO_USER")
            .env_remove("SUDO_COMMAND")
            .env(marker, value)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(text(&output).contains("easypp does not run through sudo"));
        assert!(!p.dir.parent().unwrap().join("created").exists());
    }
}

#[test]
fn help_exposes_nested_commands_and_command_specific_options() {
    let p = Project::new("help");
    assert!(p.ok(&[]).contains("easypp help deps add"));
    for flags in [
        &["--release"][..],
        &["--env", "missing.env"],
        &["--target", "arm-none-eabi"],
    ] {
        let out = p.run(flags);
        assert_eq!(out.status.code(), Some(2), "{}", text(&out));
        assert!(text(&out).contains("subcommand"), "{}", text(&out));
    }
    for args in [["--release"], ["hpc"]] {
        assert!(!p.fails(&args).contains("hpc-probe"));
    }
    let dependencies = p.ok(&["deps", "--help"]);
    assert!(dependencies.contains("add") && dependencies.contains("install"));
    let add = p.ok(&["help", "deps", "add"]);
    for argument in [
        "<PACKAGE>",
        "--conan",
        "--vcpkg",
        "--spack",
        "--mxe",
        "--build-missing",
    ] {
        assert!(add.contains(argument), "missing {argument} in {add}");
    }
    let completions = p.ok(&["completions", "bash"]);
    assert!(completions.contains("_easypp") && completions.contains("run"));
    assert!(p.ok(&["test", "--help"]).contains("--timeout"));
    assert!(!p.ok(&["run", "--help"]).contains("--timeout"));
    assert!(p.fails(&["build", "-j0"]).contains("0"));
    let root = p.ok(&[]);
    assert!(!root.contains("--kernel-build"));
    let info = p.ok(&["info", "--help"]);
    assert!(
        info.contains("implies --check") && info.contains("--board"),
        "{info}"
    );
    assert!(
        info.contains("--jobs") && !info.contains("--no-provision"),
        "{info}"
    );
    assert!(
        p.fails(&["info", "--no-provision"])
            .contains("does not apply to easypp info")
    );
    for action in ["lint", "export-cmake", "watch"] {
        assert!(!p.ok(&[action, "--help"]).contains("--no-provision"));
    }
    let build = p.ok(&["build", "--help"]);
    assert!(build.contains("--kernel-build"));
    for section in ["Build options:", "Environment:", "Targets:"] {
        assert!(build.contains(section), "{build}");
    }
    assert!(!p.ok(&["help", "new"]).contains("--release"));
    assert!(!p.ok(&["jobs", "logs", "--help"]).contains("--jobs"));
    assert!(p.ok(&["jobs", "submit", "--help"]).contains("--jobs"));
    assert!(p.ok(&["deps", "add", "--help"]).contains("--target"));
    for args in [
        &["--release", "new", "unused"][..],
        &["new", "unused", "--release"],
        &["jobs", "logs", "--release"],
        &["--release", "jobs", "logs"],
    ] {
        assert!(p.fails(args).contains("--release does not apply"));
    }
    assert!(!p.exists("unused"));
    for removed in [
        "init", "doctor", "status", "logs", "submit", "archive", "restore", "cancel", "--watch",
        "--search", "--new",
    ] {
        p.fails(&[removed, "--help"]);
    }
    p.fails(&["build", "--test"]);
    p.fails(&["deps", "install", "--", "--build=missing"]);
}

#[test]
fn repeated_options_across_commands_fail_before_project_changes() {
    let p = Project::temporary("repeated-options");
    p.write("build/debug/keep", "important");
    for args in [
        &["--environment", "lab", "clean", "--environment=local"][..],
        &["--linkage=shared", "clean", "--linkage", "static"],
        &["--env", "first", "deps", "install", "--env", "second"],
        &["jobs", "-j1", "submit", "--jobs", "2"],
        &["-r", "build", "--release"],
    ] {
        let out = p.run(args);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {}", text(&out));
        assert!(text(&out).contains("multiple times"), "{}", text(&out));
        assert!(p.exists("build/debug/keep"));
    }
    p.write(
        "src/bin/main.c",
        "#include <stdio.h>\nint main(int argc, char **argv) { if (argc > 1) puts(argv[1]); }\n",
    );
    assert!(
        p.ok(&["-r", "run", "--", "--release"])
            .contains("--release")
    );
}

#[test]
fn dependency_options_reject_incompatible_requests_before_project_setup() {
    let p = Project::temporary("deps-options");
    p.write("src/bin/main.c", "int main() {}\n")
        .write("easypp.conf", "invalid TOML");
    for action in ["add", "install"] {
        let help = p.ok(&["deps", action, "--help"]);
        for flag in ["--linkage", "--no-cache", "--no-sanitize", "--no-provision"] {
            assert!(!help.contains(flag), "{help}");
        }
        assert!(
            help.contains("--environment") && help.contains("--target"),
            "{help}"
        );
    }
    assert!(p.ok(&["install", "--help"]).contains("--linkage"));
    for args in [
        &["--no-provision", "deps", "install"][..],
        &["deps", "--no-provision", "add", "fmt/11"],
        &["deps", "install", "--no-provision"],
    ] {
        assert!(p.fails(args).contains("cannot be used with --no-provision"));
    }
    for provider in ["--spack", "--vcpkg", "--mxe"] {
        let out = p.fails(&["deps", "add", provider, "fmt", "--build-missing"]);
        assert!(
            out.contains(provider) && out.contains("--build-missing"),
            "{out}"
        );
    }
    assert!(!p.exists("build"));
}

#[test]
fn new_project_builds_runs_and_tests() {
    let p = Project::new("new");
    assert!(p.ok(&["run"]).contains("Hello, world!"));
    assert!(p.ok(&["test"]).contains("1 passed; 0 failed"));
    assert!(p.exists("compile_commands.json"));
    assert!(p.exists(".clang-format") && p.exists(".clang-tidy"));
    assert!(
        fs::read_to_string(p.dir.join(".gitignore"))
            .unwrap()
            .lines()
            .any(|line| line == "/.cache/")
    );
    assert!(p.ok(&["--version"]).starts_with("easypp "));
}

#[test]
fn beginner_assignment_walkthrough() {
    let p = Project::temporary("beginner");
    p.write(
        "src/bin/main.cpp",
        "#include <iostream>\nint main() { std::cout << 42 << '\\n'; }\n",
    );
    assert!(p.ok(&["run"]).contains("42"));

    p.write(
        "src/libs/score/score.hpp",
        "#pragma once\nint score(int points);\n",
    );
    p.write(
        "src/bin/main.cpp",
        "#include <iostream>\n#include \"score.hpp\"\nint main() { std::cout << score(21) << '\\n'; }\n",
    );
    let missing = p.fails(&["run"]);
    assert!(missing.contains("fatal error"), "{missing}");
    assert!(missing.contains("include it with its folder"), "{missing}");

    p.write(
        "src/bin/main.cpp",
        "#include <iostream>\n#include \"score/score.hpp\"\nint main() { std::cout << score(21) << '\\n'; }\n",
    );
    let undefined = p.fails(&["run"]);
    assert!(
        undefined.contains("src/libs/score/score.hpp but no .cpp file defines it"),
        "{undefined}"
    );
    assert!(
        undefined.contains("Project libraries selected for this target: score."),
        "{undefined}"
    );
    assert!(undefined.contains("--verbose"), "{undefined}");

    p.write(
        "src/libs/score/score.cpp",
        "#include \"score.hpp\"\nint score(int points) { return points * 2; }\n",
    );
    p.write(
        "src/tests/score_test.cpp",
        "#include \"score/score.hpp\"\nint main() { return score(21) == 42 ? 0 : 1; }\n",
    );
    assert!(p.ok(&["run"]).contains("42"));
    assert!(p.ok(&["test"]).contains("1 passed; 0 failed"));
}

#[test]
fn scaffold_preserves_existing_symlinks() {
    use std::os::unix::fs::symlink;

    let p = Project::temporary("scaffold-links");
    fs::create_dir(&p.dir).unwrap();
    let missing = p.dir.join("missing");
    symlink(&missing, p.dir.join("linked-project")).unwrap();
    assert!(
        p.fails(&["new", "linked-project"])
            .contains("already exists")
    );
    assert!(!missing.exists());

    symlink(&missing, p.dir.join("src")).unwrap();
    assert!(p.fails(&["new", "."]).contains("src/ already exists"));
    p.remove("src");

    symlink(&missing, p.dir.join(".clang-format")).unwrap();
    p.ok(&["new", "."]);
    assert_eq!(fs::read_link(p.dir.join(".clang-format")).unwrap(), missing);
    assert!(!missing.exists());
    assert!(p.exists("src/bin/hello.cpp"));
}

#[test]
fn completions_follow_visible_options_without_loading_the_project() {
    let p = Project::new("completions");
    p.write(".env", "malformed assignment\n");
    for shell in ["bash", "zsh", "fish", "powershell", "elvish"] {
        let out = p.run(&["completions", shell]);
        assert!(out.status.success(), "{shell}: {}", text(&out));
        assert!(out.stderr.is_empty(), "{}", text(&out));
        assert!(text(&out).contains("easypp"), "{shell}");
    }
    let script = p.ok(&["completions", "bash"]);
    p.write("completion.bash", &script);
    let out = Command::new("bash")
        .current_dir(&p.dir)
        .args([
            "--noprofile",
            "--norc",
            "-c",
            r#"
source ./completion.bash || exit 1
suggests() {
    COMP_WORDS=(easypp "$1" "$2")
    COMP_CWORD=2
    _easypp easypp "$2" "$1"
    [[ " ${COMPREPLY[*]} " == *" $2 "* ]]
}
suggests new --example && ! suggests new --release &&
suggests build --release && ! suggests run --kernel-build &&
suggests run --backend && ! suggests completions --linkage
"#,
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
}

#[test]
fn completion_output_errors_are_reported_without_panicking() {
    let out = Command::new(easypp())
        .args(["completions", "bash"])
        .stdout(fs::File::options().write(true).open("/dev/full").unwrap())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(
        text(&out).contains("cannot write completions"),
        "{}",
        text(&out)
    );
}

#[test]
fn unambiguous_command_prefixes_preserve_the_full_commands() {
    let p = Project::new("prefixes");
    assert_eq!(p.ok(&["r", "--help"]), p.ok(&["run", "--help"]));
    assert_eq!(
        p.ok(&["deps", "i", "--help"]),
        p.ok(&["deps", "install", "--help"])
    );
    assert_eq!(p.run(&["c", "--help"]).status.code(), Some(2));
}
