use super::support::*;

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
