use super::support::*;

#[test]
fn provisions_a_unique_easybuild_recipe_after_lmod_misses() {
    use std::os::unix::fs::PermissionsExt;

    if !have("pkg-config") {
        return;
    }
    let p = Project::temporary("easybuild-fallback");
    p.write(
        "src/bin/example.cpp",
        "#include <tinyprobe.h>\nint main() { return VALUE != 42; }\n",
    );
    p.write("include/tinyprobe.h", "#define VALUE 42\n");
    p.write(
        "dependency/pkgconfig/tinyprobe.pc",
        &format!(
            "Name: tinyprobe\nDescription: fixture\nVersion: 1\nCflags: -I{}/include\n",
            p.dir.display(),
        ),
    );
    p.write(
        "easypp.conf",
        "# User note\n[environment.hpc.slurm]\nnodes = 2 # preserve this\n",
    );
    p.write(
        "tools/lmod",
        r#"#!/bin/bash
set -eu
case "$2 $3" in
    '-t avail')
        if [[ -f ${MODULEPATH-}/installed ]]; then
            echo 'tools/TinyProbe/1-GCCcore-13.2.0' >&2
        fi
        ;;
    'use '*) printf 'export MODULEPATH=%q\n' "$3" ;;
    'load tools/Helper/1')
        echo 'export LOADEDMODULES="$LOADEDMODULES:tools/Helper/1"'
        ;;
    'load tools/TinyProbe/1-GCCcore-13.2.0')
        test -f "$MODULEPATH/installed"
        echo 'export LOADEDMODULES="$LOADEDMODULES:tools/Helper/1:tools/TinyProbe/1-GCCcore-13.2.0"'
        echo 'export PKG_CONFIG_PATH="$PWD/dependency/pkgconfig"'
        ;;
    *) exit 1 ;;
esac
"#,
    );
    p.write(
        "tools/eb",
        r#"#!/bin/bash
set -eu
recipe=TinyProbe-1-GCCcore-13.2.0.eb
echo called >> eb-started
if [[ $1 == --detect-loaded-modules=ignore && $2 == --terse && $3 == --search ]]; then
    printf '%s\n' "$PWD/$recipe" "$PWD/TinyProbe-1-GCCcore-14.2.0.eb"
    if [[ -e multiple-recipes ]]; then
        printf '%s\n' "$PWD/TinyProbe-2-GCCcore-13.2.0.eb"
    fi
    exit 0
fi
dry=false
[[ " $* " == *" --max-parallel=1 "* ]] || exit 17
for arg; do
    case "$arg" in
        --prefix=*) test "${arg#*=}" = "$EASYBUILD_PREFIX" ;;
        --dry-run) dry=true ;;
    esac
done
if "$dry"; then
    printf 'dry-run\n' >> calls
    printf ' * [x] /recipes/GCCcore-13.2.0.eb (module: compiler/GCCcore/13.2.0)\n'
    if [[ -e missing-dependency ]]; then
        printf ' * [ ] /recipes/Other-1.eb (module: lib/Other/1)\n'
    fi
    printf ' * [ ] %s/%s (module: tools/TinyProbe/1-GCCcore-13.2.0)\n' "$PWD" "$recipe"
else
    [[ "$EASYBUILD_WAIT_ON_LOCK_LIMIT" = 300 ]] || exit 18
    printf 'install\n' >> calls
    printf 'EasyBuild fixture is building\n'
    sleep 11
    mkdir -p "$EASYBUILD_PREFIX/modules/all"
    touch "$EASYBUILD_PREFIX/modules/all/installed"
fi
"#,
    );
    for tool in ["eb", "lmod"] {
        fs::set_permissions(
            p.dir.join("tools").join(tool),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }
    let path = std::env::join_paths(
        std::iter::once(p.dir.join("tools"))
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let run = |extra: &[&str]| {
        Command::new(easypp())
            .args(["build", "--release", "--verbose"])
            .args(extra)
            .current_dir(&p.dir)
            .env("PATH", &path)
            .env("LMOD_CMD", p.dir.join("tools/lmod"))
            .env("EASYBUILD_PREFIX", p.dir.join("prefix"))
            .env("EBVERSIONEASYBUILD", "5.1.1")
            .env_remove("EASYBUILD_WAIT_ON_LOCK_LIMIT")
            .env_remove("EASYBUILD_WAIT_ON_LOCK")
            .env("LOADEDMODULES", "compiler/GCCcore/13.2.0")
            .env_remove("MODULEPATH")
            .env("PKG_CONFIG_LIBDIR", p.dir.join("no-system-packages"))
            .env_remove("PKG_CONFIG_PATH")
            .env("SLURM_JOB_ID", "45")
            .env("SLURM_CPUS_PER_TASK", "1")
            .output()
            .unwrap()
    };

    let blocked = run(&["--no-provision"]);
    assert!(!blocked.status.success(), "{}", text(&blocked));
    assert!(text(&blocked).contains("EasyBuild provisioning is disabled by --no-provision"));
    assert!(!p.exists("eb-started"));

    p.write("multiple-recipes", "");
    let ambiguous = run(&[]);
    assert!(!ambiguous.status.success(), "{}", text(&ambiguous));
    assert!(
        text(&ambiguous).contains("Several EasyBuild recipes"),
        "{}",
        text(&ambiguous)
    );
    assert!(!p.exists("calls"));
    p.remove("multiple-recipes");

    p.write("missing-dependency", "");
    let unsafe_plan = run(&[]);
    assert!(!unsafe_plan.status.success());
    assert!(
        text(&unsafe_plan).contains("cannot safely provision"),
        "{}",
        text(&unsafe_plan)
    );
    assert_eq!(
        fs::read_to_string(p.dir.join("calls")).unwrap(),
        "dry-run\n"
    );
    p.remove("missing-dependency");

    for attempt in 0..2 {
        let output = run(&[]);
        assert!(output.status.success(), "{}", text(&output));
        if attempt == 0 {
            let diagnostics = text(&output);
            assert!(
                String::from_utf8_lossy(&output.stdout).contains("EasyBuild fixture is building")
            );
            assert!(
                diagnostics.contains(
                    "still waiting for EasyBuild to install TinyProbe-1-GCCcore-13.2.0.eb"
                ),
                "{diagnostics}"
            );
            assert!(
                diagnostics.contains("searching EasyBuild recipes for <tinyprobe.h>"),
                "{diagnostics}"
            );
            assert!(
                diagnostics.contains(
                    "EasyBuild recipe TinyProbe-1-GCCcore-13.2.0.eb supplies <tinyprobe.h>"
                ),
                "{diagnostics}"
            );
        }
    }
    assert_eq!(
        fs::read_to_string(p.dir.join("calls")).unwrap(),
        "dry-run\ndry-run\ninstall\n"
    );
    assert_eq!(
        fs::read_to_string(p.dir.join("easypp.conf")).unwrap(),
        "# User note\n[environment.hpc.slurm]\nnodes = 2 # preserve this\n"
    );
    let config = fs::read_to_string(p.dir.join("easypp.lock")).unwrap();
    for entry in [
        "[environment.hpc]",
        "tools/Helper/1",
        "tools/TinyProbe/1-GCCcore-13.2.0",
        "TinyProbe-1-GCCcore-13.2.0.eb",
    ] {
        assert!(config.contains(entry), "{config}");
    }

    p.write("src/bin/example.cpp", "int main() { return 0; }\n");
    p.remove("eb-started");
    let plain = run(&[]);
    assert!(plain.status.success(), "{}", text(&plain));
    assert!(!text(&plain).contains("Loading"), "{}", text(&plain));
    assert!(!p.exists("eb-started"));
    assert_eq!(
        fs::read_to_string(p.dir.join("easypp.lock")).unwrap(),
        config
    );
}
