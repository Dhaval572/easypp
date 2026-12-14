use super::support::*;

fn invoke(project: &Project, args: &[&str]) -> Output {
    let path = std::env::join_paths(
        std::iter::once(project.dir.join("tools"))
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    Command::new(easypp())
        .args(args)
        .current_dir(&project.dir)
        .env("PATH", path)
        .env("VCPKG_DEFAULT_TRIPLET", "fixture-linux")
        .output()
        .unwrap()
}

fn fixture(project: &Project, name: &str, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let script = format!("tools/{name}");
    project
        .write(
            "src/bin/check.c",
            "#include <easypp_manager_probe.h>\nint main(void) { return probe() != 42; }\n",
        )
        .write("probe.h", "int probe(void);\n")
        .write("probe.c", "int probe(void) { return 42; }\n")
        .write(
            "tools/make-package",
            r#"#!/bin/sh
set -eu
prefix=$1
lib=$2
mkdir -p "$prefix/include" "$lib/pkgconfig"
cp probe.h "$prefix/include/easypp_manager_probe.h"
clang -c probe.c -o "$lib/probe.o"
ar rcs "$lib/libeasypp-manager-probe.a" "$lib/probe.o"
printf '%s\n' "includedir=$prefix/include" "libdir=$lib" 'Name: easypp-manager-probe' \
    'Description: Test dependency' 'Version: 1' 'Cflags: -I"${includedir}"' \
    'Libs: -L"${libdir}" -leasypp-manager-probe' >"$lib/pkgconfig/easypp-manager-probe.pc"
"#,
        )
        .write(&script, body);
    for command in [script.as_str(), "tools/make-package"] {
        fs::set_permissions(project.dir.join(command), fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn assert_ok(project: &Project, args: &[&str]) -> String {
    let result = invoke(project, args);
    assert!(
        result.status.success(),
        "easypp {args:?}: {}",
        text(&result)
    );
    text(&result)
}

fn assert_stale(project: &Project, manager: &str) {
    let result = invoke(project, &["build", "--no-provision", "--release"]);
    assert!(!result.status.success(), "{}", text(&result));
    let diagnostics = text(&result);
    assert!(
        diagnostics.contains("Provisioning is disabled by --no-provision"),
        "{diagnostics}"
    );
    assert!(diagnostics.contains(manager), "{diagnostics}");
}

#[test]
fn vcpkg_manifest_drives_both_profiles_and_refreshes_when_inputs_change() {
    let project = Project::temporary("vcpkg-manager");
    project.write(
        "vcpkg.json",
        "{\"dependencies\":[\"easypp-manager-probe\"]}\n",
    );
    fixture(
        &project,
        "vcpkg",
        r#"#!/bin/sh
set -eu
[ "$1" = install ]
[ "$2" = --triplet=fixture-linux ]
root=${3#--x-install-root=}
[ "$root" = "$PWD/build/vcpkg" ]
prefix="$root/fixture-linux"
mkdir -p "$root/vcpkg"
: >"$root/vcpkg/status"
tools/make-package "$prefix" "$prefix/lib"
tools/make-package "$prefix" "$prefix/debug/lib"
printf 'install\n' >>vcpkg-calls
if [ -f change-input ]; then printf '{ "overlay-ports": [] }\n' >vcpkg-configuration.json; fi
"#,
    );
    assert_stale(&project, "vcpkg");
    assert!(!project.exists("vcpkg-calls"));
    assert_ok(&project, &["deps", "install", "--release"]);
    assert_ok(&project, &["run", "--release", "--no-provision"]);
    assert_ok(&project, &["run", "--no-provision"]);
    let database = fs::read_to_string(project.dir.join("compile_commands.json")).unwrap();
    assert!(database.contains("/fixture-linux/include"), "{database}");
    assert!(assert_ok(&project, &["info", "--release"]).contains("easypp-manager-probe (vcpkg)"));
    assert_eq!(
        fs::read_to_string(project.dir.join("vcpkg-calls")).unwrap(),
        "install\n"
    );

    project.write("vcpkg-configuration.json", "{}\n");
    assert_stale(&project, "vcpkg");
    assert_ok(&project, &["build", "--release"]);
    assert_eq!(
        fs::read_to_string(project.dir.join("vcpkg-calls")).unwrap(),
        "install\ninstall\n"
    );
    project.remove("build/vcpkg/fixture-linux/lib/pkgconfig/easypp-manager-probe.pc");
    assert_stale(&project, "vcpkg");
    project.write("change-input", "");
    let result = invoke(&project, &["deps", "install", "--release"]);
    assert!(!result.status.success(), "{}", text(&result));
    assert!(text(&result).contains("inputs changed during installation"));
    assert_stale(&project, "vcpkg");
    project.remove("change-input");
    assert_ok(&project, &["run", "--release"]);
}

#[test]
fn spack_manifest_drives_installation_and_lockfile_changes() {
    let project = Project::temporary("spack-manager");
    project.write(
        "spack.yaml",
        "spack:\n  specs: [easypp-manager-probe]\n  view: true\n",
    );
    fixture(
        &project,
        "spack",
        r#"#!/bin/sh
set -eu
[ "$1" = -e ] && [ "$2" = . ] && [ "$3" = install ] && [ "$4" = -j ]
view="$PWD/.spack-env/view"
tools/make-package "$view" "$view/lib64"
printf '{}\n' >spack.lock
printf 'install\n' >>spack-calls
"#,
    );
    assert_stale(&project, "Spack");
    assert!(!project.exists("spack-calls"));
    assert_ok(&project, &["run", "--release"]);
    assert_ok(&project, &["build", "--no-provision"]);
    assert!(assert_ok(&project, &["info", "--release"]).contains("easypp-manager-probe (Spack)"));

    project.write("spack.lock", "{\"changed\":true}\n");
    assert_stale(&project, "Spack");
    assert_ok(&project, &["deps", "install"]);
    assert_eq!(
        fs::read_to_string(project.dir.join("spack-calls")).unwrap(),
        "install\ninstall\n"
    );
}

#[test]
fn ambiguous_manifests_require_an_explicit_manager() {
    let project = Project::new("manager-selection");
    project
        .write("conanfile.txt", "[requires]\n")
        .write("vcpkg.json", "{\"dependencies\":[]}\n");
    assert!(
        project
            .fails(&["build", "--no-provision"])
            .contains("multiple dependency manifests")
    );
    project.write("easypp.conf", "dependency_manager = \"vcpkg\"\n");
    assert_stale(&project, "vcpkg");
    project.write("easypp.conf", "dependency_manager = \"none\"\n");
    assert_ok(&project, &["run", "--release", "--no-provision"]);
}

#[test]
fn empty_manifests_do_not_require_package_metadata_outputs() {
    use std::os::unix::fs::PermissionsExt;

    for (manager, manifest, input, script) in [
        (
            "vcpkg",
            "vcpkg.json",
            "{\"dependencies\":[]}\n",
            "#!/bin/sh\n[ \"$1\" = install ]\n",
        ),
        (
            "spack",
            "spack.yaml",
            "spack:\n  specs: []\n",
            "#!/bin/sh\nif [ \"$3\" = find ]; then printf '[]'; fi\n",
        ),
    ] {
        let project = Project::new(manager);
        let tool = format!("tools/{manager}");
        project.write(manifest, input).write(&tool, script);
        fs::set_permissions(project.dir.join(tool), fs::Permissions::from_mode(0o755)).unwrap();
        assert_ok(&project, &["run", "--release"]);
        assert_ok(&project, &["run", "--release", "--no-provision"]);
    }
}
