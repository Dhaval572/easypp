"""Build independent library consumers. Each run uses fresh directories."""

import argparse
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import tempfile


def write(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)


def run(root, *args, sdk_dir=None):
    if sdk_dir is None:
        sdk_dir = root / ("relocated" if (root / "relocated").exists() else "sdk")
    env = dict(
        os.environ,
        CC="clang",
        CXX="clang++",
        PKG_CONFIG_PATH=f"{root}/prefix/lib/pkgconfig:{sdk_dir}/pc",
        LD_LIBRARY_PATH=str(root / "prefix/lib"),
    )
    for var in (
        "DESTDIR",
        "CFLAGS",
        "CXXFLAGS",
        "CPPFLAGS",
        "LDFLAGS",
        "EASYPP_HEADER_PROVIDERS",
    ):
        env.pop(var, None)
    cmd = list(map(str, args))
    result = subprocess.run(
        cmd, cwd=root, env=env, text=True, capture_output=True, timeout=90
    )
    with (root / "log").open("a") as log:
        print("$", shlex.join(cmd), file=log)
        print(result.stdout, result.stderr, file=log)
        print("exit", result.returncode, file=log)
    result.check_returncode()
    return result.stdout.strip()


def sdk(root, flags="", libs=""):
    write(root / "sdk/include/probesdk/codec.h", "int codec(void);\n")
    write(
        root / "sdk/pc/probesdk.pc",
        f"""Name: probesdk
Description: private SDK for visibility checks
Version: 1
Cflags: -I${{pcfiledir}}/../include {flags}
Libs: {libs}
""",
    )


def project(root, header, source, expected="42", client=None):
    write(root / "src/libs/api/api.h", header + "\nint value(void);\n")
    write(root / "src/libs/api/api.cpp", '#include "api.h"\n' + source + "\n")
    client = client or f"""#include <api/api.h>
#include <stdio.h>
int main(void) {{
    printf("library=%d client=%d\\n", value(), (int)({expected}));
    return value() != (int)({expected});
}}
"""
    write(root / "src/bin/client.cpp", client)
    write(root / "consumer/main.cpp", client)
    write(
        root / "consumer/CMakeLists.txt",
        f"""cmake_minimum_required(VERSION 3.25)
project(consumer CXX)
find_package({root.name} CONFIG REQUIRED)
add_executable(client main.cpp)
target_link_libraries(client PRIVATE {root.name}::api)
""",
    )


def private_control(root):
    sdk(root, "-DPRIVATE_SETTING=1")
    project(
        root,
        "",
        """#include <probesdk/codec.h>
int value(void) { return 41 + PRIVATE_SETTING; }""",
    )
    guard = """#ifdef PRIVATE_SETTING
#error private SDK definition reached a client
#endif
"""
    for path in ("src/bin/client.cpp", "consumer/main.cpp"):
        write(root / path, guard + (root / path).read_text())


def short_enum(root):
    sdk(root, "-fshort-enums")
    project(
        root,
        "enum Status { idle, ready };",
        """#include <probesdk/codec.h>
int value(void) { return sizeof(enum Status); }""",
        "sizeof(enum Status)",
    )


def string_abi(root):
    sdk(root, "-D_GLIBCXX_USE_CXX11_ABI=0")
    project(
        root,
        "#include <string>\nstd::string label();",
        """#include <probesdk/codec.h>
std::string label() { return "test"; }
int value(void) { return 42; }""",
        client="""#include <api/api.h>
int main() { return label() != "test"; }
""",
    )


def forwarded_abi(root):
    string_abi(root)
    sdk(root, "-D_GLIBCXX_USE_CXX11_ABI=0 -Wp,-U_GLIBCXX_USE_CXX11_ABI")
    (root / "sdk").rename(root / "alternate")
    sdk(root, "-Wp,-DPRIVATE_SETTING=1,-D,_GLIBCXX_USE_CXX11_ABI=0")
    for path in (root / "src/bin/client.cpp", root / "consumer/main.cpp"):
        guard = "#ifdef PRIVATE_SETTING\n#error leaked SDK flag\n#endif\n"
        write(path, guard + path.read_text())


def bare_abi(root):
    string_abi(root)
    sdk(root, "-D_GLIBCXX_USE_CXX11_ABI")
    for path in (root / "src/bin/client.cpp", root / "consumer/main.cpp"):
        # Check before <string> can supply the platform default.
        guard = "#if _GLIBCXX_USE_CXX11_ABI != 1\n#error missing ABI flag\n#endif\n"
        write(path, guard + path.read_text())


def response_sdk(root):
    string_abi(root)
    sdk(root, "@${pcfiledir}/abi.rsp")
    write(root / "sdk/pc/abi.rsp", f'@"{root}/sdk/pc/inner flags.rsp"\n')
    write(root / "sdk/pc/inner flags.rsp", "-D_GLIBCXX_USE_CXX11_ABI=0\n")


def undefine_abi(root):
    string_abi(root)
    write(
        root / "easypp.conf",
        """[[compile]]
path = "src/libs/api/api.cpp"
flags = ["-U_GLIBCXX_USE_CXX11_ABI"]
""",
    )


def response_override(root):
    short_enum(root)
    write(root / "options.rsp", "@layout.rsp\n")
    write(root / "layout.rsp", "-fno-short-enums\n")
    write(
        root / "easypp.conf",
        """[[compile]]
path = "src/libs/api/api.cpp"
flags = ["@options.rsp"]
""",
    )


def conflicting_abi(root):
    short_enum(root)
    write(root / "sdk/include/othersdk/other.h", "")
    write(
        root / "sdk/pc/othersdk.pc",
        """Name: othersdk
Description: second SDK
Version: 1
Cflags: -I${pcfiledir}/../include -fno-short-enums
""",
    )
    source = root / "src/libs/api/api.cpp"
    write(source, "#include <othersdk/other.h>\n" + source.read_text())


def macro_sdk(root):
    sdk(root, "-DPUBLIC_SETTING=42")
    project(
        root,
        """#define SDK_HEADER <probesdk/codec.h>
#include SDK_HEADER
#ifndef PUBLIC_SETTING
#error missing SDK definition
#endif""",
        "int value(void) { return PUBLIC_SETTING; }",
        "PUBLIC_SETTING",
    )


def macro_header(root):
    write(root / "src/libs/api/private/detail.h", "#define DETAIL 42\n")
    project(
        root,
        '#define DETAIL_HEADER "private/detail.h"\n#include DETAIL_HEADER',
        "int value(void) { return DETAIL; }",
    )


def macro_sdk_private(root):
    macro_sdk(root)
    write(root / "src/libs/api/private/detail.h", "")
    header = root / "src/libs/api/api.h"
    write(
        header,
        header.read_text() + """#if PUBLIC_SETTING == 42
#define DETAIL_HEADER "private/detail.h"
#include DETAIL_HEADER
#endif
""",
    )


def client_override(root):
    short_enum(root)
    write(
        root / "easypp.conf",
        """[[compile]]
path = "src/bin/client.cpp"
flags = ["-fno-short-enums"]
""",
    )


def export_guard(root):
    write(root / "src/libs/api/private/detail.h", "#define DETAIL 42\n")
    project(
        root,
        '#ifdef api_EXPORTS\n#include "private/detail.h"\n#endif',
        "int value(void) { return 42; }",
    )


def readme(root):
    project(root, "", '#include "private/detail.h"\nint value(void) { return DETAIL; }')
    write(root / "src/libs/api/private/detail.h", "#define DETAIL 42\n")
    write(
        root / "src/libs/api/README.md",
        'Implementation example\n```c\n#include "private/detail.h"\n```\n',
    )


def unrelated_macro(root):
    private_control(root)
    source = root / "src/libs/api/api.cpp"
    write(
        source,
        "#define STANDARD_HEADER <stddef.h>\n#include STANDARD_HEADER\n"
        + source.read_text(),
    )


def codec(root, source, *flags):
    sdk(root, " ".join(flags), libs="-L${pcfiledir}/../lib -lprobe_codec")
    write(root / "sdk/codec.cpp", source)
    (root / "sdk/lib").mkdir()
    run(root, "clang++", "-fPIC", *flags, "-c", "sdk/codec.cpp", "-o", "codec.o")
    run(root, "ar", "rcs", "sdk/lib/libprobe_codec.a", "codec.o")


def sdk_pair(root, original, alternate):
    # Same package name and version, different binary layouts.
    source = "enum Status { idle, ready };\nint codec() { return sizeof(Status); }\n"
    codec(root, source, *alternate)
    (root / "sdk").rename(root / "alternate")
    codec(root, source, *original)
    project(
        root,
        "enum Status { idle, ready };",
        """#include <probesdk/codec.h>
int value() { return codec() == sizeof(Status) ? codec() : -1; }""",
        "sizeof(Status)",
    )


def switched_sdk(root):
    sdk_pair(root, ["-fshort-enums"], ["-fno-short-enums"])


def added_abi(root):
    sdk_pair(root, [], ["-fshort-enums"])


def overridden_abi(root):
    sdk_pair(root, ["-fshort-enums"], ["-fshort-enums", "-fno-short-enums"])


def moved_sdk(root):
    codec(root, "int codec(void) { return 42; }\n")
    project(
        root, "", "#include <probesdk/codec.h>\nint value(void) { return codec(); }"
    )


REJECTIONS = {
    macro_header: ("api.h includes private header", "private/detail.h"),
    macro_sdk_private: ("api.h includes private header", "private/detail.h"),
    client_override: (
        "incompatible ABI settings",
        "client.cpp",
        "-fshort-enums",
        "-fno-short-enums",
    ),
    undefine_abi: (
        "incompatible ABI settings",
        "api.cpp",
        "-D_GLIBCXX_USE_CXX11_ABI=0",
        "-U_GLIBCXX_USE_CXX11_ABI",
    ),
    response_override: (
        "incompatible ABI settings",
        "api.cpp",
        "-fshort-enums",
        "-fno-short-enums",
    ),
    conflicting_abi: (
        "incompatible ABI settings",
        "probesdk",
        "othersdk",
        "-fshort-enums",
        "-fno-short-enums",
    ),
}


def check(root, easypp, linkage, case, backend):
    if backend == "native":
        run(
            root,
            easypp,
            "install",
            "--release",
            "--linkage",
            linkage,
            "--prefix",
            root / "prefix",
        )
    else:
        run(root, easypp, "export-cmake", "--linkage", linkage)
        run(
            root,
            "cmake",
            "-S",
            ".",
            "-B",
            "export",
            "-G",
            "Ninja",
            "-DCMAKE_BUILD_TYPE=Release",
            "-DCMAKE_INSTALL_LIBDIR=lib",
            f"-DCMAKE_INSTALL_PREFIX={root}/prefix",
        )
        run(root, "cmake", "--build", "export", "--target", "install")

    if case in REJECTIONS:
        return ["FAIL", "-", "-", "-"]
    if case == moved_sdk:
        (root / "sdk").rename(root / "relocated")
    if case == bare_abi:
        # A dependency may spell the same setting differently on the client.
        sdk(root, "-D_GLIBCXX_USE_CXX11_ABI=1")

    def pkg_client():
        flags = run(root, "pkg-config", "--cflags", "--libs", "api")
        run(
            root, "clang++", "consumer/main.cpp", *shlex.split(flags), "-o", "pc-client"
        )
        return run(root, "./pc-client")

    def cmake_client():
        configure = [
            "cmake",
            "-S",
            "consumer",
            "-G",
            "Ninja",
            f"-DCMAKE_PREFIX_PATH={root}/prefix",
        ]
        run(root, *configure, "-B", "out")
        run(root, "cmake", "--build", "out")
        run(root, "./out/client")
        changes = {
            switched_sdk: "-fshort-enums",
            added_abi: "-fshort-enums",
            overridden_abi: "-fshort-enums",
            forwarded_abi: "-U_GLIBCXX_USE_CXX11_ABI",
            response_sdk: "-D_GLIBCXX_USE_CXX11_ABI=1",
        }
        if case not in changes:
            return

        try:
            if case == response_sdk:
                # The .pc file did not change. An ordinary build must recheck the ABI.
                write(root / "sdk/pc/inner flags.rsp", changes[case] + "\n")
                run(root, "cmake", "--build", "out")
            else:
                # Use a fresh cache so CMake looks up the other provider.
                run(root, *configure, "-B", "other", sdk_dir=root / "alternate")
        except subprocess.CalledProcessError as error:
            diagnostic = error.stderr
            if case == response_sdk:
                # Ninja can relay CMake's reconfiguration error on stdout.
                diagnostic += error.stdout
            if (
                linkage == "static"
                and "Incompatible ABI for probesdk" in diagnostic
                and changes[case] in diagnostic
            ):
                return
            raise
        if linkage == "static":
            raise RuntimeError(
                "CMake accepted an incompatible SDK for a static archive"
            )
        # A shared API has already linked its private codec.
        if case == response_sdk:
            return run(root, "./out/client")
        run(root, "cmake", "--build", "other")
        run(root, "./other/client")

    results = []
    for client in (lambda: run(root, "./prefix/bin/client"), pkg_client, cmake_client):
        try:
            client()
            results.append("ok")
        except (subprocess.CalledProcessError, RuntimeError) as error:
            print(error)
            results.append("FAIL")
    return ["ok", *results]


CASES = {
    case.__name__: case
    for case in (
        private_control,
        short_enum,
        string_abi,
        forwarded_abi,
        bare_abi,
        response_sdk,
        undefine_abi,
        response_override,
        conflicting_abi,
        client_override,
        macro_header,
        macro_sdk,
        macro_sdk_private,
        export_guard,
        readme,
        unrelated_macro,
        moved_sdk,
        switched_sdk,
        added_abi,
        overridden_abi,
    )
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("easypp", type=Path)
    parser.add_argument("--case", dest="cases", action="append", choices=CASES)
    parser.add_argument("--backend", choices=["native", "cmake"], default="native")
    parser.add_argument(
        "--keep", action="store_true", help="keep sources, binaries and command logs"
    )
    args = parser.parse_args()
    easypp = args.easypp.resolve()
    if not easypp.is_file() or not os.access(easypp, os.X_OK):
        parser.error(f"Cannot run {easypp}")
    base = Path(tempfile.mkdtemp(prefix="visibility-"))
    failed = False
    print("case                 linkage  install  program pkg-config  CMake")
    try:
        for name in args.cases or CASES:
            case = CASES[name]
            for linkage in ("static", "shared"):
                root = base / linkage / case.__name__
                root.mkdir(parents=True)
                case(root)
                try:
                    results = check(root, easypp, linkage, case, args.backend)
                except subprocess.CalledProcessError as error:
                    diagnostic = error.stdout + error.stderr
                    rejected = (
                        case in REJECTIONS
                        and error.cmd[0] == str(easypp)
                        and error.returncode == 1
                        and all(part in diagnostic for part in REJECTIONS[case])
                        and not (root / "prefix").exists()
                    )
                    results = ["rejected" if rejected else "FAIL", "-", "-", "-"]
                if "FAIL" in results:
                    failed = True
                    print((root / "log").read_text()[-2500:])
                print(
                    f"{case.__name__:20} {linkage:8} {results[0]:8} {results[1]:7} {results[2]:11} {results[3]}",
                    flush=True,
                )
    finally:
        if args.keep:
            print("Projects and logs:", base)
        else:
            shutil.rmtree(base)
    if failed and not args.keep:
        print("Run with --keep to inspect each project and its log.")
    return int(failed)


if __name__ == "__main__":
    raise SystemExit(main())
