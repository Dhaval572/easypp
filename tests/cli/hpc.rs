use super::support::*;

#[test]
fn module_probes_share_expanded_flags_for_pinned_headers() {
    use std::os::unix::fs::PermissionsExt;

    if !have("pkg-config") {
        return;
    }
    let p = Project::temporary("module-pkg-flags");
    p.write("include/one.h", "").write("include/two.h", "");
    p.write(
        "pc/base.pc",
        "Name: base\nDescription: Headers\nVersion: 1\nCflags: -I${pcfiledir}/../include\n",
    );
    p.write(
        "pc/sdk.pc",
        "Name: sdk\nDescription: SDK\nVersion: 1\nRequires: base\n",
    );
    p.write(
        "tools/pkg-config",
        r#"#!/bin/sh
if [ "$2" = sdk ]; then echo "$1" >> calls; fi
PATH="$ORIGINAL_PATH" exec pkg-config "$@"
"#,
    );
    fs::set_permissions(
        p.dir.join("tools/pkg-config"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let path = std::env::var_os("PATH").unwrap();
    let probe = || {
        let out = p
            .cached_toolchain()
            .current_dir(&p.dir)
            .env("CC", "clang")
            .env(
                "PATH",
                std::env::join_paths(
                    std::iter::once(p.dir.join("tools")).chain(std::env::split_paths(&path)),
                )
                .unwrap(),
            )
            .env("ORIGINAL_PATH", &path)
            .env(
                "EASYPP_HEADER_PROVIDERS",
                r#"{"one.h":"sdk","two.h":"sdk"}"#,
            )
            .args([easypp_hpc::PROBE, "--link", "--", "one.h", "two.h"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    assert_eq!(probe(), r#"["one.h","two.h"]"#);
    assert_eq!(
        fs::read_to_string(p.dir.join("calls")).unwrap(),
        "--cflags\n--libs\n"
    );
    p.write("pc/sdk.pc", "Name: sdk\nDescription: SDK\nVersion: 1\nCflags: -I${pcfiledir}/../include\nRequires: missing-sdk-fixture\n");
    assert_eq!(probe(), "[]");
}

#[test]
fn module_search_paths_follow_new_and_redirected_sdk_directories() {
    use std::os::unix::fs::symlink;

    let p = Project::temporary("module-sdk");
    p.write(
        "src/bin/main.cpp",
        "#include <sdk_fixture.h>\n#include <stdio.h>\nint main() { puts(VERSION); }\n",
    );
    // Both headers predate the first object, even after switching SDKs.
    p.write("v1/include/sdk_fixture.h", "#define VERSION \"one\"\n");
    p.write("v2/include/sdk_fixture.h", "#define VERSION \"two\"\n");
    p.write("v2/include/sdk_extra.h", "");
    let invoke = |args: &[&str]| {
        p.cached_toolchain()
            .current_dir(&p.dir)
            .env("CC", "clang")
            .env("LOADEDMODULES", "sdk/1")
            .env("CPATH", p.dir.join("current/include"))
            .args(args)
            .output()
            .unwrap()
    };
    let stdout = |args: &[&str]| {
        let out = invoke(args);
        assert!(out.status.success(), "{}", text(&out));
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    let probe = [easypp_hpc::PROBE, "--", "sdk_fixture.h", "sdk_extra.h"];
    let run = ["run", "--release", "--no-provision"];
    assert_eq!(stdout(&probe), "[]");
    symlink("v1", p.dir.join("current")).unwrap();
    assert_eq!(stdout(&probe), r#"["sdk_fixture.h"]"#);
    assert_eq!(stdout(&run), "one");
    stdout(&["build", "--release", "--report"]);
    fs::remove_file(p.dir.join("current")).unwrap();
    symlink("v2", p.dir.join("current")).unwrap();
    assert_eq!(stdout(&probe), r#"["sdk_fixture.h","sdk_extra.h"]"#);
    let frozen = invoke(&[
        "build",
        "--release",
        "--frozen",
        "build/release/build-report.json",
    ]);
    assert!(!frozen.status.success(), "{}", text(&frozen));
    assert!(text(&frozen).contains("CPATH"), "{}", text(&frozen));
    assert_eq!(stdout(&run), "two");
}

#[test]
fn pinned_module_reuses_the_header_probe_for_the_build() {
    use std::os::unix::fs::PermissionsExt;

    let p = Project::temporary("hpc-probes");
    p.write(
        "src/bin/main.cpp",
        "#include <fixture.h>\nint main() { return VALUE; }\n",
    );
    p.write("include/fixture.h", "#define VALUE 0\n");
    p.write(
        "easypp.conf",
        "[environment.hpc.lmod]\nmodules = [\"fixture/1\"]\n",
    );
    p.write("prefix/modules/all/fixture/1.lua", "");
    p.write(
        "clang",
        r#"#!/bin/sh
if [ "$1" = -print-resource-dir ]; then echo probe >> probes; fi
exec clang "$@"
"#,
    );
    p.write("lmod", r#"#!/bin/sh
case "$2 $3" in
    'use '*) echo use >> calls; echo 'export MODULEPATH="$EASYBUILD_PREFIX/modules/all:$MODULEPATH"' ;;
    'load fixture/1')
        echo load >> calls
        echo 'export LOADEDMODULES=fixture/1 CPATH="$PWD/include"'
        echo 'export _LMFILES_="$EASYBUILD_PREFIX/modules/all/fixture/1.lua"' ;;
    *) exit 1 ;;
esac
"#);
    for tool in ["clang", "lmod"] {
        fs::set_permissions(p.dir.join(tool), fs::Permissions::from_mode(0o755)).unwrap();
    }
    let modules = p.dir.join("prefix/modules/all");
    let run = |paths: &str, args: &[&str]| {
        let output = p
            .cached_toolchain()
            .current_dir(&p.dir)
            .args(["--release", "--no-provision"])
            .args(args)
            .env("LMOD_CMD", p.dir.join("lmod"))
            .env("MODULEPATH", paths)
            .env_remove("LOADEDMODULES")
            .env("EASYBUILD_PREFIX", p.dir.join("prefix"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output));
        fs::read_to_string(p.dir.join("probes"))
            .unwrap()
            .lines()
            .count()
    };
    let install = Command::new(easypp())
        .current_dir(&p.dir)
        .env("LOADEDMODULES", "fixture/1")
        .args(["deps", "install", "--environment", "hpc"])
        .output()
        .unwrap();
    assert!(install.status.success(), "{}", text(&install));
    let first = modules.to_str().unwrap();
    assert_eq!(run(first, &["run"]), 1);
    assert_eq!(run(first, &["run"]), 1);
    p.write("prefix/modules/all/fixture/1.lua", "-- updated module\n");
    assert_eq!(run(first, &["run"]), 2);
    assert_eq!(run(first, &["run", "--no-cache"]), 4);
    assert_eq!(run(first, &["build", "--report"]), 6);
    assert_eq!(run(&format!("/site:{first}"), &["run"]), 7);
    assert_eq!(
        fs::read_to_string(p.dir.join("calls")).unwrap(),
        "load\nload\nload\nload\nload\nuse\nload\n"
    );
}

#[test]
fn lmod_replays_missing_modules_together_and_discards_partial_changes() {
    use std::os::unix::fs::PermissionsExt;

    let p = Project::temporary("lmod-stack");
    p.write("src/bin/check.c", "")
        .write(
            "easypp.conf",
            "[environment.hpc.lmod]\nmodules = ['base/1', 'mpi/2', 'io/3']\n",
        )
        .write(
            "lmod",
            r#"#!/bin/sh
set -eu
echo "$*" >> calls
case "$*" in
    'bash load mpi/2 io/3')
        if test -f partial; then
            echo 'export LOADEDMODULES=base/1:mpi/2'
        else
            echo 'export LOADEDMODULES=base/1:mpi/2:io/3'
        fi ;;
    'bash load mpi/2'|'bash load io/3')
        echo "export LOADEDMODULES=$LOADEDMODULES:$3" ;;
    *) exit 1 ;;
esac
"#,
        );
    fs::set_permissions(p.dir.join("lmod"), fs::Permissions::from_mode(0o755)).unwrap();
    let install = || {
        p.write("calls", "");
        let out = Command::new(easypp())
            .current_dir(&p.dir)
            .args(["deps", "install", "--environment", "hpc"])
            .env("LMOD_CMD", p.dir.join("lmod"))
            .env("LOADEDMODULES", "base/1")
            .env("EASYBUILD_PREFIX", p.dir.join("empty"))
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
        fs::read_to_string(p.dir.join("calls")).unwrap()
    };
    assert_eq!(install(), "bash load mpi/2 io/3\n");
    p.write("partial", "");
    assert_eq!(
        install(),
        "bash load mpi/2 io/3\nbash load mpi/2\nbash load io/3\n"
    );
}

#[test]
fn saves_and_replays_hpc_module_choices() {
    use std::os::unix::fs::PermissionsExt;

    if !have("pkg-config") {
        return;
    }
    let p = Project::temporary("hpc-config");
    p.write(
        "src/bin/check.cpp",
        "#include <mpi.h>\nint main() { return VALUE != EXPECTED; }\n",
    );
    p.write("first/include/mpi.h", "#define VALUE 1\n");
    p.write("second/include/mpi.h", "#define VALUE 2\n");
    for package in ["first", "second"] {
        let directory = p.dir.join(package);
        p.write(
            &format!("{package}/pkgconfig/ompi-c.pc"),
            &format!(
                "Name: MPI fixture\nDescription: MPI fixture\nVersion: 1\nCflags: -I{}/include\n",
                directory.display()
            ),
        );
    }
    p.write(
        "tools/lmod",
        r#"#!/bin/bash
set -eu
case "$2 $3" in
    '-t avail')
        echo 'mpi/OpenMPI/1' >&2
        ;;
    'load mpi/OpenMPI/1')
        echo 'export LOADEDMODULES=mpi/OpenMPI/1'
        echo 'export PKG_CONFIG_PATH="$PWD/first/pkgconfig"'
        ;;
    'load mpi/OpenMPI/2')
        echo 'export LOADEDMODULES=mpi/OpenMPI/2'
        echo 'export PKG_CONFIG_PATH="$PWD/second/pkgconfig"'
        ;;
    'use '*)
        printf 'export MODULEPATH=%q\n' "$3"
        ;;
    'load mpi/OpenMPI/3')
        if [[ -f conflict ]]; then echo 'module conflict' >&2; exit 1; fi
        test -f "${MODULEPATH-}/provisioned"
        echo 'export LOADEDMODULES=mpi/OpenMPI/3'
        echo 'export PKG_CONFIG_PATH="$PWD/second/pkgconfig"'
        ;;
    'load math/Second/1')
        test -f "${MODULEPATH-}/second"
        echo 'export LOADEDMODULES="$LOADEDMODULES:math/Second/1"'
        ;;
    'is-avail mpi/OpenMPI/3'|'is-avail math/Second/1')
        if [[ -f lookup-error ]]; then echo 'Lmod unavailable' >&2; exit 1; fi
        if [[ ! -f conflict ]]; then printf 'export _ModuleTable_Sz_=1;\nfalse\n'; exit 1; fi
        ;;
    *) exit 1 ;;
esac
"#,
    );
    fs::set_permissions(p.dir.join("tools/lmod"), fs::Permissions::from_mode(0o755)).unwrap();
    p.write(
        "tools/eb",
        r#"#!/bin/sh
set -eu
for arg do
    if [ "$arg" = --dry-run ]; then
        echo dry-run >> easybuild-calls
        if [ -f concurrently-installed ]; then
            mkdir -p "$EASYBUILD_PREFIX/modules/all"
            touch "$EASYBUILD_PREFIX/modules/all/provisioned"
            echo ' * [x] /recipes/OpenMPI-3.eb (module: mpi/OpenMPI/3)'
            case "$*" in
                *Second-1.eb*) echo ' * [ ] /recipes/Second-1.eb (module: math/Second/1)' ;;
            esac
        elif [ -f wrong-plan ]; then
            echo ' * [ ] /recipes/Other.eb (module: lib/Other/1)'
        else
            echo ' * [ ] /recipes/OpenMPI-3.eb (module: mpi/OpenMPI/3)'
        fi
        exit 0
    fi
done
echo install >> easybuild-calls
mkdir -p "$EASYBUILD_PREFIX/modules/all"
touch "$EASYBUILD_PREFIX/modules/all/provisioned"
touch "$EASYBUILD_PREFIX/modules/all/second"
"#,
    );
    fs::set_permissions(p.dir.join("tools/eb"), fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::join_paths(
        std::iter::once(p.dir.join("tools"))
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let run_from = |dir: &Path, expected, extra: &[&str]| {
        Command::new(easypp())
            .args(["run", "--release"])
            .args(extra)
            .current_dir(dir)
            .env("LMOD_CMD", p.dir.join("tools/lmod"))
            .env("PATH", &path)
            .env("EASYBUILD_PREFIX", p.dir.join("prefix"))
            .env(
                "LOADEDMODULES",
                if p.exists("active-compiler") {
                    "compiler/1"
                } else {
                    ""
                },
            )
            .env_remove("MODULEPATH")
            .env_remove("PKG_CONFIG_PATH")
            .env("PKG_CONFIG_LIBDIR", p.dir.join("missing"))
            .env("CPPFLAGS", format!("-DEXPECTED={expected}"))
            .output()
            .unwrap()
    };
    let run = |expected, extra: &[&str]| run_from(&p.dir, expected, extra);
    let first = run(1, &["--no-provision"]);
    assert!(first.status.success(), "{}", text(&first));
    let generated = fs::read_to_string(p.dir.join("easypp.lock")).unwrap();
    assert!(generated.contains("modules = ["), "{generated}");
    let replayed = run(1, &["--no-provision"]);
    assert!(replayed.status.success(), "{}", text(&replayed));

    p.write("active-compiler", "");
    let displaced = run(1, &["--no-provision"]);
    assert!(!displaced.status.success(), "{}", text(&displaced));
    for name in ["compiler/1", "mpi/OpenMPI/1"] {
        assert!(text(&displaced).contains(name), "{}", text(&displaced));
    }
    p.remove("active-compiler");

    let edited =
        "# use a different installation\n[environment.hpc.lmod]\nmodules = [\"mpi/OpenMPI/2\"]\n";
    p.write("easypp.conf", edited);
    let replayed = run(2, &[]);
    assert!(replayed.status.success(), "{}", text(&replayed));
    assert_eq!(
        fs::read_to_string(p.dir.join("easypp.conf")).unwrap(),
        edited
    );

    let single = "[environment.hpc.lmod]\nmodules = [\"mpi/OpenMPI/3\"]\n\n[environment.hpc.easybuild]\nrecipes = [\"OpenMPI-3.eb\"]\n";
    p.write("easypp.conf", single);
    let blocked = run(2, &["--no-provision"]);
    assert!(!blocked.status.success(), "{}", text(&blocked));
    assert!(text(&blocked).contains("EasyBuild provisioning is disabled by --no-provision"));
    assert!(!p.exists("easybuild-calls"));

    for marker in ["conflict", "lookup-error"] {
        p.write(marker, "");
        let failed = run(2, &[]);
        assert!(!failed.status.success(), "{}", text(&failed));
        if marker == "conflict" {
            assert!(text(&failed).contains("module conflict"));
        }
        assert!(!p.exists("easybuild-calls"), "{}", text(&failed));
        p.remove(marker);
    }
    // Recipe names in easypp.conf must resolve from the project root even
    // when the user runs easypp inside a source directory.
    p.write("wrong-plan", "");
    let unrelated = run_from(&p.dir.join("src"), 2, &[]);
    assert!(!unrelated.status.success(), "{}", text(&unrelated));
    assert!(
        text(&unrelated).contains("does not install missing module mpi/OpenMPI/3"),
        "{}",
        text(&unrelated)
    );
    assert_eq!(
        fs::read_to_string(p.dir.join("easybuild-calls")).unwrap(),
        "dry-run\n"
    );
    p.remove("wrong-plan");
    p.remove("easybuild-calls");

    p.write("concurrently-installed", "");
    let concurrent = run(2, &[]);
    assert!(concurrent.status.success(), "{}", text(&concurrent));
    assert_eq!(
        fs::read_to_string(p.dir.join("easybuild-calls")).unwrap(),
        "dry-run\n"
    );
    p.remove("easybuild-calls");
    p.remove("prefix/modules/all/provisioned");
    p.write(
        "easypp.conf",
        "[environment.hpc.lmod]\nmodules = [\"mpi/OpenMPI/3\", \"math/Second/1\"]\n\n[environment.hpc.easybuild]\nrecipes = [\"OpenMPI-3.eb\", \"Second-1.eb\"]\n",
    );
    let partial = run(2, &[]);
    assert!(partial.status.success(), "{}", text(&partial));
    assert_eq!(
        fs::read_to_string(p.dir.join("easybuild-calls")).unwrap(),
        "dry-run\ndry-run\ninstall\n"
    );
    p.write("easypp.conf", single);
    p.remove("easybuild-calls");
    p.remove("concurrently-installed");
    p.remove("prefix/modules/all/provisioned");

    let provisioned = run(2, &[]);
    assert!(provisioned.status.success(), "{}", text(&provisioned));
    let reused = run(2, &["--no-provision"]);
    assert!(reused.status.success(), "{}", text(&reused));
    assert_eq!(
        fs::read_to_string(p.dir.join("easybuild-calls")).unwrap(),
        "dry-run\ninstall\n"
    );

    p.write(
        "easypp.conf",
        "[environment.hpc.lmod]\nmodules = [\"../unsafe\"]\n",
    );
    let invalid = run(2, &[]);
    assert!(!invalid.status.success());
    assert!(text(&invalid).contains("easypp.conf: environment.hpc: invalid Lmod module name"));
}

#[test]
fn discovers_cuda_from_a_working_nvcc_provider() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let p = Project::temporary("lmod-cuda");
    p.write("src/bin/example.cu", "int main() { return 0; }\n");
    p.write(
        "lmod",
        r#"#!/bin/bash
set -eu
case "$2 $3" in
    '-t avail') printf 'system/CUDA/1\nsystem/CUDA/2\n' >&2 ;;
    'load system/CUDA/1')
        echo 'export LOADEDMODULES=system/CUDA/1'
        echo 'export PATH="$PWD/good/bin:$PATH"'
        ;;
    'load system/CUDA/2')
        echo 'export LOADEDMODULES=system/CUDA/2'
        echo 'export PATH="$PWD/bad/bin:$PATH"'
        ;;
    *) exit 1 ;;
esac
"#,
    );
    p.write("good/bin/nvcc", "#!/bin/sh\ntest \"$1\" = --version\n");
    p.write(
        "bad/bin/nvcc",
        "#!/bin/sh\nprintf 'broken CUDA installation\\n' >&2\nexit 1\n",
    );
    fs::create_dir(p.dir.join("tools")).unwrap();
    symlink("/bin/bash", p.dir.join("tools/bash")).unwrap();
    for path in ["lmod", "good/bin/nvcc", "bad/bin/nvcc"] {
        fs::set_permissions(p.dir.join(path), fs::Permissions::from_mode(0o755)).unwrap();
    }

    let output = Command::new(easypp())
        .args(["build", "--release", "--verbose"])
        .current_dir(&p.dir)
        .env("LMOD_CMD", p.dir.join("lmod"))
        .env("PATH", p.dir.join("tools"))
        .env("EASYBUILD_PREFIX", p.dir.join("no-easybuild"))
        .env_remove("LOADEDMODULES")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let output = text(&output);
    assert!(output.contains("Loading system/CUDA/1"), "{output}");
    assert!(
        output.contains("system/CUDA/2 for nvcc: executable version probe failed"),
        "{output}"
    );
    assert!(
        output.contains("nvcc --version: exit status: 1"),
        "{output}"
    );
    assert!(output.contains("broken CUDA installation"), "{output}");
    assert!(output.contains("missing cuda_runtime.h"), "{output}");
}

#[test]
fn discovers_multiple_lmod_dependencies_without_a_config() {
    use std::os::unix::fs::PermissionsExt;

    if !have("pkg-config") {
        return;
    }
    let p = Project::temporary("lmod-discovery");
    // A speculative header probe must keep the candidate's new search paths.
    p.write(".env", "PKG_CONFIG_PATH=\n");
    p.write("prefix/modules/all/.fixture", "");
    p.write(
        "src/bin/example.cpp",
        "#include <transform3.h>\n#include <archive.hpc>\nint main() { return TRANSFORM + ARCHIVE != 42; }\n",
    );
    for (name, header, definition) in [
        ("transform3", "transform3.h", "#define TRANSFORM 23\n"),
        ("archive", "archive.hpc", "#define ARCHIVE 19\n"),
    ] {
        p.write(&format!("{name}/include/{header}"), definition);
        p.write(
            &format!("{name}/pkgconfig/{name}.pc"),
            &format!(
                "Name: {name}\nDescription: fixture\nVersion: 1\nCflags: -I{}/{name}/include\n",
                p.dir.display(),
            ),
        );
    }
    p.write(
        "broken/pkgconfig/transform3.pc",
        &format!("Name: transform3\nDescription: fixture\nVersion: 3\nCflags: -I{}/transform3/include\nLibs: -lmissing-transform-fixture\n", p.dir.display()),
    );
    p.write(
        "lmod",
        r#"#!/bin/bash
set -eu
case "$2 $3" in
    '-t avail')
        printf '%s\n' math/Transform/1 math/Transform/2 math/Transform/3 >&2
        if [[ ${MODULEPATH-} == "$PWD/prefix/modules/all" ]]; then
            printf '%s\n' io/Archive/1 >&2
        fi
        ;;
    'use '*)
        printf 'export MODULEPATH=%q\n' "$3"
        ;;
    'load math/Transform/1'|'load math/Transform/2')
        if [[ $3 == math/Transform/2 && ! -f allow-second ]]; then
            echo 'export LOADEDMODULES=math/Transform/2'
        else
            printf 'export LOADEDMODULES="$LOADEDMODULES:%s"\n' "$3"
        fi
        echo 'export PKG_CONFIG_PATH="$PWD/transform3/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"'
        ;;
    'load math/Transform/3')
        echo 'export LOADEDMODULES="$LOADEDMODULES:math/Transform/3"'
        echo 'export PKG_CONFIG_PATH="$PWD/broken/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"'
        ;;
    'load io/Archive/1')
        test ! -f archive-offline
        test "${MODULEPATH-}" = "$PWD/prefix/modules/all"
        echo 'export LOADEDMODULES="$LOADEDMODULES:io/Archive/1"'
        echo 'export PKG_CONFIG_PATH="$PWD/archive/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"'
        ;;
    *) exit 1 ;;
esac
"#,
    );
    fs::set_permissions(p.dir.join("lmod"), fs::Permissions::from_mode(0o755)).unwrap();
    let invoke = |args: &[&str]| {
        Command::new(easypp())
            .args(args)
            .current_dir(&p.dir)
            .env("LMOD_CMD", p.dir.join("lmod"))
            .env("LOADEDMODULES", "compiler/Base/1")
            .env("PKG_CONFIG_LIBDIR", p.dir.join("no-system-packages"))
            .env("EASYBUILD_PREFIX", p.dir.join("prefix"))
            .env_remove("MODULEPATH")
            .env_remove("PKG_CONFIG_PATH")
            .env_remove("SLURM_JOB_ID")
            .output()
            .unwrap()
    };
    let run = || invoke(&["run", "--release"]);
    p.write(
        "easypp.conf",
        "# Keep this comment\n[environment.hpc.lmod]\nmodules = []\n",
    );
    let output = invoke(&["run", "--release", "--verbose"]);
    assert!(output.status.success(), "{}", text(&output));
    let diagnostics = text(&output);
    for line in [
        "math/Transform/1 supplies <transform3.h>: compile and link probe passed",
        "rejecting math/Transform/2 for <transform3.h>: Lmod load math/Transform/2 would unload active module compiler/Base/1",
        "rejecting math/Transform/3 for <transform3.h>: compile and link probe failed",
        "missing-transform-fixture",
    ] {
        assert!(diagnostics.contains(line), "{diagnostics}");
    }
    assert_eq!(
        fs::read_to_string(p.dir.join("easypp.conf")).unwrap(),
        "# Keep this comment\n[environment.hpc.lmod]\nmodules = []\n"
    );
    let recorded = fs::read_to_string(p.dir.join("easypp.lock")).unwrap();
    assert!(recorded.contains("io/Archive/1"), "{recorded}");
    assert!(recorded.contains("math/Transform/1"), "{recorded}");
    assert!(!recorded.contains("math/Transform/2"), "{recorded}");
    let replayed = run();
    assert!(replayed.status.success(), "{}", text(&replayed));

    // A serial test and a vendored header must not depend on the binary's
    // old module stack. Keep the saved choices for the next full build.
    p.write("src/tests/smoke.c", "int main(void) { return 0; }\n");
    p.write("archive-offline", "");
    let serial = invoke(&["test", "--release", "--no-provision"]);
    assert!(serial.status.success(), "{}", text(&serial));
    assert!(!text(&serial).contains("Loading"));
    p.write("src/thirdparty/archive.hpc", "#define ARCHIVE 19\n");
    let partial = run();
    assert!(partial.status.success(), "{}", text(&partial));
    assert!(text(&partial).contains("math/Transform/1"));
    assert!(!text(&partial).contains("io/Archive/1"));
    assert_eq!(
        fs::read_to_string(p.dir.join("easypp.lock")).unwrap(),
        recorded
    );
    p.remove("src/thirdparty/archive.hpc");
    p.remove("archive-offline");

    // A package can replace a previously discovered module, even when that
    // module is no longer available on the cluster.
    p.write(
        "easypp.conf",
        "[environment.hpc.packages]\nvcpkg = ['transform3']\n",
    );
    let missing = invoke(&["build", "--release", "--no-provision"]);
    let diagnostic = text(&missing);
    assert!(!missing.status.success(), "{diagnostic}");
    assert!(
        diagnostic.contains("deps install --environment hpc"),
        "{diagnostic}"
    );
    assert!(!diagnostic.contains("math/Transform/1"), "{diagnostic}");

    // Applying a pin restarts easypp before it discovers the remaining headers.
    p.write(
        "easypp.conf",
        "[environment.hpc.lmod]\nmodules = [\"io/Archive/1\"]\n",
    );
    let partial = run();
    assert!(partial.status.success(), "{}", text(&partial));
    let merged = fs::read_to_string(p.dir.join("easypp.lock")).unwrap();
    assert!(!merged.contains("io/Archive/1"));
    assert!(merged.contains("math/Transform/1"), "{merged}");

    p.remove("easypp.conf");
    p.write("allow-second", "");
    let output = run();
    assert!(!output.status.success(), "{}", text(&output));
    let output = text(&output);
    assert!(
        output.contains("Several Lmod modules supply <transform3.h>"),
        "{output}"
    );
    assert!(
        output.contains("math/Transform/1, math/Transform/2"),
        "{output}"
    );
    assert!(!output.contains("HPC:"), "{output}");
    assert!(!output.contains("missing-transform-fixture"), "{output}");

    // The site can preload a module before .env replaces its package paths.
    p.write(
        ".env",
        "LOADEDMODULES=compiler/Base/1:math/Transform/1\nPKG_CONFIG_PATH=\n",
    );
    let output = run();
    assert!(!output.status.success());
    let error = text(&output);
    assert!(
        error.contains("math/Transform/1 is already loaded") && error.contains("PKG_CONFIG_PATH"),
        "{error}"
    );
    p.remove(".env");

    p.write(
        "src/libs/helper/helper.c",
        "int helper(void) { return 0; }\n",
    );
    let output = invoke(&["test", "--release"]);
    assert!(output.status.success(), "{}", text(&output));
    assert!(text(&output).contains("1 passed; 0 failed"));
    fs::rename(
        p.dir.join("src/bin/example.cpp"),
        p.dir.join("src/tests/example.cpp"),
    )
    .unwrap();
    let output = invoke(&["build", "--release", "--libs"]);
    assert!(output.status.success(), "{}", text(&output));
    assert!(p.exists("build/release/lib/libhelper.a"));

    let output = invoke(&["build", "--release", "--tests"]);
    assert!(!output.status.success(), "{}", text(&output));
    assert!(text(&output).contains("Several Lmod modules supply <transform3.h>"));
}

#[test]
fn hpc_reports_reject_changed_modulefiles_and_installed_recipes() {
    let p = Project::temporary("hpc-report");
    p.write("src/bin/check.c", "int main(void) { return 0; }\n");
    let module = "modules/math/1.lua";
    let recipe = "math/easybuild/math-1.eb";
    p.write(module, "-- first\n");
    p.write(recipe, "# first\n");
    let run = |args: &[&str]| {
        Command::new(easypp())
            .current_dir(&p.dir)
            .args(["build", "--release"])
            .args(args)
            .env_remove("LMOD_CMD")
            .env("LOADEDMODULES", "math/1")
            .env("_LMFILES_", p.dir.join(module))
            .env("EBROOTMATH", p.dir.join("math"))
            .env("SLURM_CLUSTER_NAME", "alpha")
            .output()
            .unwrap()
    };
    let report = "build/release/build-report.json";
    let initial = run(&["--report"]);
    assert!(initial.status.success(), "{}", text(&initial));
    let frozen = ["--frozen", report];
    let replay = run(&frozen);
    assert!(replay.status.success(), "{}", text(&replay));
    for (file, field, original) in [
        (module, "modulefiles", "-- first\n"),
        (recipe, "easyconfigs", "# first\n"),
    ] {
        p.write(file, "# changed\n");
        let failure = run(&frozen);
        assert!(!failure.status.success(), "{}", text(&failure));
        assert!(text(&failure).contains(field), "{}", text(&failure));
        assert!(!text(&failure).contains("Compiling"));
        let changed = run(&["--explain"]);
        assert!(
            changed.status.success() && text(&changed).contains("HPC environment changed"),
            "{}",
            text(&changed)
        );
        p.write(file, original);
        let back = run(&frozen);
        assert!(back.status.success(), "{}", text(&back));
    }
}

#[test]
fn pmix_discovery_checks_mpich_configuration() {
    use std::os::unix::fs::PermissionsExt;
    if !have("pkg-config") {
        return;
    }
    let p = Project::temporary("mpich-pmix");
    p.write(
        "src/bin/check.c",
        "#include <mpi.h>\nint main(void) { return 0; }\n",
    );
    p.write("mpi/include/mpi.h", "/* synthetic MPI */\n");
    p.write(
        "mpi/pkgconfig/mpich.pc",
        "Name: MPICH\nDescription: fixture\nVersion: 4\nCflags: -I${pcfiledir}/../include\n",
    );
    p.write(
        "tools/lmod",
        r#"#!/bin/sh
case "$2 $3" in
    '-t avail') echo 'mpi/MPICH/4' >&2 ;;
    'load mpi/MPICH/4')
        if test -f next.conf; then mv next.conf easypp.conf; fi
        echo 'export LOADEDMODULES=mpi/MPICH/4'
        echo 'export PATH="$PWD/tools:$PATH"'
        echo 'export PKG_CONFIG_PATH="$PWD/mpi/pkgconfig"'
        ;;
    *) exit 1 ;;
esac
"#,
    );
    p.write(
        "tools/mpichversion",
        "#!/bin/sh\necho \"MPICH configure: --with-pmi=$INTERFACE\"\n",
    );
    for tool in ["lmod", "mpichversion"] {
        fs::set_permissions(
            p.dir.join("tools").join(tool),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }
    let run = |interface: &str| {
        Command::new(easypp())
            .current_dir(&p.dir)
            .args(["build", "--release", "--no-provision", "--verbose"])
            .env("SLURM_JOB_ID", "111")
            .env("PMIX_RANK", "0")
            .env("INTERFACE", interface)
            .env("LMOD_CMD", p.dir.join("tools/lmod"))
            .env("PKG_CONFIG_LIBDIR", p.dir.join("empty"))
            .env_remove("LOADEDMODULES")
            .env_remove("PKG_CONFIG_PATH")
            .output()
            .unwrap()
    };
    let incompatible = run("pmi2");
    assert!(
        !incompatible.status.success() && text(&incompatible).contains("mpichversion"),
        "{}",
        text(&incompatible)
    );
    // A user pins the module while the provider probe is running.
    p.write("easypp.conf", "[environment.hpc]\n").write(
        "next.conf",
        "[environment.hpc.lmod]\nmodules = ['mpi/MPICH/4']\n",
    );
    let changed = run("pmix");
    assert!(!changed.status.success(), "{}", text(&changed));
    assert!(
        text(&changed).contains("changed during module discovery"),
        "{}",
        text(&changed)
    );
    assert!(!text(&changed).contains("Compiling"));
    assert!(!p.exists("easypp.lock"));
    p.remove("easypp.conf");
    let compatible = run("pmix");
    assert!(compatible.status.success(), "{}", text(&compatible));
    assert!(
        fs::read_to_string(p.dir.join("easypp.lock"))
            .unwrap()
            .contains("mpi/MPICH/4")
    );
}
