use super::support::*;

fn have_zig() -> bool {
    Command::new("zig")
        .arg("version")
        .output()
        .is_ok_and(|out| out.status.success())
}

fn zig_run(p: &Project, args: &[&str], cc: &str, cxx: &str) -> String {
    let out = Command::new(easypp())
        .args(args)
        .current_dir(&p.dir)
        .env("CC", cc)
        .env("CXX", cxx)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "easypp {args:?} failed:\n{}",
        text(&out)
    );
    text(&out)
}

#[test]
fn zig_host_debug_builds_sanitize_with_ubsan() {
    if !have_zig() {
        return;
    }
    let p = Project::new("zig-host");
    zig_run(&p, &["test"], "zig cc", "zig c++");

    p.remove("src/bin/hello.cpp");
    p.write(
        "src/bin/ub.cpp",
        "#include <cstdio>\n\
         int main() {\n\
             int *p = nullptr;\n\
             std::printf(\"%d\\n\", *p);\n\
             return 0;\n\
         }\n",
    );
    let out = Command::new(easypp())
        .arg("run")
        .current_dir(&p.dir)
        .env("CC", "zig cc")
        .env("CXX", "zig c++")
        .output()
        .unwrap();
    assert!(!out.status.success(), "UB should abort:\n{}", text(&out));
    assert!(text(&out).contains("null pointer"), "{}", text(&out));
}

#[test]
fn zig_mixed_drivers_use_compatible_sanitizers() {
    if !have_zig() || !have("clang") || !have("clang++") {
        return;
    }
    let p = Project::temporary("zig-mixed");
    p.write(
        "src/bin/mixed/answer.c",
        "int answer(int index) { int values[] = {41, 42}; return values[index]; }\n",
    )
    .write(
        "src/bin/mixed/main.cpp",
        "extern \"C\" int answer(int);\nint main() { return answer(1) != 42; }\n",
    );

    zig_run(&p, &["run"], "clang", "zig c++");
    zig_run(&p, &["run"], "zig cc", "clang++");
}

#[test]
fn zig_host_drives_cuda_builds_with_nvcc() {
    if !have_zig() || !have("nvcc") {
        return;
    }
    let p = Project::new("zig-cuda");
    p.remove("src/bin/hello.cpp");
    p.write(
        "src/bin/demo.cu",
        "#include <cuda_runtime.h>\n\
         \n\
         __global__ void add(int *v) { *v += 41; }\n\
         \n\
         int main() {\n\
             int *d;\n\
             cudaMalloc(&d, sizeof(int));\n\
             int h = 1;\n\
             cudaMemcpy(d, &h, sizeof(int), cudaMemcpyHostToDevice);\n\
             add<<<1, 1>>>(d);\n\
             cudaMemcpy(&h, d, sizeof(int), cudaMemcpyDeviceToHost);\n\
             cudaFree(d);\n\
             return h == 42 ? 0 : 1;\n\
         }\n",
    );
    zig_run(&p, &["build"], "zig cc", "zig c++");
    assert!(p.exists("build/debug/bin/demo"));
    if have("nvidia-smi") {
        let out = Command::new(p.dir.join("build/debug/bin/demo"))
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
    }
}

#[test]
fn zig_driver_arguments_cross_compile() {
    if !have_zig() {
        return;
    }
    let p = Project::new("zig-cross");
    p.remove("src");
    p.write(
        "src/bin/cross.cpp",
        "#include <cstdio>\nint main() { std::puts(\"ok\"); return 0; }\n",
    );

    zig_run(
        &p,
        &["build"],
        "zig cc -target x86_64-linux-musl",
        "zig c++ -target x86_64-linux-musl",
    );
    let exe = p.dir.join("build/debug/bin/cross");
    let bytes = fs::read(&exe).unwrap();
    assert!(bytes.starts_with(b"\x7fELF"));
    assert_eq!(&bytes[18..20], [0x3e, 0x00], "expected x86-64 ELF");
    #[cfg(all(unix, target_os = "linux", target_arch = "x86_64"))]
    {
        // The musl build is static, so it runs on any glibc host.
        let out = Command::new(&exe).output().unwrap();
        assert!(out.status.success(), "{}", text(&out));
        assert_eq!(text(&out), "ok\n");
    }

    zig_run(
        &p,
        &["build"],
        "zig cc -target x86_64-windows-gnu",
        "zig c++ -target x86_64-windows-gnu",
    );
    let bytes = fs::read(&exe).unwrap();
    assert!(bytes.starts_with(b"MZ"));
    assert!(bytes.windows(4).any(|w| w == b"PE\x00\x00"));

    zig_run(
        &p,
        &["build"],
        "zig cc -target aarch64-macos",
        "zig c++ -target aarch64-macos",
    );
    let bytes = fs::read(&exe).unwrap();
    assert_eq!(&bytes[0..4], [0xcf, 0xfa, 0xed, 0xfe]);
    assert_eq!(
        &bytes[4..8],
        [0x0c, 0x00, 0x00, 0x01],
        "expected arm64 Mach-O"
    );
}

#[test]
fn zig_cross_builds_arm64_musl() {
    if !have_zig() {
        return;
    }
    let p = Project::temporary("zig-cross-musl");
    p.write("src/bin/demo/a.c", "#include <stdlib.h>\nint answer(void) { return abs(-42); }\n")
        .write("src/bin/demo/b.cpp", "#include <cstdio>\nextern \"C\" int answer();\nint main() { std::printf(\"ARM64 %d\\n\", answer()); }\n");
    let triple = "aarch64-linux-musl";
    let out = zig_run(
        &p,
        &["build", "-v", "--target", triple],
        "zig cc",
        "zig c++",
    );
    assert!(out.contains("-target aarch64-linux-musl"), "{out}");
    let build = fs::read_dir(p.dir.join("build").join(triple))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let elf = fs::read(build.join("debug/bin/demo")).unwrap();
    assert_eq!(&elf[18..20], &[183, 0]); // EM_AARCH64
    if have("qemu-aarch64") || have("qemu-aarch64-static") {
        zig_run(
            &p,
            &["info", "--check", "--target", triple],
            "zig cc",
            "zig c++",
        );
        let run = zig_run(&p, &["run", "--target", triple], "zig cc", "zig c++");
        assert!(run.contains("ARM64 42"), "{run}");
    }
}
