use super::*;
use easypp_core::process::in_path;

#[test]
fn relocates_transitive_sdk_imports_without_changing_originals() {
    if !["clang", "ld64.lld", "llvm-install-name-tool"]
        .into_iter()
        .all(in_path)
    {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let sdk = root.join("original SDK");
    fs::create_dir(&sdk).unwrap();
    let nested = sdk.join("nested");
    fs::create_dir(&nested).unwrap();
    let leaf = nested.join("libleaf.1.dylib");
    let base = sdk.join("libbase.dylib");
    let api = sdk.join("libapi.dylib");
    let exe = root.join("client");
    let compile = |code: &str, output: &Path, args: &[&str], paths: &[&Path]| {
        fs::write(root.join("input.c"), code).unwrap();
        let out = Command::new("clang")
            .current_dir(root)
            .args([
                "--target=arm64-apple-macos11",
                "-nostdlib",
                "-fuse-ld=lld",
                "-Wl,-headerpad_max_install_names",
                "-Wl,-undefined,dynamic_lookup",
                "input.c",
            ])
            .args(args)
            .args(paths)
            .arg("-o")
            .arg(output)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    compile(
        "int base(void){return 40;}",
        &base,
        &["-dynamiclib", "-Wl,-install_name,@rpath/libbase.dylib"],
        &[],
    );
    compile(
        "int base(void); int leaf(void){return base()+1;}",
        &leaf,
        &["-dynamiclib", "-Xlinker", "-install_name", "-Xlinker"],
        &[&leaf, &base],
    );
    compile(
        "int leaf(void); int api(void){return leaf()+1;}",
        &api,
        &["-dynamiclib", "-Wl,-install_name,@rpath/libapi.2.dylib"],
        &[&leaf],
    );
    compile(
        "int api(void); int start(void){return api();}",
        &exe,
        &["-Wl,-e,_start", "-Xlinker", "-rpath", "-Xlinker"],
        &[&sdk, &api],
    );
    let original = [&exe, &api, &leaf].map(|p| fs::read(p).unwrap());
    let mut files = BTreeMap::from([(PathBuf::from("bin/client"), exe.clone())]);
    let mut conflict = files.clone();
    conflict.insert(PathBuf::from("lib/libleaf.1.dylib"), api.clone());
    let error = prepare(&mut conflict, &[], root).unwrap_err();
    assert!(error.contains("would both install"), "{error}");

    let scratch = prepare(&mut files, &[], root).unwrap();
    assert_eq!([&exe, &api, &leaf].map(|p| fs::read(p).unwrap()), original);
    let installed = root.join("installed");
    for (dest, source) in &files {
        let output = installed.join(dest);
        fs::create_dir_all(output.parent().unwrap()).unwrap();
        fs::copy(source, output).unwrap();
    }
    drop(scratch);
    fs::rename(&sdk, root.join("offline")).unwrap();
    let moved = root.join("moved folder");
    fs::rename(installed, &moved).unwrap();
    let inspect = |dest: &str| MachOPaths::read(&moved.join(dest)).unwrap();
    let client = inspect("bin/client");
    assert_eq!(
        client.imports,
        [Path::new("@loader_path/../lib/libapi.2.dylib")]
    );
    assert!(client.rpaths.is_empty());
    assert_eq!(
        inspect("lib/libapi.2.dylib").imports,
        [Path::new("@loader_path/libleaf.1.dylib")]
    );
    assert_eq!(
        inspect("lib/libleaf.1.dylib").ids,
        [Path::new("@rpath/libleaf.1.dylib")]
    );
    assert_eq!(
        inspect("lib/libleaf.1.dylib").imports,
        [Path::new("@loader_path/libbase.dylib")]
    );
    assert_eq!(
        inspect("lib/libbase.dylib").ids,
        [Path::new("@rpath/libbase.dylib")]
    );
}
