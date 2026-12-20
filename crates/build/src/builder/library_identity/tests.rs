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
