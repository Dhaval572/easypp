use super::support::{Project, Watch, easypp, have, text};
use std::{fs, process::Command};

#[test]
fn builds_when_easypp_is_a_file_in_the_project_root() {
    let project = Project::new("standalone-easypp");
    project.write("easypp", "standalone executable placeholder");
    let result = project.ok(&["run", "--release"]);
    assert!(result.contains("Hello, world!"), "{result}");
}

#[test]
fn only_selected_components_run_generators_in_native_and_exported_builds() {
    if !have("python3") {
        return;
    }
    let p = Project::temporary("generator-exclusions");
    p.write("easypp.conf", r#"exclude = ["src/*/skip", "src/kernel-module/skip.c"]"#)
        .write("src/bin/main.c", "#include \"value.h\"\nint main(void) { return VALUE; }\n")
        .write("src/libs/skip/old.hpp", "#error excluded\n")
        .write("src/firmware/skip/board.toml", "invalid board\n")
        .write("src/kernel-module/skip.c", "#error excluded\n")
        .write("easypp/generate.py", r##"import json, sys
from pathlib import Path
if sys.argv[1] == "plan":
    components = {"app": "src/bin/main.c", "library": "src/libs/skip",
                  "board": "src/firmware/skip", "module": "src/kernel-module/skip.c"}
    print(json.dumps([dict(name=k, component=v, outputs=["value.h"]) for k,v in components.items()]))
elif sys.argv[2] == "app":
    (Path(sys.argv[3]) / "value.h").write_text("#define VALUE 0\n")
else:
    sys.exit("unexpected generator " + sys.argv[2])
"##);
    let check = p.ok(&["info", "--check"]);
    assert!(!check.contains("Kernel"), "{check}");
    p.ok(&["build"]);
    p.ok(&["export-cmake"]);
    for args in [
        &["-S", ".", "-B", "out", "-G", "Ninja"][..],
        &["--build", "out"],
    ] {
        let output = Command::new("cmake")
            .current_dir(&p.dir)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output));
    }
}

#[test]
fn decorated_generators_track_each_match_and_export_to_cmake() {
    if !have("python3") {
        return;
    }
    let project = Project::temporary("decorated-generator");
    project
        .write(
            "src/bin/demo/main.cpp",
            "#include \"first.h\"\nint main() { return VALUE != 42; }\n",
        )
        .write("src/bin/demo/first.value", "42")
        .write(
            "easypp/generate.py",
            r##"from easypp import generate

@generate("src/bin/demo/*.value", "{stem}.h")
def header(source, output):
    output.write_text("#define VALUE " + source.read_text())

@generate("data/*.value", "extra/{stem}.h", component="src/bin/demo")
def extra(source, output):
    output.write_bytes(source.read_bytes())
"##,
        )
        .write("data/first.value", "extra");
    let build = || project.ok(&["build", "--release"]);
    let generated = project.dir.join("build/release/gen/project/src/bin/demo");
    build();
    assert_eq!(
        fs::read_to_string(generated.join("extra/first.h")).unwrap(),
        "extra"
    );
    assert!(!build().contains("Generating"));
    project.write("src/bin/demo/second.value", "7");
    build();
    assert!(generated.join("second.h").exists());
    project.write("src/bin/demo/second.value", "123");
    let edited = build();
    assert!(edited.contains("(header-second)"), "{edited}");
    assert!(!edited.contains("(header-first)"), "{edited}");
    assert_eq!(
        fs::read_to_string(generated.join("second.h")).unwrap(),
        "#define VALUE 123"
    );
    project.remove("src/bin/demo/second.value");
    build();
    assert!(!generated.join("second.h").exists());

    if have("cmake") && have("ninja") {
        project.ok(&["export-cmake"]);
        run_cmake(
            &project,
            &[
                "-S",
                ".",
                "-B",
                "build-cmake",
                "-G",
                "Ninja",
                "-DCMAKE_BUILD_TYPE=Release",
            ],
        );
        run_cmake(&project, &["--build", "build-cmake"]);
        assert!(project.dir.join("build-cmake/demo").exists());
    }
}

#[test]
fn tracked_generator_plan_is_reused_and_notices_new_inputs() {
    if !have("python3") {
        return;
    }
    let project = Project::temporary("cached-generator-plan");
    project
        .write("src/bin/main.cpp", "int main() {}\n")
        .write("data/first.txt", "first")
        .write(
            "easypp/generate.py",
            r#"import json
from pathlib import Path
import sys

if sys.argv[1] == "plan":
    print("planning fixture", file=sys.stderr)
    jobs = [{"name": source.stem, "component": "src/bin/main.cpp",
             "inputs": [str(source)], "outputs": [source.name]}
            for source in sorted(Path("data").glob("*.txt"))]
    print(json.dumps({"jobs": jobs, "plan_inputs": ["data"]}))
else:
    source = sys.argv[2] + ".txt"
    (Path(sys.argv[3]) / source).write_bytes((Path("data") / source).read_bytes())
"#,
        );
    let build = || project.ok(&["build", "--release"]);
    assert!(build().contains("planning fixture"));
    assert!(!build().contains("planning fixture"));
    assert!(
        project
            .ok(&["build", "--release", "--no-cache"])
            .contains("planning fixture")
    );
    project.write("data/second.txt", "second");
    assert!(build().contains("planning fixture"));
    assert!(project.exists("build/release/gen/project/src/bin/main.cpp/second.txt"));
    assert!(!build().contains("planning fixture"));
}

#[test]
fn generated_library_headers_use_the_public_include_namespace() {
    if !have("python3") {
        return;
    }
    let project = Project::temporary("generated-library-header");
    project
        .write("data/version", "12")
        .write(
            "src/libs/provider/version.cpp",
            "int version() { return 12; }\n",
        )
        .write(
            "src/bin/client.cpp",
            "#include <provider/version.h>\nint main() { return version() != EXPECTED; }\n",
        )
        .write(
            "easypp/generate.py",
            r#"import json
from pathlib import Path
import sys

if sys.argv[1] == "plan":
    print(json.dumps([{"name": "version", "component": "src/libs/provider",
                       "inputs": ["data/version"], "outputs": ["version.h"]}]))
else:
    value = Path("data/version").read_text()
    (Path(sys.argv[3]) / "version.h").write_text(f"int version();\n#define EXPECTED {value}\n")
"#,
        );
    project.ok(&["run", "--release", "client"]);
    project.write("data/version", "13").write(
        "src/libs/provider/version.cpp",
        "int version() { return 13; }\n",
    );
    let output = project.ok(&["run", "--release", "client"]);
    assert!(output.contains("Compiling src/bin/client.cpp"), "{output}");
}

#[test]
fn project_generator_runs_dependencies_and_rebuilds_missing_outputs() {
    if !have("python3") {
        return;
    }
    let project = Project::temporary("project-generator");
    project
        .write("data/message.txt", "first")
        .write("data/previous.txt", "previous")
        .write(
            "src/bin/demo/main.cpp",
            "#include \"value.h\"\n#include <cstdio>\nint main() { std::puts(value()); }\n",
        )
        .write("src/bin/other.cpp", "int main() {}\n")
        .write(
            "easypp/generate.py",
            r#"import json
import os
from pathlib import Path
import sys

if sys.argv[1] == "plan":
    print(json.dumps([
        {"name": "code", "component": "src/bin/demo",
         "generated_inputs": ["intermediate.txt"], "outputs": ["value.h", "value.cpp"]},
        {"name": "text", "component": "src/bin/demo",
         "inputs": ["data/message.txt"], "outputs": ["intermediate.txt"]},
        {"name": "other", "component": "src/bin/other.cpp", "outputs": ["unused.h"]},
    ]))
else:
    name = sys.argv[2]
    output = Path(sys.argv[3])
    if name == "text":
        (output / "intermediate.txt").write_text(Path("data/message.txt").read_text())
        # A reproducible generator may normalize all its timestamps.
        os.utime(output / "intermediate.txt", (1000, 1000))
    elif name == "other":
        raise SystemExit("unselected generator ran")
    else:
        text = (output / "intermediate.txt").read_text()
        (output / "value.h").write_text("const char *value();\n")
        (output / "value.cpp").write_text(
            '#include "value.h"\nconst char *value() { return ' + json.dumps(text) + '; }\n')
"#,
        );
    let run = || project.ok(&["run", "--release", "demo"]);
    let first = run();
    assert!(first.contains("easypp/generate.py (text)"), "{first}");
    assert!(first.contains("easypp/generate.py (code)"), "{first}");
    assert!(first.lines().any(|line| line == "first"), "{first}");
    let unchanged = run();
    assert!(!unchanged.contains("Generating"), "{unchanged}");

    project.remove("build/release/gen/project/src/bin/demo/value.cpp");
    let restored = run();
    assert!(restored.contains("easypp/generate.py (code)"), "{restored}");
    assert!(
        !restored.contains("easypp/generate.py (text)"),
        "{restored}"
    );

    project.write("data/message.txt", "second");
    let changed = run();
    assert!(changed.contains("easypp/generate.py (text)"), "{changed}");
    assert!(changed.lines().any(|line| line == "second"), "{changed}");
    assert!(!run().contains("Generating"));

    // The target predates the last build, but the link itself is new.
    project.remove("data/message.txt");
    std::os::unix::fs::symlink("previous.txt", project.dir.join("data/message.txt")).unwrap();
    let linked = run();
    assert!(linked.lines().any(|line| line == "previous"), "{linked}");
    assert!(!run().contains("Generating"));
}

#[test]
fn cmake_exports_project_generator_jobs_and_installs_generated_headers() {
    if !have("python3") || !have("cmake") || !have("ninja") {
        return;
    }
    let project = Project::temporary("export-generator");
    let script = r#"import json
import sys
from pathlib import Path

if sys.argv[1] == "plan":
    extra = ["extra.hpp"] if Path("data/layout").read_text() == "extra" else []
    print(json.dumps({"plan_inputs": ["data/layout"], "jobs": [
        {"name": "text", "component": "src/libs/message",
         "inputs": ["data/message.txt"], "outputs": ["data/message.txt"]},
        {"name": "library", "component": "src/libs/message",
         "generated_inputs": ["data/message.txt"], "outputs": ["api.hpp", "message.cpp"]},
        {"name": "firmware", "component": "src/firmware/board", "outputs": ["pins.h"]},
        {"name": "constants", "component": "src/libs/constants", "outputs": ["constants.hpp"]},
        {"name": "executable", "component": "src/bin/app.cpp", "outputs": ["suffix.hpp"] + extra},
    ]}))
else:
    name = sys.argv[2]
    output = Path(sys.argv[3])
    if name == "text":
        (output / "data/message.txt").write_text(Path("data/message.txt").read_text())
    elif name == "library":
        (output / "api.hpp").write_text("const char *message();\n")
        body = json.dumps((output / "data/message.txt").read_text())
        (output / "message.cpp").write_text('#include "api.hpp"\nconst char *message() { return ' + body + '; }\n')
    elif name == "constants":
        (output / "constants.hpp").write_text('inline const char *punctuation = "!";\n')
    else:
        (output / "suffix.hpp").write_text('inline const char *suffix = "!";\n')
        if Path("data/layout").read_text() == "extra":
            (output / "extra.hpp").write_text("// An output added after the original export.\n")
"#;
    project
        .write("easypp/generate.py", script)
        .write("data/message.txt", "before")
        .write("data/layout", "standard")
        .write("src/libs/message/.keep", "")
        .write("src/libs/constants/.keep", "")
        .write("src/firmware/board/.keep", "")
        .write("src/bin/app.cpp", "#include <message/api.hpp>\n#include <constants/constants.hpp>\n#include \"suffix.hpp\"\n#include <cstdio>\nint main() { std::printf(\"%s%s%s\\n\", message(), punctuation, suffix); }\n");
    project.ok(&["export-cmake"]);
    project.remove("build");

    let cmake = |args: &[&str]| run_cmake(&project, args);
    cmake(&[
        "-S",
        ".",
        "-B",
        "build-cmake",
        "-G",
        "Ninja",
        "-DCMAKE_BUILD_TYPE=Release",
        "-DEASYPP_EXECUTABLE=",
    ]);
    let build = || cmake(&["--build", "build-cmake", "--target", "app", "-j4"]);
    let run = || {
        let output = Command::new(project.dir.join("build-cmake/app"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output));
        text(&output)
    };
    let output = build();
    assert!(output.contains("generate.py (text)"), "{output}");
    assert!(output.contains("generate.py (library)"), "{output}");
    assert_eq!(run().trim(), "before!!");
    assert!(build().contains("no work to do"));

    project.write("data/message.txt", "after");
    let output = build();
    assert!(output.contains("generate.py (library)"), "{output}");
    assert!(!output.contains("generate.py (executable)"), "{output}");
    assert_eq!(run().trim(), "after!!");
    let layout = fs::read_dir(project.dir.join("build-cmake/easypp-generated"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .file_name();
    let generated = format!(
        "build-cmake/easypp-generated/{}/src/libs/message/api.hpp",
        layout.to_string_lossy()
    );
    project.remove(&generated);
    let output = build();
    assert!(output.contains("generate.py (library)"), "{output}");
    assert!(!output.contains("generate.py (text)"), "{output}");
    assert!(project.exists(&generated));

    let prefix = project.dir.join("prefix");
    cmake(&[
        "--install",
        "build-cmake",
        "--prefix",
        prefix.to_str().unwrap(),
    ]);
    assert!(prefix.join("include/message/api.hpp").is_file());
    assert!(prefix.join("include/constants/constants.hpp").is_file());
    let consumer = Project::temporary("installed-generator-library");
    consumer.write("main.cpp", "#include <message/api.hpp>\n#include <string_view>\nint main() { return std::string_view(message()) != \"after\"; }\n");
    consumer.write("CMakeLists.txt", "cmake_minimum_required(VERSION 3.25)\nproject(consumer LANGUAGES CXX)\nfind_package(p CONFIG REQUIRED)\nadd_executable(consumer main.cpp)\ntarget_link_libraries(consumer PRIVATE p::message)\n");
    run_cmake(
        &consumer,
        &[
            "-S",
            ".",
            "-B",
            "build",
            "-G",
            "Ninja",
            &format!("-DCMAKE_PREFIX_PATH={}", prefix.display()),
        ],
    );
    run_cmake(&consumer, &["--build", "build"]);
    let output = Command::new(consumer.dir.join("build/consumer"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output));

    let bad = script.replace(
        "        (output / \"api.hpp\").write_text",
        "        sys.exit(0)\n        (output / \"api.hpp\").write_text",
    );
    project.write("easypp/generate.py", &bad);
    let output = Command::new("cmake")
        .args(["--build", "build-cmake"])
        .current_dir(&project.dir)
        .output()
        .unwrap();
    assert!(!output.status.success(), "{}", text(&output));
    assert!(text(&output).contains("did not create declared output"));
    project.write("easypp/generate.py", script);
    build();
    assert_eq!(run().trim(), "after!!");

    project.write("data/layout", "extra");
    let output = Command::new("cmake")
        .args(["--build", "build-cmake"])
        .current_dir(&project.dir)
        .output()
        .unwrap();
    assert!(!output.status.success(), "{}", text(&output));
    assert!(
        text(&output).contains("generator plan changed. Run easypp export-cmake --force"),
        "{}",
        text(&output)
    );
    project.ok(&["export-cmake", "--force"]);
    build();
    assert_eq!(run().trim(), "after!!");
}

fn run_cmake(project: &Project, args: &[&str]) -> String {
    let output = Command::new("cmake")
        .args(args)
        .current_dir(&project.dir)
        .env("CC", "clang")
        .env("CXX", "clang++")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "cmake {args:?}:\n{}",
        text(&output)
    );
    text(&output)
}

#[test]
fn generated_qt_resource_manifests_track_their_assets() {
    if !have("python3")
        || !std::process::Command::new("pkg-config")
            .args(["--exists", "Qt6Core"])
            .status()
            .is_ok_and(|status| status.success())
    {
        return;
    }
    let project = Project::temporary("generated-resource");
    project
        .write("data/raw.txt", "first")
        .write(
            "src/bin/example/main.cpp",
            "#include <QFile>\n#include <cstdio>\nint main() { QFile f(\":/raw\"); if (!f.open(QIODevice::ReadOnly)) return 1; std::puts(f.readAll().constData()); }\n",
        )
        .write(
            "easypp/generate.py",
            r#"import json
from pathlib import Path
import sys
import xml.etree.ElementTree as ET

if sys.argv[1] == "plan":
    print(json.dumps([{"name": "manifest", "component": "src/bin/example",
                       "outputs": ["assets.qrc"]}]))
else:
    manifest = ET.Element("RCC")
    resource = ET.SubElement(manifest, "qresource")
    ET.SubElement(resource, "file", alias="raw").text = str(Path("data/raw.txt").resolve())
    ET.ElementTree(manifest).write(Path(sys.argv[3]) / "assets.qrc")
"#,
        );
    let run = || project.ok(&["run", "--release", "example"]);
    let first = run();
    assert!(first.contains("Generating rcc"), "{first}");
    assert!(first.lines().any(|line| line == "first"), "{first}");
    project.write("data/raw.txt", "second");
    let changed = run();
    assert!(changed.contains("Generating rcc"), "{changed}");
    assert!(!changed.contains("easypp/generate.py"), "{changed}");
    assert!(changed.lines().any(|line| line == "second"), "{changed}");

    if have("cmake") && have("ninja") {
        project.ok(&["export-cmake"]);
        run_cmake(
            &project,
            &[
                "-S",
                ".",
                "-B",
                "build-cmake",
                "-G",
                "Ninja",
                "-DCMAKE_BUILD_TYPE=Release",
            ],
        );
        let build = || run_cmake(&project, &["--build", "build-cmake", "-j2"]);
        build();
        project.write("data/raw.txt", "third");
        let updated = build();
        assert!(!updated.contains("generate.py (manifest)"), "{updated}");
        let output = Command::new(project.dir.join("build-cmake/example"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output));
        assert_eq!(text(&output).trim(), "third");
    }
}

#[test]
fn macro_probe_caches_dependencies_on_generated_qt_headers() {
    if !Command::new("pkg-config")
        .args(["--exists", "Qt6Core"])
        .status()
        .is_ok_and(|status| status.success())
    {
        return;
    }
    let project = Project::temporary("cached-macro-moc");
    project
        .write("src/bin/demo/value.h", "inline int value() { return 42; }\n")
        .write(
            "src/bin/demo/main.cpp",
            "#include <QObject>\n#define HEADER \"value.h\"\n#include HEADER\nclass Demo : public QObject {\n    Q_OBJECT\n};\nint main() { return value() != 42; }\n#include \"main.moc\"\n",
        );
    for _ in 0..2 {
        project.ok(&["run", "--release", "demo"]);
    }
    let cache = fs::read_to_string(project.dir.join("build/release/macro-includes.json")).unwrap();
    assert!(cache.contains("main.moc"), "{cache}");
}

#[test]
fn qt_resource_manifests_with_the_same_basename_link_together() {
    if !std::process::Command::new("pkg-config")
        .args(["--exists", "Qt6Core"])
        .status()
        .is_ok_and(|status| status.success())
    {
        return;
    }
    let project = Project::temporary("qt-resource-names");
    for prefix in ["first", "second"] {
        let source = format!("src/bin/demo/{prefix}");
        project.write(&format!("{source}/value.txt"), prefix).write(
            &format!("{source}/assets.qrc"),
            &format!(
                "<RCC><qresource prefix=\"/{prefix}\"><file>value.txt</file></qresource></RCC>"
            ),
        );
    }
    project.write(
        "src/bin/demo/main.cpp",
        "#include <QFile>\nint main() { Q_INIT_RESOURCE(assets); return !(QFile::exists(\":/first/value.txt\") && QFile::exists(\":/second/value.txt\")); }\n",
    );
    project.ok(&["run", "--release", "demo"]);
}

#[test]
fn project_generator_rejects_output_paths_outside_the_build_directory() {
    if !have("python3") {
        return;
    }
    let project = Project::temporary("generator-paths");
    project
        .write("src/bin/demo/main.cpp", "int main() {}\n")
        .write(
            "easypp/generate.py",
            r#"import json
print(json.dumps([{"name": "escape", "component": "src/bin/demo",
                   "outputs": ["../escaped"]}]))
"#,
        );
    let error = project.fails(&["build", "--release"]);
    assert!(
        error.contains("easypp/generate.py") && error.contains("../escaped"),
        "{error}"
    );
    assert!(!error.contains("Generating"), "{error}");
}

#[test]
fn project_generator_handles_replaced_files_and_directories() {
    if !have("python3") {
        return;
    }
    let project = Project::temporary("generator-output-layout");
    project.write("src/bin/demo.cpp", "int main() {}\n").write(
        "easypp/generate.py",
        r#"import json
from pathlib import Path
import sys

name = Path("data/output").read_text()
if sys.argv[1] == "plan":
    print(json.dumps([{"name": "config", "component": "src/bin/demo.cpp",
                       "inputs": ["data/output"], "outputs": [name]}]))
else:
    (Path(sys.argv[3]) / name).write_text("generated")
"#,
    );
    for path in ["config", "config/version.txt", "config"] {
        project.write("data/output", path);
        project.ok(&["build", "--release"]);
        let output = project
            .dir
            .join("build/release/gen/project/src/bin/demo.cpp")
            .join(path);
        assert!(output.is_file(), "missing {}", output.display());
    }
}

#[test]
fn lists_generated_tests_without_running_generation_jobs() {
    if !have("python3") {
        return;
    }
    let project = Project::temporary("list-generated-tests");
    project.write("src/tests/unrelated/.keep", "");
    project.write("src/tests/generated/.keep", "").write(
        "easypp/generate.py",
        r#"import json
from pathlib import Path
import sys

if sys.argv[1] == "plan":
    print(json.dumps([{"name": "test", "component": "src/tests/generated",
                       "outputs": ["main.cpp"]},
                      {"name": "other", "component": "src/tests/unrelated",
                       "outputs": ["main.cpp"]}]))
else:
    assert sys.argv[2] == "test", "ran an unrelated job"
    (Path(sys.argv[3]) / "main.cpp").write_text("int main() {}\n")
"#,
    );
    assert_eq!(
        project.ok(&["test", "--list"]).trim(),
        "generated\nunrelated"
    );
    assert_eq!(project.ok(&["test", "gen", "--list"]).trim(), "generated");
    assert!(!project.exists("build"));
    assert!(
        project
            .ok(&["test", "gen", "--release"])
            .contains("1 passed")
    );

    project.write("src/tests/normal.c", "int main(void) {}\n");
    project.ok(&["test", "normal", "--release"]);
    let database = fs::read_to_string(project.dir.join("compile_commands.json")).unwrap();
    assert!(
        database.contains("gen/project/src/tests/generated/main.cpp"),
        "{database}"
    );
    assert!(project.exists("build/release/tests/generated"));
}

#[test]
fn watch_recovers_when_a_missing_generator_input_is_created() {
    if !have("python3") {
        return;
    }
    let project = Project::temporary("watch-generator-inputs");
    project.write("src/bin/demo.cpp", "int main() {}\n").write(
        "easypp/generate.py",
        r#"import json
from pathlib import Path
import sys

if sys.argv[1] == "plan":
    print(json.dumps([{"name": "data", "component": "src/bin/demo.cpp",
                       "inputs": ["data/input"], "outputs": ["data.txt"]}]))
else:
    (Path(sys.argv[3]) / "data.txt").write_text(Path("data/input").read_text())
"#,
    );
    let mut watch = Watch::start(&project, Command::new(easypp()));
    watch.until(|log| log.contains("missing input data/input"));
    project.write("data/input", "created");
    watch.until(|_| project.exists("build/release/gen/project/src/bin/demo.cpp/data.txt"));
}

#[test]
fn project_generator_rejects_a_cycle_before_running_any_jobs() {
    if !have("python3") {
        return;
    }
    let project = Project::temporary("generator-cycle");
    project.write("src/bin/demo.cpp", "int main() {}\n").write(
        "easypp/generate.py",
        r#"import json
import sys

if sys.argv[1] != "plan":
    raise SystemExit("a job ran before the plan was validated")

print(json.dumps([
    {"name": "first", "component": "src/bin/demo.cpp", "outputs": ["a.h"],
     "generated_inputs": ["b.h"]},
    {"name": "second", "component": "src/bin/demo.cpp", "outputs": ["b.h"],
     "generated_inputs": ["a.h"]},
    {"name": "independent", "component": "src/bin/demo.cpp", "outputs": ["independent.h"]},
]))
"#,
    );
    let error = project.fails(&["build", "--release"]);
    assert!(error.contains("cycle among jobs: first, second"), "{error}");
    assert!(!error.contains("Generating"), "{error}");
}

#[test]
fn ready_generators_do_not_wait_for_unrelated_work() {
    if !have("python3") {
        return;
    }
    let project = Project::temporary("generator-scheduling");
    project.write("src/bin/demo.cpp", "int main() {}\n").write(
        "easypp/generate.py",
        r#"import json
from pathlib import Path
import sys
import time

if sys.argv[1] == "plan":
    print(json.dumps([
        {"name": "a-independent", "component": "src/bin/demo.cpp", "outputs": ["end.txt"]},
        {"name": "b-start", "component": "src/bin/demo.cpp", "outputs": ["start.txt"]},
        {"name": "c-follow-up", "component": "src/bin/demo.cpp", "outputs": ["ready.txt"],
         "generated_inputs": ["start.txt"]},
    ]))
else:
    job = sys.argv[2]
    directory = Path(sys.argv[3])
    if job == "a-independent":
        deadline = time.monotonic() + 5
        while not (directory / "ready.txt").exists():
            if time.monotonic() > deadline:
                raise SystemExit("a ready job waited for unrelated work")
            time.sleep(0.01)
        (directory / "end.txt").touch()
    elif job == "b-start":
        (directory / "start.txt").touch()
    else:
        (directory / "ready.txt").touch()
"#,
    );
    project.ok(&["build", "--release", "-j2"]);
}

#[cfg(unix)]
#[test]
fn generator_arguments_preserve_non_utf8_project_paths() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    if !have("python3") {
        return;
    }
    let mut project = Project::temporary("generator-native-path");
    project.dir.push(OsStr::from_bytes(b"checkout-\xff"));
    project.write("src/bin/demo.cpp", "int main() {}\n").write(
        "easypp/generate.py",
        r#"import json
from pathlib import Path
import sys

if sys.argv[1] == "plan":
    print(json.dumps([{"name": "native", "component": "src/bin/demo.cpp",
                       "outputs": ["value.txt"]}]))
else:
    (Path(sys.argv[3]) / "value.txt").write_text("ok")
"#,
    );
    project.ok(&["build", "--release"]);
    assert!(project.exists("build/release/gen/project/src/bin/demo.cpp/value.txt"));
    let unchanged = project.ok(&["build", "--release"]);
    assert!(!unchanged.contains("Generating"), "{unchanged}");
}
