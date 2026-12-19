use super::support::*;

#[cfg(unix)]
#[test]
fn conan_rejects_a_linked_metadata_directory() {
    let p = Project::new("linked-conan");
    let outside = tempfile::tempdir().unwrap();
    p.write("conanfile.txt", "[requires]\n");
    fs::create_dir(p.dir.join("build")).unwrap();
    std::os::unix::fs::symlink(outside.path(), p.dir.join("build/conan")).unwrap();

    let diagnostics = p.fails(&["build", "--release"]);
    assert!(
        diagnostics.contains("invalid Conan directory"),
        "{diagnostics}"
    );
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
}

#[test]
fn discovers_conan_metadata_for_the_selected_profile() {
    let p = Project::new("conan-pc");
    p.remove("src/bin/hello.cpp");
    p.write(
        "src/bin/probe.cpp",
        "#include <easypp_probe.h>\nint main() { return probe() == 42 ? 0 : 1; }\n",
    );
    let prefix = p.dir.join("dependency with spaces");
    p.write(
        "dependency with spaces/include/easypp_probe.h",
        "extern \"C\" int probe(void);\n",
    );
    p.write(
        "dependency with spaces/probe.c",
        "int probe(void) { return 42; }\n",
    );
    assert!(
        Command::new("clang")
            .args(["-shared", "-fPIC", "probe.c", "-o", "libeasypp_probe.so"])
            .current_dir(&prefix)
            .status()
            .unwrap()
            .success()
    );
    let pc = "build/conan/release/easypp-probe.pc";
    let metadata = format!(
        "prefix={}\nName: easypp-probe\nDescription: Conan metadata fixture\nVersion: 1\nCflags: -I\"${{prefix}}/include\"\nLibs: -L\"${{prefix}}\" -leasypp_probe\n",
        prefix.display()
    );
    // Another component can expose the same include directory.
    p.write(
        "build/conan/release/another-component.pc",
        &metadata.replace("-leasypp_probe", "-lwrong_component"),
    );
    p.write(pc, &metadata);
    assert!(
        p.ok(&["info", "--release"])
            .contains("easypp-probe (Conan)")
    );
    p.ok(&["run", "probe", "--release"]);
    assert!(!p.ok(&["info"]).contains("easypp-probe (Conan)"));
    p.write(
        pc,
        &metadata.replace("-leasypp_probe", "-lmissing_easypp_probe"),
    );
    assert!(
        p.fails(&["build", "--release"])
            .contains("missing_easypp_probe")
    );
}

#[test]
fn rejects_conan_1_before_resolving_dependencies() {
    use std::os::unix::fs::PermissionsExt;

    let p = Project::new("conan-1");
    p.write("conanfile.txt", "[requires]\nfixture/1\n");
    p.write(
        "tools/conan",
        r#"#!/bin/sh
if [ "$1" = --version ]; then
    printf 'Conan version 1.66.0\n'
    exit 0
fi
: >conan-was-used
exit 1
"#,
    );
    fs::set_permissions(p.dir.join("tools/conan"), fs::Permissions::from_mode(0o755)).unwrap();
    let original_path = std::env::var_os("PATH").unwrap();
    let path = std::env::join_paths(
        std::iter::once(p.dir.join("tools")).chain(std::env::split_paths(&original_path)),
    )
    .unwrap();
    let out = Command::new(easypp())
        .args(["deps", "install"])
        .current_dir(&p.dir)
        .env("PATH", path)
        .output()
        .unwrap();
    assert!(!out.status.success(), "{}", text(&out));
    assert!(!p.exists("conan-was-used"));
    let diagnostic = text(&out);
    assert!(diagnostic.contains("Conan 2 is required"), "{diagnostic}");
    assert!(diagnostic.contains("Conan version 1.66.0"), "{diagnostic}");
}

#[test]
fn bootstraps_and_validates_conan_from_an_absolute_binary_directory() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let p = Project::new("conan-bootstrap");
    p.write("conanfile.txt", "[requires]\nfixture/1\n");
    p.write(
        "tools/pipx",
        r#"#!/bin/sh
set -eu
[ "$PWD" = / ]
case "$1" in
    environment) printf '%s\n' "$PIPX_BIN_DIR" ;;
    install)
        [ "$2" = 'conan>=2,<3' ]
        /bin/cp "$CONAN_FIXTURE" "$PIPX_BIN_DIR/conan"
        ;;
    *) exit 1 ;;
esac
"#,
    );
    p.write(
        "conan-fixture",
        r#"#!/bin/sh
set -eu
case "$1" in
    --version) printf 'Conan version 2.0.0\n' ;;
    profile) exit 0 ;;
    install)
        printf '%s\n' "$@" >install-args
        while [ "$1" != --output-folder ]; do shift; done
        /bin/mkdir -p "$2"
        printf 'Name: fixture\nDescription: test\nVersion: 1\n' >"$2/fixture.pc"
        ;;
    *) exit 1 ;;
esac
"#,
    );
    for script in ["tools/pipx", "conan-fixture"] {
        fs::set_permissions(p.dir.join(script), fs::Permissions::from_mode(0o755)).unwrap();
    }
    symlink("/bin/true", p.dir.join("tools/pkg-config")).unwrap();
    let bin = p.dir.join("pipx-bin");
    fs::create_dir(&bin).unwrap();
    let invoke = |args: &[&str], path: &Path| {
        Command::new(easypp())
            .args(args)
            .current_dir(&p.dir)
            .env("PATH", p.dir.join("tools"))
            .env("PIPX_BIN_DIR", path)
            .env("CONAN_FIXTURE", p.dir.join("conan-fixture"))
            .output()
            .unwrap()
    };
    let blocked = invoke(&["build", "--no-provision"], &bin);
    assert!(!blocked.status.success());
    assert!(text(&blocked).contains("Provisioning is disabled by --no-provision"));
    assert!(!p.exists("pipx-bin/conan"));

    let relative = invoke(&["deps", "install"], Path::new("pipx-bin"));
    assert!(!relative.status.success());
    assert!(text(&relative).contains("did not report an absolute executable directory"));
    assert!(!p.exists("pipx-bin/conan"));

    let absolute = invoke(&["deps", "install"], &bin);
    assert!(absolute.status.success(), "{}", text(&absolute));
    assert!(p.exists("pipx-bin/conan") && p.exists("build/conan/debug/fixture.pc"));
    let args = || fs::read_to_string(p.dir.join("install-args")).unwrap();
    assert!(!args().contains("--build=missing"));
    let missing = invoke(&["deps", "install", "--build-missing"], &bin);
    assert!(missing.status.success(), "{}", text(&missing));
    assert_eq!(
        args().lines().filter(|a| *a == "--build=missing").count(),
        1
    );
}

#[test]
fn build_installs_missing_and_changed_conan_dependencies() {
    use std::os::unix::fs::PermissionsExt;

    let p = Project::new("conan-auto-install");
    p.write("conanfile.txt", "[requires]\nfixture/1\n");
    // Stand in for Conan to check install calls without a remote or global profile.
    p.write(
        "tools/conan",
        r#"#!/bin/sh
set -eu
: >conan-started
if [ "$1" = --version ]; then printf 'Conan version 2.0.0\n'; exit 0; fi
if [ "$1" = profile ]; then exit 0; fi
[ "$1" = install ]
case "$2" in */.install/conanfile.txt) ;; *) exit 1 ;; esac
recipe=$2
shift 2
while [ "$#" -gt 0 ]; do
    case "$1" in
        --lockfile)
            case "$2" in */.install/conan.lock) ;; *) exit 1 ;; esac
            cmp conan.lock "$2"
            lock_seen=1
            shift ;;
        --lockfile=) [ ! -e conan.lock ]; lock_seen=1 ;;
        --output-folder) output=$2; shift ;;
    esac
    shift
done
[ "$lock_seen" = 1 ]
if [ -f slow-install ]; then
    printf 'Conan fixture is building\n'
    sleep 11
fi
if [ -f edit-manifest ]; then
    printf '[requires]\nfixture/4\n' >conanfile.txt
    [ "$(cat "$recipe")" = "$(printf '[requires]\nfixture/3')" ]
fi
mkdir -p "$output"
printf 'Name: fixture\nDescription: test\nVersion: 1\n' >"$output/fixture.pc"
cp "$output/fixture.pc" "$output/second.pc"
printf 'install\n' >>conan-calls
"#,
    );
    let conan = p.dir.join("tools/conan");
    fs::set_permissions(conan, fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::join_paths(
        std::iter::once(p.dir.join("tools"))
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let command = |args: &[&str]| {
        Command::new(easypp())
            .args(args)
            .current_dir(&p.dir)
            .env("PATH", &path)
            .output()
            .unwrap()
    };
    let build = || {
        let out = command(&["build", "--release"]);
        assert!(out.status.success(), "{}", text(&out));
        out
    };
    let calls = || {
        fs::read_to_string(p.dir.join("conan-calls"))
            .unwrap()
            .lines()
            .count()
    };
    let prefix = p.dir.join("install-prefix");
    for action in ["build", "run", "test", "debug", "install"] {
        let mut args = vec![action, "--release", "--no-provision"];
        if action == "install" {
            args.extend(["--prefix", prefix.to_str().unwrap()]);
        }
        let blocked = command(&args);
        assert!(!blocked.status.success(), "{action}: {}", text(&blocked));
        let diagnostics = text(&blocked);
        assert!(
            diagnostics.contains("Provisioning is disabled by --no-provision"),
            "{action}: {diagnostics}"
        );
        assert!(
            diagnostics.contains("easypp deps install --release"),
            "{action}: {diagnostics}"
        );
    }
    let explicit = command(&["deps", "install", "--no-provision", "--release"]);
    assert!(!explicit.status.success(), "{}", text(&explicit));
    assert!(text(&explicit).contains("cannot be used with --no-provision"));
    assert!(!p.exists("conan-started"));
    assert!(!p.exists("build/conan"));

    p.write("slow-install", "");
    let first = build();
    assert!(String::from_utf8_lossy(&first.stdout).contains("Conan fixture is building"));
    let diagnostics = text(&first);
    assert!(
        diagnostics.contains("Conan: still waiting for dependency installation for release"),
        "{diagnostics}"
    );
    p.remove("slow-install");
    assert_eq!(calls(), 1);
    let cached = build();
    assert!(!text(&cached).contains("Conan: still waiting"));
    assert_eq!(calls(), 1);
    p.remove("conan-started");
    let reused = command(&["build", "--release", "--no-provision", "--report"]);
    assert!(reused.status.success(), "{}", text(&reused));
    let frozen = command(&[
        "build",
        "--release",
        "--no-provision",
        "--frozen",
        "build/release/build-report.json",
    ]);
    assert!(frozen.status.success(), "{}", text(&frozen));
    assert!(!p.exists("conan-started"));

    p.write("conanfile.txt", "[requires]\nfixture/2\n");
    let stale = command(&["build", "--release", "--no-provision"]);
    assert!(!stale.status.success());
    assert!(text(&stale).contains("Conan metadata is missing or out of date"));
    assert!(!p.exists("conan-started"));
    build();
    assert_eq!(calls(), 2);

    p.write("conan.lock", "first revision");
    p.write(
        "build/conan/.install/packages/incomplete.pc",
        "partial install",
    );
    build();
    assert_eq!(calls(), 3);
    build();
    assert_eq!(calls(), 3);
    p.write("conan.lock", "second revision");
    build();
    assert_eq!(calls(), 4);
    p.remove("conan.lock");
    build();
    assert_eq!(calls(), 5);
    p.remove("build/conan/release/second.pc");
    build();
    assert_eq!(calls(), 6);
    assert!(p.exists("build/conan/release/second.pc"));
    if have("g++") {
        let output = Command::new(easypp())
            .args(["build", "--release"])
            .current_dir(&p.dir)
            .env("PATH", &path)
            .env("CXX", "g++")
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output));
        assert_eq!(calls(), 7);
    }

    p.write("edit-manifest", "");
    let add = Command::new(easypp())
        .args(["deps", "add", "fixture/3", "--release"])
        .current_dir(&p.dir)
        .env("PATH", &path)
        .output()
        .unwrap();
    assert!(!add.status.success());
    assert!(
        text(&add).contains("changed during installation"),
        "{}",
        text(&add)
    );
    assert_eq!(
        fs::read_to_string(p.dir.join("conanfile.txt")).unwrap(),
        "[requires]\nfixture/4\n"
    );
    assert_eq!(
        fs::read_to_string(p.dir.join("build/conan/release/conanfile.txt")).unwrap(),
        "[requires]\nfixture/2\n"
    );
}
