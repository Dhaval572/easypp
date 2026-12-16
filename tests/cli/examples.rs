use super::support::*;

const GBA_EXAMPLE: &str = "embedded/arm/gba-tiles";

#[test]
#[ignore = "fetches libgba from GitHub and needs LLVM, CMake and Python Pillow"]
fn gba_example_builds_with_installed_libgba() {
    let project = Project::copy_example(&example_path(GBA_EXAMPLE));
    let work = project.dir.parent().unwrap();
    let sdk = work.join("sdk");
    let llvm = std::env::var_os("GBA_LLVM").unwrap_or_else(|| "/usr".into());
    let path = std::env::join_paths(
        [Path::new(&llvm).join("bin"), work.join("libgba/tools")]
            .into_iter()
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let install = Command::new("sh")
        .current_dir(work)
        .env("GBA_LLVM", llvm)
        .env("PATH", &path)
        .args(["-ec", r#"
git init -q libgba
git -C libgba fetch --depth=1 https://github.com/tarcisiofischer/libgba.git 9e635189abe495ccce5b0bafc13b3f436dde0408
git -C libgba checkout --detach FETCH_HEAD
cmake -S libgba -B sdk-build -DLIBGBA_BUILD_TXT=OFF \
    --toolchain "$PWD/libgba/cmake/gba-toolchain.cmake" --install-prefix "$PWD/sdk"
cmake --build sdk-build
cmake --install sdk-build
"#])
        .output()
        .unwrap();
    assert!(install.status.success(), "libgba: {}", text(&install));

    // Relocate only the temporary copy. The example uses a system SDK by default.
    let board = "src/firmware/gba/board.toml";
    let config = fs::read_to_string(project.dir.join(board)).unwrap();
    project.write(
        board,
        &config.replace("/usr/", &format!("{}/", sdk.display())),
    );
    let build = || build_board(&project, "gba", &path);
    build();
    assert!(project.exists("build/debug/gen/project/src/firmware/gba/spritesheet_wave.inc"));
    let rom = project.dir.join("build/firmware/gba/debug/firmware.gba");
    assert!(fs::metadata(rom).unwrap().len() > 0);
    assert!(!build().contains("Generating"));
}

const NES_EXAMPLE: &str = "embedded/6502/nes-color-cycle";

#[test]
#[ignore = "downloads a pinned LLVM-MOS toolchain from GitHub"]
fn nes_example_builds_with_pinned_llvm_mos() {
    let project = Project::copy_example(&example_path(NES_EXAMPLE));
    let work = project.dir.parent().unwrap();
    // Use an installed toolchain when MOS_TOOLCHAIN names one; otherwise
    // download the pinned llvm-mos release and verify its sha256.
    let bin = match std::env::var_os("MOS_TOOLCHAIN") {
        Some(dir) => PathBuf::from(dir).join("bin"),
        None => {
            let install = Command::new("sh")
                .current_dir(work)
                .args(["-ec", r#"
                    curl -sSL --fail -o llvm-mos.tar.xz \
                        https://github.com/llvm-mos/llvm-mos-sdk/releases/download/v23.0.1/llvm-mos-linux.tar.xz
                    echo "bd76dd5a826b83e438bf55dbdd512d65d4600ba80fda919dca633cad76f023cc  llvm-mos.tar.xz" | sha256sum -c -
                    tar -xf llvm-mos.tar.xz
                "#])
                .output()
                .unwrap();
            assert!(install.status.success(), "llvm-mos: {}", text(&install));
            work.join("llvm-mos/bin")
        }
    };
    let path = std::env::join_paths(
        [bin]
            .into_iter()
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let build = || build_board(&project, "nes", &path);
    build();
    let rom = project.dir.join("build/firmware/nes/debug/firmware.nes");
    let linked = fs::read(rom.with_extension("elf")).unwrap();
    assert!(linked.starts_with(b"NES\x1a"), "output is not an iNES ROM");
    assert_eq!(fs::read(&rom).unwrap(), linked);
    assert!(!build().contains("Copying"));
    fs::remove_file(&rom).unwrap();
    let restored = build();
    assert!(!restored.contains("Linking"), "{restored}");
    assert_eq!(fs::read(&rom).unwrap(), linked);
}

fn build_board(project: &Project, board: &str, path: &std::ffi::OsStr) -> String {
    let out = Command::new(easypp())
        .current_dir(&project.dir)
        .env("PATH", path)
        .args(["build", "--board", board])
        .output()
        .unwrap();
    let log = text(&out);
    assert!(out.status.success(), "{log}");
    log
}

#[test]
fn examples_build_and_pass_their_tests() {
    fn directories(dir: &Path) -> impl Iterator<Item = PathBuf> + use<> {
        fs::read_dir(dir)
            .unwrap_or_else(|error| {
                panic!("cannot read example catalog {}: {error}", dir.display())
            })
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.is_dir() && !path.file_name().unwrap().to_string_lossy().starts_with('.')
            })
    }

    let mut examples: Vec<_> = directories(&example_path(""))
        .flat_map(|kind| directories(&kind))
        .flat_map(|library| directories(&library))
        // The GBA and NES examples have their own tests that install the
        // toolchain or SDK each one needs.
        .filter(|path| path != &example_path(GBA_EXAMPLE))
        .filter(|path| path != &example_path(NES_EXAMPLE))
        .filter(|path| path.join("src").is_dir() && path != &example_path("default/cli/hello"))
        .collect();
    examples.sort();
    assert!(!examples.is_empty());
    let mut failures = Vec::new();
    for example in examples {
        let name = example.file_name().unwrap().to_string_lossy();
        eprintln!("Checking example {name}");
        let project = Project::copy_example(&example);
        if project.exists("src/kernel-module") {
            let release = Command::new("uname").arg("-r").output().unwrap();
            let headers = Path::new("/lib/modules")
                .join(String::from_utf8_lossy(&release.stdout).trim())
                .join("build/Makefile");
            if !have("make") || !headers.is_file() {
                eprintln!(
                    "Checking only the user-space targets in {name}; kernel build tools or headers are missing"
                );
                project.remove("src/kernel-module");
            }
        }
        if project.exists("src/firmware")
            && !(have("arm-none-eabi-gcc") && have("arm-none-eabi-g++"))
        {
            eprintln!(
                "Checking only the host targets in {name}; the bare-metal toolchain is missing"
            );
            project.remove("src/firmware");
        }
        let mut commands = vec![vec!["build", "-j4"], vec!["test", "-j4"]];
        if project.exists("conanfile.txt") {
            for args in &mut commands {
                args.push("--release");
            }
        }
        if matches!(name.as_ref(), "blockfall" | "life" | "asio-kv" | "qt-tasks")
            && example != example_path("hpc/cuda/life")
        {
            if have("clang-format") {
                commands.push(vec!["fmt", "--check"]);
            }
            if have("clang-tidy") {
                commands.push(vec!["lint", "-j4"]);
            }
        }
        for args in &commands {
            let out = project.run(args);
            if !out.status.success() {
                failures.push(format!("{name}: easypp {args:?}\n{}", text(&out)));
                break;
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
