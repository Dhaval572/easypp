use super::support::{Project, have};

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
        .write(
            "src/bin/demo/main.cpp",
            "#include \"value.h\"\n#include <cstdio>\nint main() { std::puts(value()); }\n",
        )
        .write("src/bin/other.cpp", "int main() {}\n")
        .write(
            "easypp/generate.py",
            r#"import json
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
