use super::support::*;

const HEADER: &str = "/// Total for all purchases.\nint total(int price);\n";

#[test]
fn documentation_validates_configuration_and_output_before_launch() {
    let p = Project::temporary("doc-validation");
    p.write("src/bin/main.c", "int main() {}\n")
        .write("docs/other.py", "raise RuntimeError('unexpected script')");
    assert!(
        p.fails(&["doc", "--config", "docs/other.py"])
            .contains("expected Doxyfile")
    );
    assert!(
        p.fails(&["doc", "--config", "missing/conf.py"])
            .contains("cannot find")
    );
    assert!(p.fails(&["doc", "--release"]).contains("does not apply"));
    assert!(!p.exists("build"));
    p.write("outside/index.html", "keep");
    fs::create_dir(p.dir.join("build")).unwrap();
    std::os::unix::fs::symlink("../outside", p.dir.join("build/doc")).unwrap();
    p.fails(&["doc"]);
    assert_eq!(
        fs::read_to_string(p.dir.join("outside/index.html")).unwrap(),
        "keep"
    );
}

#[test]
fn documentation_cannot_replace_its_own_configuration() {
    use std::os::unix::fs::symlink;
    if !have("doxygen") {
        return;
    }
    let p = Project::temporary("doc-config-in-output");
    p.write("src/libs/money/money.hpp", HEADER)
        .write("build/doc/settings/Doxyfile", "INPUT = src/libs/money\n")
        .write("build/doc/html/index.html", "previous")
        .write("external", "INPUT = src/libs/money\n");
    symlink("build/doc/settings", p.dir.join("settings")).unwrap();
    symlink("build/doc/settings/Doxyfile", p.dir.join("Doxyfile")).unwrap();
    symlink("../../external", p.dir.join("build/doc/Doxyfile")).unwrap();
    for config in [
        "build/doc/settings/Doxyfile",
        "settings/Doxyfile",
        "Doxyfile",
        "build/doc/Doxyfile",
    ] {
        let out = p.fails(&["doc", "--config", config]);
        assert!(
            out.contains("would be removed") && !out.contains("Documenting"),
            "{out}"
        );
        assert!(p.exists(config));
    }
    assert_eq!(
        fs::read_to_string(p.dir.join("build/doc/html/index.html")).unwrap(),
        "previous"
    );
}

#[test]
fn missing_documentation_tools_fail_before_creating_outputs() {
    let p = Project::temporary("doc-tools");
    p.write("src/bin/main.c", "int main() {}\n")
        .write("docs/mrdocs.yml", "")
        .write("docs/mrdocs.yaml", "")
        .write("docs/conf.py", "")
        .write("docs/project.qdocconf", "");
    for (args, tool) in [
        (&["doc"][..], "doxygen"),
        (&["doc", "--config", "docs/mrdocs.yml"], "mrdocs"),
        (&["doc", "--config", "docs/mrdocs.yaml"], "mrdocs"),
        (
            &["doc", "--config", "docs/project.qdocconf"],
            "qdoc6 or qdoc",
        ),
        (&["doc", "--config", "docs/conf.py"], "sphinx-build"),
    ] {
        let out = Command::new(easypp())
            .current_dir(&p.dir)
            .env("PATH", p.dir.join("empty"))
            .args(args)
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(
            text(&out).contains(&format!("{tool} on PATH")),
            "{}",
            text(&out)
        );
        assert!(!p.exists("build"));
    }
}

#[test]
fn mrdocs_extracts_headers_and_preserves_the_site_on_failure() {
    if !have("mrdocs") {
        return;
    }
    let p = Project::temporary("doc mrdocs");
    let header = "src/libs/money/money.hpp";
    p.write(header, HEADER).write(
        "docs/mrdocs.yml",
        "source-root: ..\ninput: [../src/libs]\ngenerator: xml\noutput: ../other\n",
    );
    let args = ["doc", "--config", "docs/mrdocs.yml"];
    let status = p.ok(&args);
    assert!(status.contains("build/doc/html/index.html"), "{status}");
    let index = p.dir.join("build/doc/html/index.html");
    let page = fs::read_to_string(&index).unwrap();
    assert!(page.contains("Total for all purchases"));
    assert!(!p.exists("other"));
    assert!(!p.exists("compile_commands.json"));
    for source in ["// empty\n", "#include \"missing.hpp\"\n"] {
        p.write(header, source);
        assert!(p.fails(&args).contains("mrdocs"));
        assert_eq!(fs::read_to_string(&index).unwrap(), page);
    }
}

#[test]
fn mrdocs_uses_build_flags_without_writing_dependency_files() {
    if !have("mrdocs") {
        return;
    }
    let p = Project::temporary("doc-db");
    p.write("src/libs/money/money.hpp", HEADER)
        .write("src/bin/main.cpp", "#include <money/money.hpp>\nint main() {}\n")
        .write("src/tests/check.cpp", "int main() {}\n")
        .write("docs/mrdocs.yaml", "source-root: ..\ninput: [../src/libs]\ncompilation-database: ../compile_commands.json\nmultipage: false\n");
    p.ok(&["build"]);
    let depfile = p.dir.join("build/debug/obj/bin/main.cpp.o.d");
    let before = fs::read(&depfile).unwrap();
    let status = p.ok(&["doc", "--config", "docs/mrdocs.yaml"]);
    assert!(status.contains("build/doc/html/reference.html"), "{status}");
    let page = fs::read_to_string(p.dir.join("build/doc/html/reference.html")).unwrap();
    assert!(page.contains("Total for all purchases"));
    assert_eq!(fs::read(depfile).unwrap(), before);
    assert!(!p.exists("build/debug/obj/tests/check.cpp.o.d"));
}

#[test]
fn doxygen_extracts_own_headers_and_only_reads_explicit_config() {
    if !have("doxygen") {
        return;
    }
    let p = Project::temporary("doc with spaces");
    p.write("src/libs/money/money.hpp", HEADER)
        .write("src/thirdparty/vendor.hpp", "int unrelated();")
        .write("Doxyfile", "PROJECT_NAME = CustomDoc\nINPUT = src/libs\nRECURSIVE = YES\nEXTRACT_ALL = YES\nGENERATE_LATEX = NO\n");
    let status = p.ok(&["doc"]);
    assert!(status.contains("build/doc/html/index.html"), "{status}");
    assert!(status.contains("build/doc/html/files.html"), "{status}");
    let xml = fs::read_to_string(p.dir.join("build/doc/xml/index.xml")).unwrap();
    assert!(xml.contains("total") && !xml.contains("unrelated"), "{xml}");
    let index = || fs::read_to_string(p.dir.join("build/doc/html/index.html")).unwrap();
    assert!(!index().contains("CustomDoc"));
    assert!(!p.exists("compile_commands.json"));
    let out = Command::new(easypp())
        .current_dir(p.dir.join("src"))
        .args(["doc", "--config", "../Doxyfile"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    assert!(index().contains("CustomDoc"));
    p.ok(&["clean"]);
    assert!(!p.exists("build/doc"));
}

#[test]
fn default_docs_honor_build_exclusions_and_skip_linked_sources() {
    if !have("doxygen") {
        return;
    }
    let p = Project::temporary("doc-selection");
    p.write("src/libs/money/money.hpp", HEADER)
        .write(
            "src/libs/money/examples/ignored.hpp",
            "int ignored_example();",
        )
        .write("src/libs/money/omit this.hpp", "int ignored_header();")
        .write("src/libs/money/.draft.hpp", "int ignored_draft();")
        .write("src/libs/money/.draft/api.hpp", "int ignored_folder();")
        .write("src/tests/skip.cpp", "int ignored_test();")
        .write("elsewhere/api.hpp", "int ignored_link();")
        .write(
            "easypp.conf",
            r#"exclude = ["src/libs/**/examples", "src/libs/money/omit *.hpp", "src/tests"]"#,
        );
    std::os::unix::fs::symlink("../../elsewhere", p.dir.join("src/libs/other")).unwrap();
    p.ok(&["doc"]);
    let xml = fs::read_to_string(p.dir.join("build/doc/xml/index.xml")).unwrap();
    assert!(xml.contains("total") && !xml.contains("ignored_"), "{xml}");

    fs::rename(p.dir.join("src"), p.dir.join("linked-src")).unwrap();
    std::os::unix::fs::symlink("linked-src", p.dir.join("src")).unwrap();
    assert!(p.fails(&["doc"]).contains("linked src"));
    assert_eq!(
        fs::read_to_string(p.dir.join("build/doc/xml/index.xml")).unwrap(),
        xml
    );
}

#[test]
fn doxygen_extracts_cuda_and_template_sources_without_compiling() {
    if !have("doxygen") {
        return;
    }
    let p = Project::temporary("doc-extensions");
    let extensions = ["cu", "cuh", "inc", "inl", "ipp", "tcc", "tpp"];
    for ext in extensions {
        p.write(
            &format!("src/libs/math/sample.{ext}"),
            &format!("/// API from {ext}.\nint sample_{ext}();\n"),
        );
    }
    p.ok(&["doc"]);
    let xml = fs::read_to_string(p.dir.join("build/doc/xml/index.xml")).unwrap();
    for ext in extensions {
        assert!(xml.contains(&format!(">sample_{ext}<")), "{xml}");
    }
    assert!(!p.exists("compile_commands.json"));
}

#[test]
fn an_empty_doxygen_run_keeps_the_last_successful_site() {
    if !have("doxygen") {
        return;
    }
    let p = Project::temporary("doc-empty");
    p.write("src/libs/money/money.hpp", HEADER);
    p.ok(&["doc"]);
    p.remove("src/libs/money/money.hpp");
    let error = p.fails(&["doc"]);
    assert!(error.contains("nothing to document"), "{error}");
    let xml = fs::read_to_string(p.dir.join("build/doc/xml/index.xml")).unwrap();
    assert!(xml.contains("total"));
    assert!(p.exists("build/doc/html/index.html"));
}

#[test]
fn sphinx_renders_cpp_and_preserves_previous_site_on_failure() {
    if !have("doxygen")
        || !have("sphinx-build")
        || !Command::new("python")
            .args(["-c", "import breathe"])
            .output()
            .is_ok_and(|out| out.status.success())
    {
        return;
    }
    let p = Project::temporary("doc-sphinx");
    p.write("src/libs/money/money.hpp", HEADER)
        .write("docs/conf.py", "import os\nproject = 'Checkout'\nextensions = ['breathe']\nbreathe_projects = {'checkout': os.environ['EASYPP_DOXYGEN_XML']}\nbreathe_default_project = 'checkout'\n")
        .write("docs/index.rst", "Checkout\n========\n\n.. doxygenfunction:: total\n");
    let args = ["doc", "--config", "docs/conf.py"];
    p.ok(&args);
    let index = p.dir.join("build/doc/html/index.html");
    let page = fs::read_to_string(&index).unwrap();
    assert!(page.contains("Total for all purchases"));
    let xml = p.dir.join("build/doc/xml/index.xml");
    let previous = fs::read(&xml).unwrap();
    p.write(
        "src/libs/money/money.hpp",
        "int renamed_total(int price);\n",
    );
    let error = p.fails(&args);
    assert!(
        error.contains("total") && error.contains("sphinx-build"),
        "{error}"
    );
    assert_eq!(fs::read_to_string(&index).unwrap(), page);
    assert_eq!(fs::read(&xml).unwrap(), previous);
    p.write("src/libs/money/money.hpp", HEADER);
    p.write("docs/conf.py", "raise RuntimeError('broken config')\n");
    assert!(p.fails(&args).contains("sphinx-build"));
    assert_eq!(fs::read_to_string(index).unwrap(), page);
}

#[test]
fn test_reference_includes_private_qt_slots_without_replacing_the_api() {
    if !have("doxygen") {
        return;
    }
    let p = Project::temporary("doc-qt-test");
    p.write("src/libs/money/money.hpp", HEADER);
    p.ok(&["doc"]);
    let index = p.dir.join("build/doc/xml/index.xml");
    let api = fs::read_to_string(&index).unwrap();
    assert!(p.fails(&["doc", "--tests"]).contains("src/tests"));
    p.fails(&["doc", "--tests", "--config", "Doxyfile"]);
    p.write(
        "src/tests/checkout.cpp",
        r#"#include <QTest>
class CheckoutTest : public QObject {
    Q_OBJECT
private slots:
    /// Verify that an empty cart costs nothing.
    void emptyCart() { QCOMPARE(total(0), 0); }
};
QTEST_MAIN(CheckoutTest)
"#,
    );
    p.ok(&["doc", "--tests"]);
    let page =
        fs::read_to_string(p.dir.join("build/doc-tests/html/classCheckoutTest.html")).unwrap();
    assert!(page.contains("emptyCart") && page.contains("empty cart costs nothing"));
    let tests = fs::read_to_string(p.dir.join("build/doc-tests/xml/index.xml")).unwrap();
    assert!(!tests.contains("money.hpp"));
    assert_eq!(fs::read_to_string(index).unwrap(), api);
    assert!(!p.exists("compile_commands.json"));
}

#[test]
fn test_reference_includes_file_local_cases() {
    if !have("doxygen") {
        return;
    }
    let p = Project::temporary("doc-local-tests");
    p.write(
        "src/tests/checkout.cpp",
        r#"namespace {
    /// An empty cart costs nothing.
    void empty_cart() {}
}
int main() { empty_cart(); }
"#,
    )
    .write("src/tests/coupon.c", "static void valid_coupon(void) {}\n");
    p.ok(&["doc", "--tests"]);
    let xml = fs::read_to_string(p.dir.join("build/doc-tests/xml/index.xml")).unwrap();
    for case in ["empty_cart", "valid_coupon"] {
        assert!(xml.contains(&format!(">{case}<")), "{xml}");
    }
}

#[test]
fn empty_or_linked_html_output_preserves_the_previous_site() {
    use std::os::unix::fs::PermissionsExt;
    let p = Project::temporary("doc-no-pages");
    p.write("src/bin/main.cpp", "int main() {}\n")
        .write("project.qdocconf", "")
        .write("build/doc/html/index.html", "previous")
        .write(
            "qdoc6",
            r#"#!/bin/sh
set -e
mkdir "$2/draft.html"
ln -s "$PWD/build/doc/html/index.html" "$2/link.html"
: > "$2/index.html"
"#,
        );
    fs::set_permissions(p.dir.join("qdoc6"), fs::Permissions::from_mode(0o755)).unwrap();
    let out = Command::new(easypp())
        .current_dir(&p.dir)
        .env("PATH", format!("{}:/usr/bin:/bin", p.dir.display()))
        .args(["doc", "--config", "project.qdocconf"])
        .output()
        .unwrap();
    assert!(
        !out.status.success() && text(&out).contains("no HTML pages"),
        "{}",
        text(&out)
    );
    assert_eq!(
        fs::read_to_string(p.dir.join("build/doc/html/index.html")).unwrap(),
        "previous"
    );
}

#[test]
fn qdoc_extracts_cpp_and_keeps_the_previous_site_on_a_missing_example() {
    if !have("qdoc6") && !have("qdoc") {
        return;
    }
    let p = Project::temporary("doc-qdoc");
    p.write(
        "src/bin/main.cpp",
        r#"/*!
    \page checkout.html
    \title Checkout
    Total for all purchases.
    \quotefromfile cart.cpp
    \skipto void emptyCart()
    \printuntil }
*/
"#,
    )
    .write("src/tests/cart.cpp", "void emptyCart() {}\n")
    .write(
        "docs/checkout (api).qdocconf",
        "project = Checkout\noutputformats = HTML\nsourcedirs = ../src/bin\nexampledirs = ../src/tests\n",
    );
    let args = ["doc", "--config", "docs/checkout (api).qdocconf"];
    p.ok(&args);
    let path = p.dir.join("build/doc/html/checkout.html");
    let page = fs::read_to_string(&path).unwrap();
    assert!(page.contains("Total for all purchases") && page.contains("emptyCart"));
    p.write("src/tests/cart.cpp", "void renamedCart() {}\n");
    let out = p.fails(&args);
    assert!(out.contains("skipto") && out.contains("exited"), "{out}");
    assert_eq!(fs::read_to_string(&path).unwrap(), page);

    // Projects can explicitly accept a known warning.
    let config = fs::read_to_string(p.dir.join(args[2])).unwrap();
    p.write(args[2], &format!("{config}warninglimit = 1\n"));
    p.ok(&args);
    assert!(!fs::read_to_string(path).unwrap().contains("emptyCart"));
}
