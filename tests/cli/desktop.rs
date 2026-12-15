use super::support::*;

#[test]
#[ignore = "requires Qt 6 base development tools"]
fn qt_moc_regenerates_when_plugin_metadata_changes() {
    let project = Project::temporary("qt-plugin-metadata");
    let metadata = "src/libs/demo/demo.json";
    project
        .write(metadata, r#"{"name":"before"}"#)
        .write(
            "src/libs/demo/plugin.h",
            r#"#include <QObject>
class Demo : public QObject {
    Q_OBJECT
    Q_PLUGIN_METADATA(IID "org.easypp.Demo" FILE "demo.json")
};
"#,
        )
        .write(
            "src/bin/check.cpp",
            r#"#include <QCoreApplication>
#include <QJsonObject>
#include <QPluginLoader>

int main(int argc, char **argv)
{
    QCoreApplication app(argc, argv);
    QPluginLoader plugin(QString::fromLocal8Bit(argv[1]));
    const auto name = plugin.metaData().value("MetaData").toObject().value("name").toString();
    return name != QString::fromLocal8Bit(argv[2]);
}
"#,
        );
    let plugin = project.dir.join("build/shared/release/lib/libdemo.so");
    let run = |expected: &str| {
        project.ok(&[
            "run",
            "--release",
            "--linkage",
            "shared",
            "--",
            plugin.to_str().unwrap(),
            expected,
        ])
    };
    assert!(run("before").contains("Generating moc src/libs/demo/plugin.h"));
    assert!(!run("before").contains("Generating moc"));
    project.write(metadata, r#"{"name":"after"}"#);
    assert!(run("after").contains("Generating moc src/libs/demo/plugin.h"));
}

#[cfg(unix)]
#[test]
fn gettext_catalogs_are_generated_available_to_tests_and_installed() {
    if !have("msgfmt") {
        return;
    }
    let p = Project::temporary("gettext");
    let catalog = "po/fr/hello.po";
    let compiled = "locale/fr/LC_MESSAGES/hello.mo";
    let source = r#"#include <stdio.h>
#include <stdlib.h>
#include <string.h>

int main(void) {
    const char *data = getenv("XDG_DATA_DIRS");
    if (!data) return 1;
    size_t length = strcspn(data, ":");
    char path[4096];
    if (snprintf(path, sizeof(path), "%.*s/locale/fr/LC_MESSAGES/hello.mo",
            (int)length, data) >= (int)sizeof(path)) return 1;
    FILE *catalog = fopen(path, "rb");
    if (!catalog) return 1;
    unsigned char magic[4];
    size_t count = fread(magic, 1, sizeof(magic), catalog);
    fclose(catalog);
    return count != sizeof(magic) ||
        (memcmp(magic, "\xde\x12\x04\x95", 4) &&
         memcmp(magic, "\x95\x04\x12\xde", 4));
}
"#;
    p.write(catalog, "msgid \"hello\"\nmsgstr \"bonjour\"\n")
        .write("src/bin/check.c", source)
        .write("src/tests/check_catalog.c", source);
    let run = || p.ok(&["run", "--release"]);
    assert!(run().contains("Generating msgfmt"));
    assert!(!run().contains("Generating msgfmt"));
    assert!(p.ok(&["test", "--release"]).contains("1 passed; 0 failed"));
    let prefix = p.dir.join("prefix");
    p.ok(&["install", "--release", "--prefix", prefix.to_str().unwrap()]);
    assert!(prefix.join("share").join(compiled).is_file());

    if have("cmake") && have("ninja") {
        p.ok(&["export-cmake"]);
        run_cmake(
            &p,
            &[
                "-S",
                ".",
                "-B",
                "build-cmake",
                "-G",
                "Ninja",
                "-DCMAKE_BUILD_TYPE=Release",
                "-DCMAKE_INSTALL_LOCALEDIR=share/custom locale",
            ],
        );
        let build = |target| run_cmake(&p, &["--build", "build-cmake", "--target", target]);
        assert!(build("check_catalog").contains("LC_MESSAGES/hello.mo"));
        assert!(!build("check_catalog").contains("LC_MESSAGES/hello.mo"));
        let catalog_path = p.dir.join("build-cmake/share").join(compiled);
        assert!(catalog_path.is_file());
        let output = Command::new("ctest")
            .args(["--test-dir", "build-cmake", "--output-on-failure"])
            .current_dir(&p.dir)
            .env("XDG_DATA_DIRS", "/usr/local/share:/usr/share")
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output));
        p.write(catalog, "msgid \"hello\"\nmsgstr \"salut\"\n");
        assert!(build("check").contains("LC_MESSAGES/hello.mo"));
        assert!(
            fs::read(catalog_path)
                .unwrap()
                .windows(5)
                .any(|bytes| bytes == b"salut")
        );
        let prefix = p.dir.join("cmake-prefix");
        run_cmake(
            &p,
            &[
                "--install",
                "build-cmake",
                "--prefix",
                prefix.to_str().unwrap(),
            ],
        );
        assert!(
            prefix
                .join("share/custom locale/fr/LC_MESSAGES/hello.mo")
                .is_file()
        );
    }

    p.remove(catalog);
    p.ok(&["build", "--release"]);
    assert!(
        !p.dir
            .join("build/release/gen/share")
            .join(compiled)
            .exists()
    );
}

#[test]
fn qt_translation_catalogs_work_in_static_and_shared_libraries() {
    let Ok(bindir) = Command::new("pkg-config")
        .args(["--variable=bindir", "Qt6Core"])
        .output()
    else {
        return;
    };
    if !bindir.status.success() {
        return;
    }
    let bindir = String::from_utf8_lossy(&bindir.stdout);
    let bindir = Path::new(bindir.trim());
    if !["lconvert", "lrelease"]
        .into_iter()
        .all(|tool| bindir.join(tool).is_file() || have(tool) || have(&format!("{tool}-qt6")))
    {
        return;
    }
    let p = Project::temporary("qt-translations");
    p.write("src/libs/phrases/phrases.hpp", "int count();\n")
        .write(
            "src/libs/phrases/phrases.cpp",
            "#include \"phrases.hpp\"\nint count() { return 1; }\n",
        )
        .write(
            "src/bin/show.cpp",
            r#"#include "phrases/phrases.hpp"
#include <QtCore/QCoreApplication>
#include <cstdio>

int main(int argc, char **argv)
{
    QCoreApplication app(argc, argv);
    std::puts(qPrintable(QCoreApplication::translate("Phrases", "%n file(s)", nullptr, count())));
}
"#,
        )
        .write(
            "src/libs/phrases/i18n/en/easypp_fixture.po",
            r#"msgid ""
msgstr ""
"Content-Type: text/plain; charset=UTF-8\n"
"Plural-Forms: nplurals=2; plural=(n != 1);\n"
"X-Qt-Contexts: true\n"

#, qt-format
msgctxt "Phrases|"
msgid "%n file(s)"
msgid_plural "%n file(s)"
msgstr[0] "one file"
msgstr[1] "%n files"
"#,
        );

    let catalog = |language: &str, singular: &str, plural: &str| {
        format!(
            r#"<TS version="2.1" language="{language}">
<context><name>Phrases</name><message numerus="yes">
<source>%n file(s)</source><translation><numerusform>{singular}</numerusform><numerusform>{plural}</numerusform></translation>
</message></context></TS>"#
        )
    };
    let french = "src/libs/phrases/i18n/fr/easypp_fixture.ts";
    p.write(french, &catalog("fr", "un fichier", "%n fichiers"));
    p.write(
        "src/libs/phrases/i18n/en_US/easypp_fixture.ts",
        &catalog("en_US", "one US file", "%n US files"),
    );
    let run = |linkage: &str, language: &str| {
        let out = Command::new(easypp())
            .args(["run", "--release", "--linkage", linkage])
            .current_dir(&p.dir)
            .env("LANGUAGE", language)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
        text(&out)
    };
    let english = run("static", "en");
    assert!(english.contains("Generating lconvert"), "{english}");
    assert!(english.lines().any(|line| line == "one file"), "{english}");
    let regional = run("static", "en-Latn-US");
    assert!(
        regional.lines().any(|line| line == "one US file"),
        "{regional}"
    );
    let localized = run("shared", "fr_CA");
    assert!(
        localized.lines().any(|line| line == "un fichier"),
        "{localized}"
    );
    let fresh = run("shared", "fr_CA");
    assert!(!fresh.contains("Generating"), "{fresh}");
    p.write(french, &catalog("fr", "un document", "%n documents"));
    let changed = run("shared", "fr_CA");
    assert!(changed.contains("Generating lrelease"), "{changed}");
    assert!(!changed.contains("Generating lconvert"), "{changed}");
    assert!(
        changed.lines().any(|line| line == "un document"),
        "{changed}"
    );

    p.write(
        "src/bin/late.cpp",
        r#"#include <QCoreApplication>
#include <QLibrary>
#include <thread>

int main(int argc, char **argv)
{
    QCoreApplication app(argc, argv);
    bool loaded = false;
    std::thread loader([&] {
        QLibrary library(QString::fromLocal8Bit(argv[1]));
        library.setLoadHints(QLibrary::PreventUnloadHint);
        loaded = library.load();
    });
    loader.join();
    QCoreApplication::processEvents();
    return !loaded || QCoreApplication::translate("Phrases", "%n file(s)", nullptr, 1)
        != QStringLiteral("un document");
}
"#,
    );
    let output = Command::new(easypp())
        .args([
            "run",
            "--release",
            "--linkage",
            "shared",
            "late",
            "--",
            "./build/shared/release/lib/phrases",
        ])
        .current_dir(&p.dir)
        .env("LANGUAGE", "fr_CA")
        .env("QT_FORCE_STDERR_LOGGING", "1")
        .output()
        .unwrap();
    let diagnostics = text(&output);
    assert!(output.status.success(), "{diagnostics}");
    assert!(
        !diagnostics.contains("Cannot create children"),
        "{diagnostics}"
    );

    if have("cmake") && have("ninja") {
        p.write(
            "src/bin/own/main.cpp",
            r#"#include <QCoreApplication>
#include <cstdio>
int main(int argc, char **argv)
{
    QCoreApplication app(argc, argv);
    std::puts(qPrintable(QCoreApplication::translate("Phrases", "%n file(s)", nullptr, 1)));
}
"#,
        )
        .write(
            "src/bin/own/i18n/fr/own.ts",
            &catalog("fr", "une pièce", "%n pièces"),
        );
        let configure = |dir| {
            run_cmake(
                &p,
                &[
                    "-S",
                    ".",
                    "-B",
                    dir,
                    "-G",
                    "Ninja",
                    "-DCMAKE_BUILD_TYPE=Release",
                ],
            )
        };
        let build = |dir| run_cmake(&p, &["--build", dir, "-j2"]);
        let run = |dir, name, args: &[&str], language| {
            let out = Command::new(p.dir.join(dir).join(name))
                .args(args)
                .current_dir(&p.dir)
                .env("LANGUAGE", language)
                .env("QT_FORCE_STDERR_LOGGING", "1")
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", text(&out));
            text(&out)
        };

        p.ok(&["export-cmake"]);
        configure("cmake-static");
        build("cmake-static");
        for (locale, expected) in [
            ("en", "one file"),
            ("en-Latn-US", "one US file"),
            ("fr_CA", "un document"),
        ] {
            assert_eq!(run("cmake-static", "show", &[], locale).trim(), expected);
        }
        assert_eq!(run("cmake-static", "own", &[], "fr").trim(), "une pièce");
        assert!(build("cmake-static").contains("no work to do"));
        p.write(french, &catalog("fr", "un dossier", "%n dossiers"));
        let changed = build("cmake-static");
        assert!(changed.contains("/fr/easypp_fixture.qm"), "{changed}");
        assert!(!changed.contains("/en/easypp_fixture.ts"), "{changed}");
        assert_eq!(
            run("cmake-static", "show", &[], "fr_CA").trim(),
            "un dossier"
        );

        // The shared library still needs to load when the consumer only uses an inline API.
        p.write(
            "src/libs/phrases/phrases.hpp",
            "inline int count() { return 1; }\n",
        );
        p.remove("src/libs/phrases/phrases.cpp");
        p.write(french, &catalog("fr", "un document", "%n documents"));
        p.ok(&["export-cmake", "--force", "--linkage", "shared"]);
        configure("cmake-shared");
        build("cmake-shared");
        assert_eq!(
            run("cmake-shared", "show", &[], "fr_CA").trim(),
            "un document"
        );
        let library = p.dir.join("cmake-shared/libphrases.so");
        let diagnostics = run(
            "cmake-shared",
            "late",
            &[library.to_str().unwrap()],
            "fr_CA",
        );
        assert!(
            !diagnostics.contains("Cannot create children"),
            "{diagnostics}"
        );

        let prefix = p.dir.join("prefix");
        run_cmake(
            &p,
            &[
                "--install",
                "cmake-shared",
                "--prefix",
                prefix.to_str().unwrap(),
            ],
        );
        let consumer = Project::temporary("installed-qt-translations");
        consumer.write(
            "main.cpp",
            &fs::read_to_string(p.dir.join("src/bin/show.cpp")).unwrap(),
        );
        consumer.write(
            "CMakeLists.txt",
            "cmake_minimum_required(VERSION 3.25)\nproject(consumer LANGUAGES CXX)\nfind_package(p CONFIG REQUIRED)\nadd_executable(consumer main.cpp)\ntarget_link_libraries(consumer PRIVATE p::phrases)\n",
        );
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
            .env("LANGUAGE", "fr_CA")
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output));
        assert_eq!(text(&output).trim(), "un document");
    }
}

#[test]
fn a_kde_library_cannot_borrow_its_own_installed_headers() {
    if !have("g++") {
        return;
    }
    let project = Project::temporary("kde-self-dependency");
    project
        .write("src/libs/KF6Trial/trial.cpp", "#include <trial_export.h>\nint trial() { return 1; }\n")
        .write("sdk/include/trial_export.h", "")
        .write("sdk/lib/libKF6Trial.so.6", "")
        .write(
            "sdk/lib/cmake/KF6Trial/KF6TrialTargets.cmake",
            &format!(
                "add_library(KF6::TrialSDK SHARED IMPORTED)\nset_target_properties(KF6::TrialSDK PROPERTIES\n  INTERFACE_INCLUDE_DIRECTORIES \"{}/sdk/include\"\n  IMPORTED_LOCATION \"{}/sdk/lib/libKF6Trial.so.6\"\n)\n",
                project.dir.display(), project.dir.display(),
            ),
        );
    let output = Command::new(easypp())
        .current_dir(&project.dir)
        .env("CXX", "g++")
        .env("LIBRARY_PATH", project.dir.join("sdk/lib"))
        .args(["build", "--libs", "--release", "--linkage", "shared"])
        .output()
        .unwrap();
    let diagnostics = text(&output);
    assert!(!output.status.success(), "{diagnostics}");
    assert!(
        diagnostics.contains(
            "provider KF6::TrialSDK links an installed library with the same name as 'KF6Trial'"
        ),
        "{diagnostics}"
    );
    assert!(!diagnostics.contains("Compiling"), "{diagnostics}");

    project
        .write("src/libs/KF6Trial/trial.cpp", "int trial() { return 1; }\n")
        .write(
            "src/tests/client.cpp",
            "#include <trial_export.h>\nint main() {}\n",
        );
    let output = Command::new(easypp())
        .current_dir(&project.dir)
        .env("CXX", "g++")
        .env("LIBRARY_PATH", project.dir.join("sdk/lib"))
        .args(["test", "--release", "--linkage", "shared"])
        .output()
        .unwrap();
    let diagnostics = text(&output);
    assert!(!output.status.success(), "{diagnostics}");
    assert!(
        diagnostics.contains("client needs <trial_export.h>"),
        "{diagnostics}"
    );
    assert!(
        diagnostics.contains("Use a header from src/libs/KF6Trial"),
        "{diagnostics}"
    );

    // With no local collision, export must use the package discovered in this SDK.
    project.remove("src/libs/KF6Trial");
    let output = Command::new(easypp())
        .current_dir(&project.dir)
        .env("CXX", "g++")
        .env("LIBRARY_PATH", project.dir.join("sdk/lib"))
        .arg("export-cmake")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output));
    let cmake = fs::read_to_string(project.dir.join("CMakeLists.txt")).unwrap();
    assert!(cmake.contains("find_package(KF6Trial REQUIRED)"), "{cmake}");
}

#[test]
fn qt_source_can_include_the_moc_output_of_its_header() {
    if !have("pkg-config")
        || !Command::new("pkg-config")
            .args(["--exists", "Qt6Core"])
            .status()
            .is_ok_and(|status| status.success())
    {
        return;
    }
    let project = Project::temporary("qt-included-moc");
    project
        .write(
            "src/libs/counter/counter.hpp",
            "#pragma once\n#include <QObject>\n#ifdef __GNUC__\n#define DECLARE_COUNTER(Name) class Name : public QObject { Q_OBJECT };\nDECLARE_COUNTER(Counter)\n#endif\n",
        )
        .write(
            "src/libs/counter/counter.cpp",
            "#include \"counter.hpp\"\n#include \"moc_counter.cpp\"\n",
        )
        .write(
            "src/bin/check.cpp",
            "#include \"counter/counter.hpp\"\nint main() { Counter counter; return !counter.inherits(\"Counter\"); }\n",
        );
    let result = project.ok(&["run", "--release", "--linkage", "shared"]);
    assert!(result.contains("Generating moc predefines"), "{result}");
    assert!(result.contains("Generating moc"), "{result}");
    assert!(
        !result
            .lines()
            .any(|line| line.contains("Compiling") && line.contains("moc_counter.cpp")),
        "{result}"
    );
    let unchanged = project.ok(&["run", "--release", "--linkage", "shared"]);
    assert!(!unchanged.contains("Generating moc"), "{unchanged}");
}

#[test]
fn qt_moc_uses_the_compilers_implicit_header_paths() {
    if !have("pkg-config")
        || !Command::new("pkg-config")
            .args(["--exists", "Qt6Core"])
            .status()
            .is_ok_and(|status| status.success())
    {
        return;
    }
    let project = Project::temporary("qt-implicit-moc-headers");
    project
        .write("sdk/feature.h", "#define HAS_FEATURE 1\n")
        .write(
            "src/libs/counter/counter.hpp",
            "#pragma once\n#include <QObject>\n#include <feature.h>\nclass Counter : public QObject {\n    Q_OBJECT\n#if HAS_FEATURE\nQ_SIGNALS:\n    void changed();\n#endif\n};\n",
        )
        .write(
            "src/libs/counter/counter.cpp",
            "#include \"counter.hpp\"\n#include \"moc_counter.cpp\"\n",
        )
        .write(
            "src/bin/check.cpp",
            "#include <counter/counter.hpp>\nint main() { Counter counter; counter.changed(); }\n",
        );
    let output = Command::new(easypp())
        .current_dir(&project.dir)
        .env("CPLUS_INCLUDE_PATH", project.dir.join("sdk"))
        .args(["run", "--release", "--linkage", "shared"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output));
}

#[test]
fn qt_tests_run_headless_and_report_qt_warnings() {
    if !have("pkg-config")
        || !Command::new("pkg-config")
            .args(["--exists", "Qt6Test", "Qt6Widgets"])
            .status()
            .is_ok_and(|status| status.success())
    {
        return;
    }
    let project = Project::temporary("qt-test");
    project.write(
        "src/tests/line_edit_test.cpp",
        "#include <QTest>\n#include <QLineEdit>\n\nclass LineEditTest : public QObject {\n    Q_OBJECT\nprivate slots:\n    void types()\n    {\n        QLineEdit edit;\n        QTest::keyClicks(&edit, \"hello\");\n        QCOMPARE(edit.text(), QStringLiteral(\"hello\"));\n    }\n};\n\nQTEST_MAIN(LineEditTest)\n#include \"line_edit_test.moc\"\n",
    );
    let test = |platform: Option<&str>| {
        let mut command = Command::new(easypp());
        command
            .args(["test", "--release"])
            .current_dir(&project.dir)
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("QT_FORCE_STDERR_LOGGING");
        match platform {
            Some(platform) => command.env("QT_QPA_PLATFORM", platform),
            None => command.env_remove("QT_QPA_PLATFORM"),
        };
        command.output().unwrap()
    };
    let headless = test(None);
    assert!(headless.status.success(), "{}", text(&headless));
    assert!(text(&headless).contains("1 passed"), "{}", text(&headless));

    // The user's platform wins, and Qt's reason for failing reaches the report.
    let missing = test(Some("easypp-missing-platform"));
    assert!(!missing.status.success(), "{}", text(&missing));
    assert!(
        text(&missing).contains("easypp-missing-platform"),
        "{}",
        text(&missing)
    );
}

#[test]
#[ignore = "requires Qt 6 D-Bus development tools"]
fn qt_dbus_generates_proxy_and_typed_adaptor_from_the_same_xml() {
    let project = Project::temporary("qt-dbus");
    let schema = "src/bin/echo/dbus/Receiver/echo.xml";
    let types_header = "src/bin/echo/dbus/types.h";
    let types = "#pragma once\n#include <QList>\n#include <QStringList>\nusing EchoText = QList<QStringList>;\n";
    let xml = r#"<node><interface name="org.example.Echo">
    <method name="Echo"><arg type="aas" name="message" direction="in"/>
    <annotation name="org.qtproject.QtDBus.QtTypeName.In0" value="EchoText"/>
    <arg type="aas" name="reply" direction="out"/>
    <annotation name="org.qtproject.QtDBus.QtTypeName.Out0" value="EchoText"/></method>
    </interface></node>"#;
    project
        .write(schema, xml)
        .write(types_header, types)
        .write(
            "src/bin/echo/receiver.h",
            "#pragma once\n#include <QObject>\n#include <QStringList>\nclass Receiver : public QObject {\npublic:\n    QList<QStringList> Echo(const QList<QStringList> &message) { return message; }\n};\n",
        )
        .write(
            "src/bin/echo/main.cpp",
            r#"#include "dbus/echo_adaptor.h"
#include "dbus/echo_proxy.h"
#include <QCoreApplication>
int main(int argc, char **argv) {
    QCoreApplication app(argc, argv);
    Receiver receiver;
    EchoAdaptor adaptor(&receiver);
    const EchoText message{{QStringLiteral("hello")}};
    return adaptor.Echo(message) != message
        || QByteArray(org::example::Echo::staticInterfaceName()) != "org.example.Echo";
}
"#,
        );

    let build = || project.ok(&["run", "--release", "-j4"]);
    assert_eq!(build().matches("Generating qdbusxml2cpp").count(), 2);
    assert!(!build().contains("Generating qdbusxml2cpp"));
    project.write(
        types_header,
        &format!("{types}// Updated type declarations.\n"),
    );
    assert_eq!(build().matches("Generating qdbusxml2cpp").count(), 2);
    project.write(
        schema,
        &xml.replace("</interface>", "<signal name=\"Changed\"/></interface>"),
    );
    assert_eq!(build().matches("Generating qdbusxml2cpp").count(), 2);
    project.remove("build/release/gen/bin/echo/dbus/echo_proxy.h");
    assert_eq!(build().matches("Generating qdbusxml2cpp").count(), 1);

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
        let generated = "build-cmake/src/bin/echo/easypp-qt-dbus/echo/dbus";
        build();
        let output = Command::new(project.dir.join("build-cmake/echo"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output));
        assert!(!build().contains("Generating"));
        for (path, body) in [
            (types_header, format!("{types}// Updated again.\n")),
            (schema, xml.to_owned()),
        ] {
            project.write(path, &body);
            let output = build();
            assert!(
                output.contains("Generating easypp-qt-dbus/echo/dbus/echo_proxy.cpp"),
                "{output}"
            );
            assert!(
                output.contains("Generating easypp-qt-dbus/echo/dbus/echo_adaptor.cpp"),
                "{output}"
            );
        }
        project.remove(&format!("{generated}/echo_proxy.h"));
        let output = build();
        assert!(
            output.contains("Generating easypp-qt-dbus/echo/dbus/echo_proxy.cpp"),
            "{output}"
        );
        assert!(
            !output.contains("Generating easypp-qt-dbus/echo/dbus/echo_adaptor.cpp"),
            "{output}"
        );
    }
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
#[ignore = "requires Qt 6 Wayland and Wayland development tools"]
fn qt_wayland_generates_and_reuses_client_bindings() {
    let project = Project::temporary("qt-wayland");
    let protocols = Project::temporary("wayland protocol package");
    let installed = "share/example-wayland-protocols/nested/easypp-example.xml";
    let dependency = "share/example-wayland-protocols/nested/example-objects.xml";
    let local = "src/bin/wayland/protocols/easypp-example.xml";
    let xml = r#"<protocol name="easypp_example">
    <interface name="easypp_ping" version="1">
        <request name="destroy" type="destructor"/>
        <request name="attach"><arg name="object" type="object" interface="easypp_parent"/></request>
    </interface>
</protocol>"#;
    let objects = r#"<protocol name="example_objects"><interface name="easypp_parent" version="1">
                <request name="destroy" type="destructor"/>
            </interface></protocol>"#;
    protocols.write(dependency, objects).write(installed, xml);
    project.write(
        "src/bin/wayland/main.cpp",
        r#"#include <qwayland-easypp-example.h>
#include <cstring>
int main() {
    return std::strcmp(QtWayland::easypp_ping::interface()->name, "easypp_ping");
}
"#,
    );
    let easypp = |args: &[&str]| {
        let out = Command::new(easypp())
            .args(args)
            .env("XDG_DATA_DIRS", protocols.dir.join("share"))
            .current_dir(&project.dir)
            .output()
            .unwrap();
        let log = text(&out);
        assert!(out.status.success(), "{log}");
        log
    };
    let run = || easypp(&["run", "--release", "-j4"]);

    let first = run();
    assert_eq!(first.matches("Generating wayland-scanner").count(), 4);
    assert_eq!(first.matches("Generating qtwaylandscanner").count(), 2);
    assert!(!run().contains("Generating"));

    if have("cmake") && have("ninja") {
        easypp(&["export-cmake"]);
        let relocated = Project::temporary("relocated wayland protocols");
        relocated.write(dependency, objects).write(installed, xml);
        let out = Command::new("cmake")
            .args([
                "-S",
                ".",
                "-B",
                "build-cmake",
                "-G",
                "Ninja",
                "-DCMAKE_BUILD_TYPE=Release",
            ])
            .current_dir(&project.dir)
            .env("CC", "clang")
            .env("CXX", "clang++")
            .env("XDG_DATA_DIRS", relocated.dir.join("share"))
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
        let build = || run_cmake(&project, &["--build", "build-cmake", "-j4"]);
        build();
        let out = Command::new(project.dir.join("build-cmake/wayland"))
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
        assert!(!build().contains("Generating"));
        relocated.write(
            dependency,
            &objects.replace("version=\"1\"", "version=\"2\""),
        );
        let changed = build();
        assert!(changed.contains("Generating easypp-qt-wayland/wayland/wayland-protocols/wayland-example-objects-protocol.c"), "{changed}");
        assert!(
            !changed.contains("Generating easypp-qt-wayland/wayland/qwayland-"),
            "{changed}"
        );
        let generated =
            "build-cmake/src/bin/wayland/easypp-qt-wayland/wayland/qwayland-easypp-example.h";
        project.remove(generated);
        let recovered = build();
        assert!(
            recovered.contains("Generating easypp-qt-wayland/wayland/qwayland-easypp-example.h"),
            "{recovered}"
        );
        assert!(project.exists(generated));
    }

    project.write(local, &xml.replace("version=\"1\"", "version=\"2\""));
    let changed = run();
    assert_eq!(changed.matches("Generating").count(), 4);
    assert!(changed.contains(local), "{changed}");
    project.remove("build/release/gen/bin/wayland/qwayland-easypp-example.h");
    assert_eq!(run().matches("Generating qtwaylandscanner").count(), 1);
}

#[test]
#[ignore = "requires Qt 6 base development tools"]
fn qt_designer_form_with_multiline_root_builds() {
    let example = example_path("desktop/qt/qt-tasks");
    let p = Project::copy_example(&example);
    let form = "src/libs/window/mainwindow.ui";
    let text = fs::read_to_string(p.dir.join(form)).unwrap();
    p.write(form, &text.replace("<ui version", "<ui\n version"));
    p.ok(&["build", "-j4"]);
    assert!(p.exists("build/debug/bin/tasks"));
}

#[test]
#[ignore = "requires Qt 6 declarative development tools and Qt Quick runtime modules"]
fn qt_qml_resources_build_and_regenerate() {
    let p = Project::new("qt-qml");
    p.remove("src");
    let example = example_path("desktop/qt/qt-qml/src");
    assert!(
        Command::new("cp")
            .arg("-R")
            .arg(example)
            .arg(&p.dir)
            .status()
            .unwrap()
            .success()
    );
    let source = "src/bin/qml-counter/main.cpp";
    let main = fs::read_to_string(p.dir.join(source)).unwrap();
    let checks = r#"    if (!QFile::exists(label_resource) || !QFile::exists(":/custom/Legacy.qml")
        || QFile::exists(":/Legacy.qml")) {
        return 1;
    }
    QQmlApplicationEngine engine;"#;
    let main = main.replace("    QQmlApplicationEngine engine;", checks);
    p.write(
        source,
        &format!("#include <QtCore/QFile>\n#include \"labels/labels.hpp\"\n{main}"),
    );
    p.write(
        "src/libs/labels/labels.hpp",
        "#pragma once\ninline constexpr auto label_resource = \":/libs/labels/Label.qml\";\n",
    );
    p.write("src/libs/labels/Label.qml", "import QtQuick\nText {}\n");
    p.write(
        "src/bin/qml-counter/Legacy.qml",
        "import QtQuick\nItem {}\n",
    );
    p.write(
        "src/bin/qml-counter/custom.qrc",
        "<RCC><qresource prefix=\"/custom\"><file>Legacy.qml</file></qresource></RCC>\n",
    );

    let run = |command: &Path, args: &[&str]| {
        let out = Command::new(command)
            .args(args)
            .current_dir(&p.dir)
            .env("QT_QPA_PLATFORM", "offscreen")
            .env("CC", "clang")
            .env("CXX", "clang++")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{command:?} {args:?}:\n{}",
            text(&out)
        );
        text(&out)
    };
    let build_and_run = || run(Path::new(easypp()), &["run", "--release", "--", "--check"]);
    assert!(build_and_run().contains("rcc (QML)"));
    assert!(!build_and_run().contains("rcc (QML)"));
    p.write(
        "src/bin/qml-counter/qml/labels.js",
        "function counterText(count) { return ['Count:', count].join(' ') }\n",
    );
    assert!(build_and_run().contains("rcc (QML)"));
    assert!(!build_and_run().contains("rcc (QML)"));

    if have("cmake") && have("ninja") {
        p.ok(&["export-cmake"]);
        run(
            Path::new("cmake"),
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
        run(Path::new("cmake"), &["--build", "build-cmake"]);
        run(Path::new("./build-cmake/qml-counter"), &["--check"]);
    }
}

#[test]
#[ignore = "requires Qt 6 declarative development tools"]
fn qt_qml_named_library_registers_cpp_types_under_both_linkages() {
    let project = Project::temporary("qt-qml-library");
    project
        .write(
            "src/libs/counter/qml/qmldir",
            "module Easypp.Library\nexport 2.0\ntypeinfo easypp.qmltypes\nCounterView 2.0 CounterView.qml\n",
        )
        .write(
            "src/libs/counter/qml/CounterView.qml",
            "import QtQml\nQtObject { property int value: 8 }\n",
        )
        .write(
            "src/libs/counter/counter.h",
            r#"#pragma once
#include <QObject>
#include <QtQml/qqmlregistration.h>

class Counter : public QObject {
    Q_OBJECT
    QML_ELEMENT
    Q_PROPERTY(int value READ value CONSTANT)
public:
    int value() const { return 7; }
};
"#,
        )
        .write(
            "src/bin/check.cpp",
            r#"#include <counter/counter.h>
#include <QCoreApplication>
#include <QFile>
#include <QQmlComponent>
#include <QQmlEngine>
#include <QVariant>
#include <memory>

int main(int argc, char **argv) {
    QCoreApplication app(argc, argv);
    QQmlEngine engine;
    QQmlComponent component(&engine);
    component.setData("import Easypp.Library 2.0\nCounter {}", QUrl());
    std::unique_ptr<QObject> object(component.create());
    QQmlComponent view(&engine);
    view.setData("import Easypp.Library 2.0\nCounterView {}", QUrl());
    std::unique_ptr<QObject> qmlObject(view.create());
    return !object || object->property("value").toInt() != 7
        || !qmlObject || qmlObject->property("value").toInt() != 8
        || !QFile::exists(":/qt/qml/Easypp/Library/qmldir")
        || !QFile::exists(":/qt/qml/Easypp/Library/easypp.qmltypes");
}
"#,
        );
    for linkage in ["static", "shared"] {
        let run = || project.ok(&["run", "--release", "--linkage", linkage, "-j4"]);
        assert!(run().contains("Generating qmltyperegistrar"));
        assert!(!run().contains("Generating"));

        if have("cmake") && have("ninja") {
            project.ok(&["export-cmake", "--force", "--linkage", linkage]);
            let build = format!("cmake-{linkage}");
            run_cmake(
                &project,
                &[
                    "-S",
                    ".",
                    "-B",
                    &build,
                    "-G",
                    "Ninja",
                    "-DCMAKE_BUILD_TYPE=Release",
                ],
            );
            run_cmake(&project, &["--build", &build, "-j4"]);
            let output = Command::new(project.dir.join(&build).join("check"))
                .output()
                .unwrap();
            assert!(output.status.success(), "{}", text(&output));
            assert!(run_cmake(&project, &["--build", &build]).contains("no work to do"));

            let prefix = project.dir.join(format!("prefix-{linkage}"));
            run_cmake(
                &project,
                &["--install", &build, "--prefix", prefix.to_str().unwrap()],
            );
            let consumer = Project::temporary("installed-qml-library");
            consumer.write(
                "main.cpp",
                &fs::read_to_string(project.dir.join("src/bin/check.cpp")).unwrap(),
            );
            consumer.write(
                "CMakeLists.txt",
                "cmake_minimum_required(VERSION 3.25)\nproject(consumer LANGUAGES CXX)\nfind_package(p CONFIG REQUIRED)\nadd_executable(consumer main.cpp)\ntarget_link_libraries(consumer PRIVATE p::counter)\n",
            );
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
            run_cmake(&consumer, &["--build", "build", "-j2"]);
            let output = Command::new(consumer.dir.join("build/consumer"))
                .output()
                .unwrap();
            assert!(output.status.success(), "{}", text(&output));

            let pkg_path = std::env::var_os("PKG_CONFIG_PATH");
            let pkg_path = std::env::join_paths(
                std::iter::once(prefix.join("lib/pkgconfig"))
                    .chain(pkg_path.iter().flat_map(std::env::split_paths)),
            )
            .unwrap();
            let flags = Command::new("pkg-config")
                .args(["--cflags", "--libs", "counter"])
                .env("PKG_CONFIG_PATH", pkg_path)
                .output()
                .unwrap();
            assert!(flags.status.success(), "{}", text(&flags));
            let flags = String::from_utf8(flags.stdout).unwrap();
            let output = Command::new("clang++")
                .args(["-std=c++23", "main.cpp", "-o", "consumer-pc"])
                .args(flags.split_whitespace())
                .arg(format!("-Wl,-rpath,{}", prefix.join("lib").display()))
                .current_dir(&consumer.dir)
                .output()
                .unwrap();
            assert!(output.status.success(), "{}", text(&output));
            let output = Command::new(consumer.dir.join("consumer-pc"))
                .output()
                .unwrap();
            assert!(output.status.success(), "{}", text(&output));
        }
    }
}

#[test]
#[ignore = "requires Qt 6 declarative development tools and Qt metatype files"]
fn qt_qml_foreign_library_types_track_changes_in_the_provider() {
    let project = Project::temporary("qt-qml-foreign");
    let provider = "src/libs/models/model.h";
    let header = r#"#pragma once
#include <QSortFilterProxyModel>

class Model : public QSortFilterProxyModel {
    Q_OBJECT
    Q_PROPERTY(int modelCount READ modelCount CONSTANT)
public:
    int modelCount() const { return 7; }
};
"#;
    project
        .write(provider, header)
        .write(
            "src/libs/adapter/adapter.h",
            r#"#pragma once
#include <models/model.h>
#include <QtQml/qqmlregistration.h>

struct ModelForeign {
    Q_GADGET
    QML_FOREIGN(Model)
    QML_NAMED_ELEMENT(Model)
};
"#,
        )
        .write("src/libs/adapter/qml/qmldir", "module Easypp.Foreign\n");

    let typeinfo = project
        .dir
        .join("build/shared/release/gen/libs/adapter/easypp.qmltypes");
    let build = || project.ok(&["build", "--release", "--libs", "--linkage", "shared", "-j4"]);
    assert!(build().contains("Generating qmltyperegistrar"));
    let types = fs::read_to_string(&typeinfo).unwrap();
    assert!(types.contains("Easypp.Foreign/Model 1.0"));
    assert!(types.contains("name: \"modelCount\""));
    assert!(types.contains("name: \"QSortFilterProxyModel\""));
    assert!(!build().contains("Generating"));
    project.write(provider, &header.replace("modelCount", "modelSize"));
    assert!(build().contains("Generating qmltyperegistrar"));
    let types = fs::read_to_string(typeinfo).unwrap();
    assert!(types.contains("name: \"modelSize\""));
    assert!(!types.contains("name: \"modelCount\""));

    if have("cmake") && have("ninja") {
        project.ok(&["export-cmake", "--linkage", "shared"]);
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
        let build = || run_cmake(&project, &["--build", "build-cmake", "-j4"]);
        build();
        let typeinfo = project
            .dir
            .join("build-cmake/src/libs/adapter/easypp-qml/adapter/easypp.qmltypes");
        let types = fs::read_to_string(&typeinfo).unwrap();
        assert!(types.contains("Easypp.Foreign/Model 1.0"), "{types}");
        assert!(types.contains("name: \"modelSize\""), "{types}");
        assert!(types.contains("name: \"QSortFilterProxyModel\""), "{types}");
        project.write(provider, header);
        assert!(build().contains("Automatic QML type registration"));
        let types = fs::read_to_string(&typeinfo).unwrap();
        assert!(types.contains("name: \"modelCount\""), "{types}");
        assert!(!types.contains("name: \"modelSize\""), "{types}");
    }
}

#[test]
#[ignore = "requires Qt 6 Shader Tools"]
fn qt_shaders_rebuild_when_an_include_changes() {
    let project = Project::temporary("qt shaders");
    let include = "src/bin/check/shaders/colors.glsl";
    project
        .write(
            "src/bin/check/main.cpp",
            r#"#include <QCoreApplication>
#include <QFile>

int main(int argc, char **argv) {
    QCoreApplication app(argc, argv);
    QFile shader(":/shaders/effects/sample.frag.qsb");
    return !shader.open(QIODevice::ReadOnly) || shader.readAll().isEmpty();
}
"#,
        )
        .write(
            "src/bin/check/shaders/effects/sample.frag",
            r#"#version 440
#extension GL_GOOGLE_include_directive: enable
#include "../tint.glsl"

layout(location = 0) out vec4 color;

void main() { color = tint(); }
"#,
        )
        .write(
            "src/bin/check/shaders/tint.glsl",
            "#include \"colors.glsl\"\n",
        )
        .write(include, "vec4 tint() { return vec4(1, 0, 0, 1); }\n");

    let run = || project.ok(&["run", "-j4"]);
    assert!(run().contains("Generating qsb"));
    assert!(!run().contains("Generating"));
    project.write(include, "vec4 tint() { return vec4(0, 1, 0, 1); }\n");
    let output = run();
    assert!(output.contains("Generating qsb"));
    assert!(output.contains("Generating rcc (shaders)"));
    assert!(!run().contains("Generating"));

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
        let run = || {
            let output = Command::new(project.dir.join("build-cmake/check"))
                .output()
                .unwrap();
            assert!(output.status.success(), "{}", text(&output));
        };
        let pack = project.dir.join(
            "build-cmake/src/bin/check/easypp-qt-shaders/check/Release/0/shaders/effects/sample.frag.qsb",
        );
        build();
        run();
        assert!(build().contains("no work to do"));
        let original = fs::read(&pack).unwrap();

        let added = "src/bin/check/shaders/new color.glsl";
        project
            .write(include, "#include \"new color.glsl\"\n")
            .write(added, "vec4 tint() { return vec4(0, 0, 1, 1); }\n");
        let output = build();
        assert!(output.contains("sample.frag.qsb"), "{output}");
        let updated = fs::read(&pack).unwrap();
        assert_ne!(original, updated);

        project.write(added, "vec4 tint() { return vec4(1, 0, 0, 1); }\n");
        let output = build();
        assert!(output.contains("sample.frag.qsb"), "{output}");
        assert_ne!(updated, fs::read(&pack).unwrap());
        run();
        assert!(build().contains("no work to do"));
    }
}

#[test]
#[ignore = "requires Qt 6 declarative tools, Qt Quick, and clang-tidy"]
fn qt_qml_named_module_registers_and_lints_cpp_types() {
    let p = Project::new("qt-qml-module");
    p.remove("src");
    let example = example_path("desktop/qt/qt-qml-module/src");
    assert!(
        Command::new("cp")
            .arg("-R")
            .arg(example)
            .arg(&p.dir)
            .status()
            .unwrap()
            .success()
    );
    let run = |command: &Path, args: &[&str]| {
        let out = Command::new(command)
            .args(args)
            .current_dir(&p.dir)
            .env("QT_QPA_PLATFORM", "offscreen")
            .env("CC", "clang")
            .env("CXX", "clang++")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{command:?} {args:?}:\n{}",
            text(&out)
        );
        text(&out)
    };
    let easypp = Path::new(easypp());
    let build = || run(easypp, &["run", "--release", "--", "--check"]);
    assert!(build().contains("qmltyperegistrar"));
    assert!(!build().contains("Generating"));
    let header = "src/bin/qml-counter/Counter.hpp";
    let contents = fs::read_to_string(p.dir.join(header)).unwrap();
    p.write(
        header,
        &contents.replace("QML_ELEMENT", "QML_NAMED_ELEMENT(Counter)"),
    );
    assert!(build().contains("qmltyperegistrar"));
    assert!(run(easypp, &["lint", "--release"]).contains("QML in qml-counter"));
    if have("cmake") && have("ninja") {
        p.ok(&["export-cmake"]);
        run(
            Path::new("cmake"),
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
        run(Path::new("cmake"), &["--build", "build-cmake"]);
        run(Path::new("./build-cmake/qml-counter"), &["--check"]);
    }
    let main = "src/bin/qml-counter/qml/Main.qml";
    let contents = fs::read_to_string(p.dir.join(main)).unwrap();
    p.write(
        main,
        &contents.replace("counter.value", "counter.missingProperty"),
    );
    let diagnostics = p.fails(&["lint", "--release"]);
    assert!(
        diagnostics.contains("src/bin/qml-counter/qml/Main.qml"),
        "{diagnostics}"
    );
    assert!(diagnostics.contains("missingProperty"), "{diagnostics}");

    p.write(main, &format!("import Easypp.Fixture.Missing\n{contents}"));
    let out = Command::new(easypp)
        .args(["run", "--release", "--", "--check"])
        .current_dir(&p.dir)
        .env("QT_QPA_PLATFORM", "offscreen")
        .env_remove("QT_FORCE_STDERR_LOGGING")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    let diagnostics = text(&out);
    assert!(
        diagnostics.contains("module \"Easypp.Fixture.Missing\" is not installed"),
        "{diagnostics}"
    );
    assert!(
        diagnostics.contains("QML module 'Easypp.Fixture.Missing' was unavailable at runtime"),
        "{diagnostics}"
    );
    assert!(diagnostics.contains("QML_IMPORT_PATH"), "{diagnostics}");
}

/// Exercises real KConfig output, including its generated Q_OBJECT class,
/// transitive library headers, schema edits and recovery of either output.

#[test]
#[ignore = "requires Qt6 and KDE Frameworks 6 development tools"]
fn kde_kconfig_incremental_build() {
    let p = Project::new("kconfig");
    p.write(
        "src/libs/prefs/options.kcfgc",
        "File=options.kcfg\nClassName=Options\nSingleton=true\nGenerateProperties=true\n",
    );
    let schema = |n| {
        format!(
            r#"<?xml version="1.0"?><kcfg xmlns="http://www.kde.org/standards/kcfg/1.0"><kcfgfile name="easypp-test"/><group name="General"><entry name="Count" type="Int"><default>{n}</default></entry></group></kcfg>"#
        )
    };
    p.write("src/libs/prefs/options.kcfg", &schema(7));
    p.write(
        "src/libs/prefs/prefs.h",
        "#pragma once\n#include \"options.h\"\nint count();\n",
    );
    p.write(
        "src/libs/prefs/prefs.cpp",
        "#include \"prefs.h\"\nint count() { return Options::count(); }\n",
    );
    p.write("src/bin/check.cpp", "#include <QCoreApplication>\n#include <cstdlib>\n#include \"prefs/prefs.h\"\nint main(int argc, char **argv) { QCoreApplication app(argc, argv); return count() == std::atoi(argv[1]) ? 0 : 1; }\n");
    let first = p.ok(&["run", "check", "--", "7"]);
    assert!(first.contains("kconfig"), "{first}");
    assert!(!p.ok(&["build"]).contains("Generating"));
    p.write("src/libs/prefs/options.kcfg", &schema(9));
    assert!(p.ok(&["run", "check", "--", "9"]).contains("Generating"));
    p.remove("build/debug/gen/libs/prefs/options.h");
    assert!(p.ok(&["run", "check", "--", "9"]).contains("Generating"));
    p.remove("build/debug/gen/libs/prefs/options.cpp");
    assert!(p.ok(&["run", "check", "--", "9"]).contains("Generating"));
    p.write(
        "src/libs/prefs/options.kcfgc",
        "File=missing.kcfg\nClassName=Options\n",
    );
    assert!(p.fails(&["build"]).contains("does not exist"));
}

#[test]
#[ignore = "requires GLib development tools"]
fn glib_resources_build_and_regenerate() {
    let p = Project::new("glib-resources");
    p.remove("src/bin/hello.cpp");
    p.write("src/bin/check/app.gresource.xml",
        "<gresources><gresource prefix=\"/demo\"><file>message &amp; data.txt</file></gresource></gresources>\n");
    let resource = "src/bin/check/message & data.txt";
    p.write(resource, &"a".repeat(6_000));
    p.write(
        "src/bin/check/main.c",
        r#"
#include <gio/gio.h>
int main(void) {
    GBytes *bytes = g_resources_lookup_data("/demo/message & data.txt", 0, NULL);
    if (!bytes) return 1;
    g_bytes_unref(bytes);
    return 0;
}
"#,
    );
    assert!(p.ok(&["run", "check"]).contains("glib-compile-resources"));
    let info = p.ok(&["info"]);
    assert!(
        info.contains("GResource src/bin/check/app.gresource.xml"),
        "{info}"
    );
    assert!(!info.contains("qt: gresource"), "{info}");
    assert!(!p.ok(&["build"]).contains("Generating"));
    p.write(resource, &"b".repeat(6_000));
    assert!(p.ok(&["run", "check"]).contains("glib-compile-resources"));
    assert!(!p.ok(&["build"]).contains("Generating"));

    if have("cmake") && have("ninja") {
        p.ok(&["export-cmake"]);
        let cmake = |args: &[&str]| {
            let out = Command::new("cmake")
                .args(args)
                .current_dir(&p.dir)
                .env("CC", "clang")
                .env("CXX", "clang++")
                .output()
                .unwrap();
            assert!(out.status.success(), "cmake {args:?}:\n{}", text(&out));
            text(&out)
        };
        cmake(&["-S", ".", "-B", "build-cmake", "-G", "Ninja"]);
        assert!(cmake(&["--build", "build-cmake"]).contains("Generating"));
        assert!(!cmake(&["--build", "build-cmake"]).contains("Generating"));
        p.write(resource, &"c".repeat(6_000));
        assert!(cmake(&["--build", "build-cmake"]).contains("Generating"));
    }
}
