use super::support::*;

#[test]
fn cuda_setup_errors_explain_how_to_fix_the_toolchain() {
    use std::os::unix::fs::PermissionsExt;

    let p = Project::new("cuda-setup");
    p.remove("src");
    p.write("src/bin/demo.cu", "int main() { return 0; }\n");
    fs::create_dir_all(p.dir.join("toolkit/bin")).unwrap();
    let build = || {
        let out = Command::new(easypp())
            .args(["build", "--release"])
            .current_dir(&p.dir)
            .env("PATH", p.dir.join("toolkit/bin"))
            .output()
            .unwrap();
        assert!(!out.status.success(), "{}", text(&out));
        text(&out)
    };
    let missing = build();
    assert!(
        missing.contains("Install the toolkit or add its bin directory to PATH"),
        "{missing}"
    );
    p.write(
        "toolkit/bin/nvcc",
        r#"#!/bin/sh
if [ "$1" = --list-gpu-code ]; then
  printf 'sm_75\nsm_90\n'
  exit 0
fi
printf 'crt/host_config.h:42: error: #error -- unsupported GNU version!\n' >&2
exit 1
"#,
    );
    fs::set_permissions(
        p.dir.join("toolkit/bin/nvcc"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let incomplete = build();
    assert!(
        incomplete.contains("missing cuda_runtime.h")
            && incomplete.contains("CUDA development files"),
        "{incomplete}"
    );
    p.write("toolkit/include/cuda_runtime.h", "");
    let incomplete = build();
    assert!(
        incomplete.contains("missing libcudart.so")
            && incomplete.contains("CUDA development files"),
        "{incomplete}"
    );
    p.write("toolkit/lib64/libcudart.so", "");
    let unsupported = build();
    assert!(
        unsupported.contains("unsupported GNU version"),
        "{unsupported}"
    );
    assert!(unsupported.contains("set NVCC_CCBIN"), "{unsupported}");

    // The failed compile selected nvcc's default with no GPU present.
    p.write(
        "toolkit/bin/nvidia-smi",
        "#!/bin/sh\necho \"Fixture, $GPU\"\n",
    );
    fs::set_permissions(
        p.dir.join("toolkit/bin/nvidia-smi"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let invoke = |gpu: &str, args: &[&str]| {
        let out = Command::new(easypp())
            .args(args)
            .current_dir(&p.dir)
            .env("PATH", p.dir.join("toolkit/bin"))
            .env_remove("CUDA_VISIBLE_DEVICES")
            .env("GPU", gpu)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
        text(&out)
    };
    for (gpu, code) in [("7.5", "sm_75"), ("9.0", "sm_90")] {
        let info = invoke(gpu, &["info"]);
        assert!(
            info.contains(&format!("CUDA architecture: {code}")),
            "{info}"
        );
    }
    for code in ["sm_75", "default"] {
        invoke("7.5", &["cuda-arch", code]);
        let info = invoke("9.0", &["info", "--no-cache"]);
        assert!(
            info.contains(&format!("CUDA architecture: {code}")),
            "{info}"
        );
    }

    p.write("easypp.conf", "[environment.lab]\n");
    invoke("9.0", &["cuda-arch", "sm_90", "--environment", "lab"]);
    assert!(
        invoke("7.5", &["info", "--environment", "local"]).contains("CUDA architecture: default")
    );
    for args in [
        &["info", "--environment", "lab"][..],
        &["info", "--environment", "lab", "--no-cache", "--release"],
    ] {
        let info = invoke("7.5", args);
        assert!(info.contains("CUDA architecture: sm_90"), "{info}");
    }
}

#[test]
fn cuda_builds_a_library_and_rebuilds_when_a_header_changes() {
    use std::os::unix::fs::PermissionsExt;

    if !have("nvcc") {
        eprintln!("Skipping CUDA smoke test: nvcc is not on PATH");
        return;
    }
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/cuda");
    let p = Project::copy_example(&fixture);
    assert!(p.ok(&["info"]).contains("choose on first CUDA build"));
    let output = Command::new("nvcc")
        .arg("--list-gpu-code")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output));
    let capability: u16 = String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .filter_map(|code| code.strip_prefix("sm_")?.parse().ok())
        .min()
        .unwrap();
    let architecture = format!("sm_{capability}");
    p.write(
        "tools/nvidia-smi",
        &format!(
            "#!/bin/sh\nprintf 'Fixture GPU, {}.{}\\n'\n",
            capability / 10,
            capability % 10
        ),
    );
    fs::set_permissions(
        p.dir.join("tools/nvidia-smi"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let path = std::env::join_paths(
        std::iter::once(p.dir.join("tools"))
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    // Keep the simulated GPU visible for the entire incremental build sequence.
    let ok = |args: &[&str]| {
        let out = Command::new(easypp())
            .args(args)
            .current_dir(&p.dir)
            .env("PATH", &path)
            .env_remove("CUDA_VISIBLE_DEVICES")
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
        text(&out)
    };
    let first = ok(&["run", "-j4", "-v"]);
    assert!(first.contains("CUDA runtime"), "{first}");
    assert!(first.contains(&format!("-arch={architecture}")), "{first}");
    assert!(first.contains("Device linking demo"), "{first}");
    assert!(first.contains("-fsanitize=undefined"), "{first}");
    assert!(!first.contains("-fsanitize=address"), "{first}");
    assert!(ok(&["info", "--no-cache"]).contains(&format!("CUDA architecture: {architecture}")));
    let invalid_architecture = p.fails(&["cuda-arch", "sm_9999"]);
    assert!(
        invalid_architecture.contains("unsupported CUDA architecture"),
        "{invalid_architecture}"
    );
    assert!(ok(&["info"]).contains(&format!("CUDA architecture: {architecture}")));
    let noop = ok(&["build", "-j4"]);
    assert!(
        !noop.contains("Compiling") && !noop.contains("Device linking"),
        "{noop}"
    );
    p.write(
        "src/libs/device/answer.cuh",
        "#pragma once\nconstexpr int answer = 40 + 2;\n",
    );
    let rebuilt = ok(&["run", "-j4"]);
    assert!(rebuilt.contains("Compiling src/libs/device/device.cu"));
    assert!(rebuilt.contains("Device linking demo"));
    assert!(rebuilt.contains("CUDA runtime"));
    let host_source = "src/bin/demo.cpp";
    let host_text = fs::read_to_string(p.dir.join(host_source)).unwrap();
    p.write(host_source, &format!("{host_text}\n// Host-only edit.\n"));
    let rebuilt = ok(&["build", "-j4"]);
    assert!(
        rebuilt.contains("Compiling src/bin/demo.cpp") && !rebuilt.contains("Device linking"),
        "{rebuilt}"
    );
    if have("cmake") && have("ninja") {
        ok(&["export-cmake"]);
        let cmake = fs::read_to_string(p.dir.join("CMakeLists.txt")).unwrap();
        assert!(cmake.contains(&format!("CMAKE_CUDA_ARCHITECTURES {capability}")));
        p.write("consumer/CMakeLists.txt", r#"cmake_minimum_required(VERSION 3.25)
project(consumer LANGUAGES CXX)
find_package(p CONFIG REQUIRED PATHS "${CMAKE_CURRENT_SOURCE_DIR}/../prefix" NO_DEFAULT_PATH)
file(GENERATE OUTPUT "options.txt" CONTENT "$<TARGET_GENEX_EVAL:p::device,$<TARGET_PROPERTY:p::device,INTERFACE_LINK_OPTIONS>>")
"#);
        let prefix = p.dir.join("prefix");
        for args in [
            &["-S", ".", "-B", "build-cmake", "-G", "Ninja"][..],
            &["--build", "build-cmake", "-j4"],
            &[
                "--install",
                "build-cmake",
                "--prefix",
                prefix.to_str().unwrap(),
            ],
            &["-S", "consumer", "-B", "build-consumer", "-G", "Ninja"],
        ] {
            let out = Command::new("cmake")
                .args(args)
                .current_dir(&p.dir)
                .env("CC", "clang")
                .env("CXX", "clang++")
                .output()
                .unwrap();
            assert!(out.status.success(), "cmake {args:?}:\n{}", text(&out));
        }
        let options = fs::read_to_string(p.dir.join("build-consumer/options.txt")).unwrap();
        assert!(
            options.contains("-fsanitize=undefined") && !options.contains("address"),
            "{options}"
        );
        let out = Command::new(p.dir.join("build-cmake/demo"))
            .output()
            .unwrap();
        assert!(
            out.status.success() && text(&out).contains("CUDA runtime"),
            "{}",
            text(&out)
        );
    }
    let configured = ok(&["cuda-arch", "default"]);
    assert!(configured.contains("CUDA architecture default") && !configured.contains("Compiling"));
    assert!(ok(&["info"]).contains("CUDA architecture: default"));
    let rebuilt = ok(&["build", "-j4"]);
    assert!(
        rebuilt.contains("Compiling src/libs/device/device.cu"),
        "{rebuilt}"
    );
    assert!(rebuilt.contains("Device linking demo"), "{rebuilt}");
    assert!(!rebuilt.contains("Compiling src/bin/demo.cpp"), "{rebuilt}");
}
