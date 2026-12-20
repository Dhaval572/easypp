//! Exercise the foreign formats on Linux when LLVM's cross-linkers are present.
//! Native macOS and MinGW CI exercise the full CLI in tests/native_host.rs.

use super::*;
use easypp_core::process::in_path;
use std::{fs, process::Command};

#[test]
fn only_match_versioned_names_for_the_requested_library() {
    assert!(Format::MachO.matches("demo", "libdemo.7.2.dylib"));
    assert!(Format::Pe.matches("Demo", "libdemo-7.dll"));
    for other in [
        "libdemo.dylib",
        "libdemo.debug.dylib",
        "libdemo_extra.7.dylib",
    ] {
        assert!(!Format::MachO.matches("demo", other));
    }
    for other in ["demo.dll", "demo-debug.dll", "libdemo_extra-7.dll"] {
        assert!(!Format::Pe.matches("demo", other));
    }
}

fn fixtures(commands: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("include")).unwrap();
    fs::create_dir(root.join("lib")).unwrap();
    fs::write(root.join("lib.c"), "int value(void) { return 42; }").unwrap();
    fs::write(
        root.join("app.c"),
        "int value(void); int main(void) { return value(); }",
    )
    .unwrap();
    let out = Command::new("sh")
        .current_dir(root)
        .args(["-ec", commands])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    dir
}

fn verify(root: &Path) -> Result<(), String> {
    let dep = SysDep::Lib {
        name: "demo".into(),
        dir: None,
        include_dir: Some(root.join("include")),
    };
    check(&root.join("app"), &[dep], &[])
}

#[test]
fn macho_install_names_allow_relocation_and_reject_a_different_abi() {
    if !["clang", "ld64.lld", "llvm-lipo"].into_iter().all(in_path) {
        return;
    }
    let dir = fixtures(
        r#"
clang --target=x86_64-apple-macos11 -c lib.c -o lib.o
clang --target=arm64-apple-macos11 -c lib.c -o arm.o
clang --target=x86_64-apple-macos11 -c app.c -o app.o
ld64.lld -arch x86_64 -platform_version macos 11.0 11.0 -dylib lib.o -install_name @rpath/libdemo.7.dylib -o old.dylib
ld64.lld -arch x86_64 -platform_version macos 11.0 11.0 app.o old.dylib -undefined dynamic_lookup -o app
ld64.lld -arch x86_64 -platform_version macos 11.0 11.0 -dylib lib.o -install_name /sdk/libdemo.7.dylib -o lib/libdemo.dylib
ld64.lld -arch x86_64 -platform_version macos 11.0 11.0 -dylib lib.o -install_name @rpath/libdemo.8.dylib -o new.dylib
ld64.lld -arch arm64 -platform_version macos 11.0 11.0 -dylib arm.o -install_name /sdk/libdemo.8.dylib -o arm.dylib
llvm-lipo -create new.dylib arm.dylib -output fat.dylib
"#,
    );
    let root = dir.path();
    verify(root).unwrap();
    fs::rename(root.join("fat.dylib"), root.join("lib/libdemo.dylib")).unwrap();
    let error = verify(root).unwrap_err();
    assert!(
        error.contains("libdemo.7.dylib") && error.contains("libdemo.8.dylib"),
        "{error}"
    );
    fs::create_dir(root.join("lib64")).unwrap();
    fs::copy(root.join("old.dylib"), root.join("lib64/libdemo.dylib")).unwrap();
    verify(root).unwrap();
}

#[test]
fn pe_imports_match_short_and_long_import_libraries_and_direct_dlls() {
    if !["clang", "lld-link", "llvm-ar"].into_iter().all(in_path) {
        return;
    }
    let dir = fixtures(
        r#"
clang --target=x86_64-pc-windows-msvc -c app.c -o app.obj
clang --target=x86_64-pc-windows-msvc -c lib.c -o lib.obj
lld-link /dll /noentry /nodefaultlib /export:value lib.obj /out:Demo-7.DLL /implib:lib/demo.lib
lld-link /nodefaultlib /entry:main /subsystem:console app.obj lib/demo.lib /out:app.exe
mv app.exe app
lld-link /dll /noentry /nodefaultlib /export:value lib.obj /out:demo-8.dll /implib:new.lib
printf '.section .idata$7,"dr"\n.asciz "DEMO-8.DLL"\n' > gnu.s
clang --target=x86_64-w64-windows-gnu -c gnu.s -o gnu.o
llvm-ar rcs gnu.a gnu.o
mkdir bin
"#,
    );
    let root = dir.path();
    verify(root).unwrap();
    for (from, to) in [
        ("new.lib", "lib/demo.lib"),
        ("gnu.a", "lib/libdemo.dll.a"),
        ("demo-8.dll", "bin/demo.dll"),
    ] {
        fs::rename(root.join(from), root.join(to)).unwrap();
        let error = verify(root).unwrap_err();
        assert!(
            error.contains("demo-7.dll") && error.contains("demo-8.dll"),
            "{error}"
        );
        if to == "bin/demo.dll" {
            fs::copy(root.join("Demo-7.DLL"), root.join("bin/demo-7.dll")).unwrap();
            verify(root).unwrap();
            fs::remove_file(root.join("bin/demo-7.dll")).unwrap();
        }
        fs::remove_file(root.join(to)).unwrap();
    }
    verify(root).unwrap();
}

fn dll_sdks() -> tempfile::TempDir {
    fixtures(
        r#"
mkdir left right
echo 'int codec(void); int value(void) { return codec(); }' > wrapper.c
echo 'int codec(void) { return 7; }' > other.c
clang --target=x86_64-pc-windows-msvc -c app.c -o app.obj
clang --target=x86_64-pc-windows-msvc -c app.c -Dvalue=codec -o direct.obj
clang --target=x86_64-pc-windows-msvc -c wrapper.c -o wrapper.obj
clang --target=x86_64-pc-windows-msvc -c lib.c -Dvalue=codec -o left.obj
clang --target=x86_64-pc-windows-msvc -c other.c -o right.obj
for sdk in left right; do
    lld-link /dll /noentry /nodefaultlib /export:codec "$sdk.obj" /out:"$sdk/codec.dll" /implib:"$sdk/codec.lib"
    lld-link /dll /noentry /nodefaultlib /export:value wrapper.obj "$sdk/codec.lib" /out:"$sdk/$sdk.dll" /implib:"$sdk.lib"
    lld-link /nodefaultlib /entry:main /subsystem:console app.obj "$sdk.lib" /out:"$sdk.exe"
    lld-link /nodefaultlib /entry:main /subsystem:console direct.obj "$sdk/codec.lib" /out:"direct-$sdk.exe"
done
"#,
    )
}

#[test]
fn runtime_dlls_validate_candidates_before_selecting_a_copy() {
    if !["clang", "lld-link"].into_iter().all(in_path) {
        return;
    }
    let dir = fixtures(
        r#"
mkdir sdk sdk/lib sdk/bin wrong x86 arm64 text renamed ordinal
clang --target=x86_64-pc-windows-msvc -c app.c -o app.obj
clang --target=x86_64-pc-windows-msvc -c lib.c -o lib.obj
clang --target=i686-pc-windows-msvc -c lib.c -o x86.obj
clang --target=aarch64-pc-windows-msvc -c lib.c -o arm64.obj
lld-link /dll /noentry /nodefaultlib /export:value lib.obj /out:sdk/bin/codec.dll /implib:sdk/lib/codec.lib
lld-link /dll /noentry /nodefaultlib /export:Value=value lib.obj /out:wrong/codec.dll
lld-link /dll /noentry /nodefaultlib /export:value x86.obj /out:x86/codec.dll
lld-link /dll /noentry /nodefaultlib /export:value arm64.obj /out:arm64/codec.dll
lld-link /dll /noentry /nodefaultlib /export:value,@7,NONAME lib.obj /out:ordinal/codec.dll /implib:ordinal/codec.lib
lld-link /nodefaultlib /entry:main /subsystem:console app.obj sdk/lib/codec.lib /out:client.exe
lld-link /nodefaultlib /entry:main /subsystem:console app.obj ordinal/codec.lib /out:ordinal.exe
echo 'void __delayLoadHelper2(void) {}' > helper.c
clang --target=x86_64-pc-windows-msvc -c helper.c -o helper.obj
lld-link /nodefaultlib /entry:main /subsystem:console app.obj helper.obj sdk/lib/codec.lib /delayload:codec.dll /out:delayed.exe
cp client.exe renamed/codec.dll
echo 'not a DLL' > text/codec.dll
"#,
    );
    let root = dir.path();
    let exe = root.join("client.exe");
    let sdk = root.join("sdk/bin");
    let archive = root.join("sdk/lib/codec.lib");
    let dirs = easypp_deps::system::dll_search_dirs(&[archive.to_str().unwrap().to_owned()]);
    assert_eq!(
        runtime_dlls(&[(exe.clone(), dirs)]).unwrap(),
        [sdk.join("codec.dll")]
    );
    let delayed = (
        root.join("delayed.exe"),
        vec![root.join("wrong"), sdk.clone()],
    );
    assert_eq!(runtime_dlls(&[delayed]).unwrap(), [sdk.join("codec.dll")]);
    for (bad, reason) in [
        ("wrong", "value"),
        ("x86", "architecture"),
        ("arm64", "architecture"),
        ("text", "PE"),
        ("renamed", "DLL"),
    ] {
        let bad = root.join(bad);
        let search = vec![bad.clone(), sdk.clone()];
        assert_eq!(
            runtime_dlls(&[(exe.clone(), search)]).unwrap(),
            [sdk.join("codec.dll")]
        );
        let error = runtime_dlls(&[(exe.clone(), vec![bad.clone()])]).unwrap_err();
        assert!(
            error.contains("client.exe")
                && error.contains(bad.join("codec.dll").to_str().unwrap())
                && error.contains(reason),
            "{error}"
        );
    }
    let ordinal = root.join("ordinal");
    let client = root.join("ordinal.exe");
    assert_eq!(
        runtime_dlls(&[(client.clone(), vec![sdk.clone(), ordinal.clone()])]).unwrap(),
        [ordinal.join("codec.dll")]
    );
    // A previous lookup must not bypass a second importer's requirements.
    let error = runtime_dlls(&[(client, vec![sdk.clone()]), (exe, vec![sdk])]).unwrap_err();
    assert!(error.contains("ordinal 7"), "{error}");
}

#[test]
fn runtime_dlls_respect_each_programs_linker_order() {
    if !["clang", "lld-link"].into_iter().all(in_path) {
        return;
    }
    let dir = dll_sdks();
    let root = dir.path();
    let left = root.join("left");
    let right = root.join("right");
    let programs = [
        (
            root.join("direct-left.exe"),
            vec![left.clone(), right.clone()],
        ),
        (
            root.join("direct-right.exe"),
            vec![right.clone(), left.clone()],
        ),
    ];
    assert_eq!(
        runtime_dlls(&programs[..1]).unwrap(),
        [left.join("codec.dll")]
    );
    assert_eq!(
        runtime_dlls(&programs[1..]).unwrap(),
        [right.join("codec.dll")]
    );
    let conflict = |programs: &[(PathBuf, Vec<PathBuf>)]| {
        let error = runtime_dlls(programs).unwrap_err();
        for path in ["left/codec.dll", "right/codec.dll"] {
            assert!(error.contains(path), "{error}");
        }
    };
    conflict(&programs);

    // Both programs now use the same DLL, with no codec beside it.
    fs::rename(left.join("left.dll"), root.join("left.dll")).unwrap();
    fs::copy(root.join("left.exe"), root.join("second.exe")).unwrap();
    conflict(&[
        (root.join("left.exe"), vec![root.to_owned(), left]),
        (root.join("second.exe"), vec![root.to_owned(), right]),
    ]);
}

#[test]
fn runtime_dlls_follow_each_sdk_and_reject_conflicting_copies() {
    if !["clang", "lld-link"].into_iter().all(in_path) {
        return;
    }
    let dir = dll_sdks();
    let root = dir.path();
    let search = vec![root.join("left"), root.join("right")];
    let left = root.join("left/codec.dll");
    let right = root.join("right/codec.dll");
    let apps = [
        (root.join("left.exe"), search.clone()),
        (root.join("right.exe"), search.clone()),
    ];
    assert_eq!(
        runtime_dlls(&apps[1..]).unwrap(),
        [root.join("right/right.dll"), right.clone()]
    );

    let error = runtime_dlls(&apps).unwrap_err();
    for path in [&left, &right] {
        assert!(error.contains(path.to_str().unwrap()), "{error}");
    }

    let project = root.join("CODEC.DLL");
    fs::rename(&right, &project).unwrap();
    let files = runtime_dlls(&apps[1..]).unwrap();
    assert!(files.contains(&left));
    let error = runtime_dlls(&[apps[0].clone(), (project, search)]).unwrap_err();
    assert!(
        error.contains("CODEC.DLL") && error.contains("left/codec.dll"),
        "{error}"
    );

    fs::copy(&left, &right).unwrap();
    let files = runtime_dlls(&apps).unwrap();
    assert_eq!(files.len(), 3);
    assert_ne!(files.contains(&left), files.contains(&right));
}

#[test]
fn shared_link_commands_produce_relocatable_dylibs_and_dlls() {
    if !["clang", "ld64.lld", "ld.lld"].into_iter().all(in_path) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("shared output");
    for folder in ["lib", "bin"] {
        fs::create_dir_all(root.join(folder)).unwrap();
    }
    fs::write(root.join("lib.c"), "int answer(void) { return 42; }").unwrap();
    fs::write(
        root.join("client.c"),
        "int answer(void); int start(void) { return answer(); }",
    )
    .unwrap();
    for (format, triple, file, entry) in [
        (
            Format::MachO,
            "arm64-apple-macos11",
            "@rpath/libanswer.dylib",
            "-Wl,-e,_start",
        ),
        (
            Format::Pe,
            "x86_64-w64-windows-gnu",
            "libanswer.dll",
            "-Wl,--entry,start",
        ),
    ] {
        let link = |args: &[String], output: &Path| {
            let out = Command::new("clang")
                .current_dir(&root)
                .args([&format!("--target={triple}"), "-fuse-ld=lld", "-nostdlib"])
                .args(args)
                .arg("-o")
                .arg(output)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{args:?}\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        let library = format.library(&root, "answer");
        let import = format.import_library(&root, "answer");
        let mut args = vec!["lib.c".into()];
        format.library_flags(&mut args, &library, import.as_deref());
        if format == Format::Pe {
            args.push("-Wl,--entry,answer".into());
        }
        link(&args, &library);
        let name = file.rsplit('/').next().unwrap();
        assert_eq!(identity(&library, format).as_deref(), Some(name));
        let mut args = vec!["client.c".into(), entry.into()];
        if format == Format::MachO {
            args.push("-Wl,-undefined,dynamic_lookup".into());
        }
        format.link_libraries(&mut args, &[import.unwrap_or(library)], true);
        let exe = root.join("bin/client.exe");
        link(&args, &exe);
        let (_, imports) = inspect(File::open(&exe).unwrap(), Names::Imports)
            .unwrap()
            .unwrap();
        assert_eq!(imports, [name]);
        if format == Format::Pe {
            // The link command names the import archive directly, without -L.
            let search = easypp_deps::system::dll_search_dirs(&args);
            let dll = root.join("bin").join(name);
            let binaries = [(exe.clone(), search.clone()), (dll.clone(), search)];
            assert_eq!(
                runtime_dlls(&binaries[..1]).unwrap(),
                std::slice::from_ref(&dll)
            );
            assert!(runtime_dlls(&binaries).unwrap().is_empty());
        }
        if format == Format::MachO {
            let bytes = fs::read(&exe).unwrap();
            for text in [file, "@loader_path/../lib"] {
                assert!(bytes.windows(text.len()).any(|s| s == text.as_bytes()));
            }
        }
    }
}
