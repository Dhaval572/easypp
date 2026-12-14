use super::support::*;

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
    if !have("zig") {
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
fn zig_host_drives_cuda_builds_with_nvcc() {
    if !have("zig") || !have("nvcc") {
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
    if !have("zig") {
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
    assert_eq!(&bytes[16..18], [0x3e, 0x00], "expected x86-64 ELF");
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
        [0x0c, 0x00, 0x00, 0x00],
        "expected arm64 Mach-O"
    );
}
