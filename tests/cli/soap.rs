use super::support::*;

const WSDL: &str = include_str!("../fixtures/soap/weather.wsdl");
const XSD: &str = include_str!("../fixtures/soap/weather.xsd");
const C_CLIENT: &str = "#include \"soapH.h\"\n#include \"WeatherBinding.nsmap\"\nint main(void) { struct soap *ctx = soap_new(); if (!ctx) return 1; soap_free(ctx); return 0; }\n";

#[test]
fn generic_soap_headers_require_an_explicit_backend() {
    let p = Project::temporary("ambiguous-soap");
    p.write(
        "src/bin/weather/main.cpp",
        "#include \"weather.h\"\nint main() {}\n",
    )
    .write("src/bin/weather/weather.wsdl", WSDL)
    .write("src/bin/weather/weather.xsd", XSD);
    let out = p.fails(&["info"]);
    assert!(
        out.contains("ambiguous SOAP header") && out.contains("easypp.conf"),
        "{out}"
    );
}

#[test]
fn kdsoap_uses_the_generated_include_to_select_the_wsdl() {
    if !(have("kdwsdl2cpp") || have("kdwsdl2cpp-qt6")) || !have("pkg-config") {
        return;
    }
    let p = Project::temporary("kdsoap");
    p.write("src/libs/weather/weather.wsdl", WSDL)
        .write("src/libs/weather/weather.xsd", XSD)
        .write("src/libs/weather/weather.hpp", "#include \"wsdl_weather.h\"\n")
        .write(
            "src/bin/demo.cpp",
            "#include <QCoreApplication>\n#include \"weather/weather.hpp\"\nint main(int argc, char **argv) { QCoreApplication app(argc, argv); WeatherService service; return 0; }\n",
        );
    let out = p.ok(&["run", "--release"]);
    assert!(out.contains("Generating kdwsdl2cpp"), "{out}");
    assert!(!p.ok(&["build", "--release"]).contains("Generating"));
    p.write(
        "src/libs/weather/weather.xsd",
        &format!("{XSD}\n<!-- changed -->\n"),
    );
    assert!(
        p.ok(&["run", "--release"])
            .contains("Generating kdwsdl2cpp")
    );
    let mut programs = vec!["demo"];
    if have("wsdl2h")
        && have("soapcpp2")
        && Command::new("pkg-config")
            .args(["--exists", "gsoap"])
            .status()
            .is_ok_and(|status| status.success())
    {
        p.write("src/bin/c-client/weather.wsdl", WSDL)
            .write("src/bin/c-client/weather.xsd", XSD)
            .write("src/bin/c-client/main.c", C_CLIENT);
        assert!(
            p.ok(&["run", "--release", "c-client"])
                .contains("Generating soapcpp2")
        );
        programs.push("c-client");
    }
    check_cmake(&p, &programs);
    p.ok(&[
        "install",
        "--release",
        "--prefix",
        p.dir.join("native-prefix").to_str().unwrap(),
    ]);
    assert!(p.exists("native-prefix/include/weather/wsdl_weather.h"));
    let config = fs::read_to_string(p.dir.join("native-prefix/lib/cmake/p/pConfig.cmake")).unwrap();
    assert!(
        config.contains("IMPORTED_LINK_INTERFACE_LANGUAGES CXX"),
        "{config}"
    );
    if have("cmake") && have("ninja") {
        cmake(
            &p,
            &[
                "--install",
                "build-cmake",
                "--prefix",
                p.dir.join("cmake-prefix").to_str().unwrap(),
            ],
        );
        assert!(p.exists("cmake-prefix/include/weather/wsdl_weather.h"));
        let consumer = Project::temporary("installed-kdsoap-consumer");
        consumer
            .write(
                "main.cpp",
                &fs::read_to_string(p.dir.join("src/bin/demo.cpp")).unwrap(),
            )
            .write(
                "CMakeLists.txt",
                r#"
cmake_minimum_required(VERSION 3.25)
project(consumer LANGUAGES CXX)
find_package(p CONFIG REQUIRED)
add_executable(consumer main.cpp)
target_link_libraries(consumer PRIVATE p::weather)
"#,
            );
        for prefix in ["native-prefix", "cmake-prefix"] {
            cmake(
                &consumer,
                &[
                    "-S",
                    ".",
                    "-B",
                    prefix,
                    "-G",
                    "Ninja",
                    &format!("-DCMAKE_PREFIX_PATH={}", p.dir.join(prefix).display()),
                ],
            );
            cmake(&consumer, &["--build", prefix]);
            assert!(
                Command::new(consumer.dir.join(prefix).join("consumer"))
                    .status()
                    .unwrap()
                    .success()
            );
        }
    }
}

#[test]
fn gsoap_selects_c_and_cpp_clients_and_accepts_an_explicit_wsdl() {
    if !have("wsdl2h") || !have("soapcpp2") || !have("pkg-config") {
        return;
    }
    let p = Project::temporary("gsoap");
    p.write("src/bin/c-client/weather.wsdl", WSDL)
        .write("src/bin/c-client/weather.xsd", XSD)
        .write("src/bin/c-client/main.c", C_CLIENT)
        .write("src/bin/cpp-client/weather.wsdl", WSDL)
        .write("src/bin/cpp-client/weather.xsd", XSD)
        .write(
            "src/bin/cpp-client/main.cpp",
            "#include \"soapWeatherBindingProxy.h\"\nint main() { WeatherBindingProxy proxy; return 0; }\n",
        );
    for name in ["c-client", "cpp-client"] {
        let out = p.ok(&["run", "--release", name]);
        assert!(
            out.contains("Generating wsdl2h") && out.contains("Generating soapcpp2"),
            "{out}"
        );
    }
    p.write("src/bin/c-client/unused.wsdl", WSDL);
    assert!(
        p.fails(&["build", "--release"])
            .contains("cannot choose a WSDL")
    );
    p.write(
        "easypp.conf",
        r#"
[[soap]]
wsdl = "src/bin/c-client/weather.wsdl"
backend = "gsoap"
header = "weather.h"
"#,
    );
    p.write(
        "src/bin/c-client/main.c",
        &C_CLIENT.replace("soapH.h", "weather.h"),
    );
    p.ok(&["run", "--release", "c-client"]);
    check_cmake(&p, &["c-client", "cpp-client"]);
}

fn check_cmake(p: &Project, programs: &[&str]) {
    if !have("cmake") || !have("ninja") {
        return;
    }
    p.ok(&["export-cmake"]);
    for args in [
        &[
            "-S",
            ".",
            "-B",
            "build-cmake",
            "-G",
            "Ninja",
            "-DCMAKE_BUILD_TYPE=Release",
        ][..],
        &["--build", "build-cmake"],
    ] {
        cmake(p, args);
    }
    for program in programs {
        let out = Command::new(p.dir.join("build-cmake").join(program))
            .output()
            .unwrap();
        assert!(out.status.success(), "{program}: {}", text(&out));
    }
}

fn cmake(p: &Project, args: &[&str]) {
    let out = Command::new("cmake")
        .args(args)
        .current_dir(&p.dir)
        .env("CC", "clang")
        .env("CXX", "clang++")
        .output()
        .unwrap();
    assert!(out.status.success(), "cmake {args:?}:\n{}", text(&out));
}
