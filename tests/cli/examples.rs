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
    board_command(&project, &path, &["info", "--check"]);
    let build = || board_command(&project, &path, &["build", "--board", "gba"]);
    build();
    assert!(project.exists("build/debug/gen/project/src/firmware/gba/spritesheet_wave.inc"));
    let rom = project.dir.join("build/firmware/gba/debug/firmware.gba");
    assert!(fs::metadata(rom).unwrap().len() > 0);
    assert!(!build().contains("Generating"));
}

const MOS_EXAMPLES: &[(&str, &str, &str, &[u8])] = &[
    ("embedded/6502/nes-color-cycle", "nes", "nes", b"NES\x1a"),
    ("embedded/6502/c64-raster", "c64", "prg", b"\x01\x08"),
    ("embedded/6502/atari-trail", "atari8", "xex", b"\xff\xff"),
    ("embedded/6502/cx16-strings", "cx16", "prg", b"\x01\x08"),
];

#[test]
#[ignore = "downloads a pinned LLVM-MOS toolchain from GitHub"]
fn examples_build_with_pinned_llvm_mos() {
    let sdk = tempfile::tempdir().unwrap();
    let work = sdk.path();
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
    for &(example, board, extension, signature) in MOS_EXAMPLES {
        let project = Project::copy_example(&example_path(example));
        board_command(&project, &path, &["info", "--check"]);
        let build = || board_command(&project, &path, &["build", "--board", board]);
        build();
        let image = project
            .dir
            .join(format!("build/firmware/{board}/debug/firmware.elf"));
        let rom = image.with_extension(extension);
        // A valid image header alone does not guarantee that the startup
        // library was linked. LLVM-MOS keeps the symbols in a companion ELF.
        let symbols = Command::new("llvm-nm")
            .env("PATH", &path)
            .arg(image.with_extension("elf.elf"))
            .output()
            .unwrap();
        assert!(
            symbols.status.success() && text(&symbols).contains(" T __do_init_stack"),
            "{example}: missing stack initialization\n{}",
            text(&symbols)
        );
        let linked = fs::read(image).unwrap();
        assert!(
            linked.starts_with(signature),
            "{example}: invalid {extension} header"
        );
        assert_eq!(fs::read(&rom).unwrap(), linked);
        assert!(!build().contains("Copying"));
        fs::remove_file(&rom).unwrap();
        let restored = build();
        assert!(!restored.contains("Linking"), "{restored}");
        assert_eq!(fs::read(&rom).unwrap(), linked);
    }
}

fn board_command(project: &Project, path: &std::ffi::OsStr, args: &[&str]) -> String {
    let out = Command::new(easypp())
        .current_dir(&project.dir)
        .env("PATH", path)
        .args(args)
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

    /// Skip only when easypp names an external tool or package that is really
    /// absent here, or a header no system include directory provides. A tool
    /// that exists but fails is a real example failure, and so is a typo'd
    /// system include.
    fn missing_external_dependency(output: &str) -> bool {
        for line in output.lines() {
            if let Some(message) = line.strip_prefix("error: ") {
                let quoted = message
                    .split_once('`')
                    .and_then(|(_, rest)| rest.split_once('`'))
                    .filter(|(_, tail)| tail.starts_with(" was not found"));
                let named = quoted.map(|(_, name)| name).or_else(|| {
                    [" requires ", " needs ", " require "]
                        .iter()
                        .find_map(|marker| message.split_once(marker))
                        .map(|(_, rest)| {
                            rest.split([';', ' ', '\n'])
                                .next()
                                .unwrap_or(rest)
                                .trim_end_matches(['.', ','])
                        })
                });
                // Only a tool or package name is probed. Angle brackets, flags
                // and prose ("requires --linkage static") are not names.
                let plausible = |name: &str| {
                    name.bytes()
                        .next()
                        .is_some_and(|b| b.is_ascii_alphanumeric())
                        && name.bytes().all(|b| {
                            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-')
                        })
                };
                let absent = named.filter(|name| plausible(name)).is_some_and(|name| {
                    let name = name.to_ascii_lowercase();
                    !have(&name) && !pkg_exists(&name)
                });
                if absent {
                    return true;
                }
            }
            let header = line
                .strip_prefix("help: '")
                .and_then(|rest| rest.split("' is not part of the project").next());
            if header.is_some_and(|header| {
                !Path::new("/usr/include").join(header).exists()
                    && !Path::new("/usr/local/include").join(header).exists()
            }) {
                return true;
            }
        }
        false
    }

    fn pkg_exists(package: &str) -> bool {
        Command::new("pkg-config")
            .arg("--exists")
            .arg(package)
            .status()
            .is_ok_and(|status| status.success())
    }

    let mut examples: Vec<_> = directories(&example_path(""))
        .flat_map(|kind| directories(&kind))
        .flat_map(|library| directories(&library))
        // Dedicated tests install the SDKs for these boards.
        .filter(|path| path != &example_path(GBA_EXAMPLE))
        .filter(|path| !MOS_EXAMPLES.iter().any(|(name, ..)| path.ends_with(name)))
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
        if ![
            "src/bin",
            "src/libs",
            "src/tests",
            "src/kernel-module",
            "src/firmware",
        ]
        .iter()
        .any(|dir| project.exists(dir))
        {
            eprintln!(
                "Skipping {name}; only bare-metal targets exist and their toolchain is missing"
            );
            continue;
        }
        let mut commands = vec![vec!["build", "-j4"], vec!["test", "-j4"]];
        if let Ok(relative) = example.strip_prefix(example_path("packages")) {
            let provider = relative.iter().next().unwrap().to_str().unwrap();
            let target = "x86_64-w64-mingw32.static";
            let available = match provider {
                "conan" => have("conan"),
                "vcpkg" => easypp_deps::dependency::vcpkg_program().is_some(),
                "spack" => have("spack"),
                "mxe" => std::env::var_os("MXE_ROOT").is_some() || have(&format!("{target}-gcc")),
                _ => panic!("unknown package example provider {provider}"),
            };
            if !available {
                eprintln!("Skipping {name} because {provider} is unavailable");
                continue;
            }
            let first = if provider == "mxe" {
                vec!["build", "--release", "--target", target]
            } else {
                vec!["run", "--release"]
            };
            let mut reuse = first.clone();
            reuse.push("--no-provision");
            commands = vec![first, reuse];
        } else if project.exists("conanfile.txt") {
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
                let output = text(&out);
                if missing_external_dependency(&output) {
                    eprintln!("Skipping {name}; an external dependency or tool is missing");
                    break;
                }
                failures.push(format!("{name}: easypp {args:?}\n{output}"));
                break;
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
