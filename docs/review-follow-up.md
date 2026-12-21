# Easypp priorities after the December review

This assessment compares [the review](https://gist.github.com/vinniefalco/2f59daa1296c3f8cc4f3852ba225528f)
of `ab8a2d0` with checkout `f2544a5`. The visibility changes and CI job
separation below have been implemented. See the [1.0 follow-up](#10-follow-up-from-the-two-code-reviews) for subsequent checks.

## 1. Make the ordinary workflow a release criterion

The [release workflow](../.github/workflows/release.yml) already packages an
x86-64 Linux archive, runs it on Ubuntu and Arch, and prepares a draft for a
version tag. On December 20, 2026 the [GitHub releases API](https://api.github.com/repos/tcanabrava/easypp/releases)
returned no published releases. Publish a tested archive and checksum, then
verify the public download path before announcing support.
Use the [classroom pilot](classroom-pilot.md) to check that someone starting
from the archive can create, run, break, fix and test a project without Rust
or a source checkout. Record manual interventions and time to the first passing test.

The [CI workflow](../.github/workflows/ci.yml) runs the beginner walkthrough,
the Linux suite, documentation and ReFrame independently. A ReFrame setup
failure fails its job while ordinary builds and installed consumer checks
can continue. The [development guide](development.md#reframe-checks)
describes how to reproduce the ReFrame checks locally.

## 2. Separate public compile requirements from final link requirements

The pinned Blockfall example reproduced the [benchmark](../paper/eval/cmake/CMakeLists.txt)
issue. At `f2544a5`, the exported `render` target exposed `game`, `pixelfont`
and SDL2. With [visibility inference](build.md#dependency-visibility),
`easypp export-cmake` generates these requirements automatically.

```cmake
target_link_libraries(render PUBLIC game)
target_link_libraries(render PRIVATE pixelfont PkgConfig::EASYPP_PC_sdl2)
```

A separate consumer included `render.hpp`, took the address of
`blockfall::draw` and linked only to `render`. A temporary compile definition
on `pixelfont` made leakage visible. Both new consumers built and ran.

| Blockfall export | Consumer inherits marker and SDL include path | Consumer links SDL directly |
| --- | --- | --- |
| Original static | Yes | Yes |
| Updated static | No | Yes |
| Updated shared | No | No |

[Installation tests](../tests/cli/install.rs) exercise a separate client using
native and CMake installs, public and private SDK flags, and ordinary and
`--static` pkg-config queries. The static package supplies link arguments
directly because `Requires.private` can still propagate compile flags.
The [consumer regressions](../paper/eval/visibility/README.md) cover ABI
settings, macro expansion, export guards and a relocated SDK. A limited set
of pkg-config providers also uses `Requires.internal` for relocation.
See the [pkg-config limitations](build.md#dependency-visibility).

The [build report tests](../tests/cli/reports.rs) switch between SDK
prefixes in a single build directory for each linkage and check that a
frozen build rejects the switch. The `switched_sdk` consumer regression
uses two archives with identical package names and versions. Before the
fix, the static client and library reported one-byte enums while the
second SDK reported four. Generated CMake files now check the recorded
ABI flags when resolving the dependency.

### Remaining limitations

- ABI checks depend on accurate pkg-config declarations. They cannot detect
  an SDK binary built with options its metadata omits. Inspect the selected
  package, toolchain and flags in the build report when comparing systems.
- Public header probes cover the current consumer flags. Check additional
  configurations for code selected by optional definitions and generators.
  A header that needs context from its includer can still require conservative
  propagation.

## 3. Qualify native packages one workflow at a time

[Native tests](../tests/native_host.rs) already exercise C and C++ programs,
paths with spaces, test failures, timeouts, rebuilds and cleanup. Package the
same binary tested on each host and repeat the walkthrough from a fresh
installation on Apple silicon with Apple Clang and Windows x64 with MSYS2
UCRT64 GCC. Add a missing-compiler diagnostic, a header edit that rebuilds
only its users, and an external dependency. Publish the exact combinations
that pass. Track MSVC, desktop frameworks and cross builds separately.

## 4. Use installed dependency metadata

The Asio KV example exposed a collision in the [system resolver](../crates/deps/src/system.rs).
An unrelated `json.pc` could supply compiler flags for `<boost/json.hpp>`.
The [system lookup](build.md#system-dependencies) now preserves the include
namespace and uses installed CMake component targets when available.
Boost is one test case for these rules.

On Linux with Boost 1.92.0 under `/usr`, the native build found headers in
`/usr/include` and no matching pkg-config packages. The CMake comparison
used `/usr/lib/cmake/Boost-1.92.0`.

| Component | Native search result | Boost CMake target on this host |
|---|---|---|
| Asio and System | Headers only | Interface targets using Boost headers |
| JSON | `-lboost_json` | JSON and Container, with their compile definitions |
| Program_options | `-lboost_program_options` | Program_options and Container, with their compile definitions |

Both Boost linkage variants supplied `BOOST_<COMPONENT>_NO_LIB` for the
compiled libraries. Shared variants also supplied `BOOST_<COMPONENT>_DYN_LINK`.
All three Asio KV tests passed with static Boost, shared Boost and Boost
package discovery disabled. Installed clients called the protocol library
without inheriting its private JSON or Container definitions.
The [prefix regression](../tests/cli/editor_tools.rs) uses a separate
synthetic package, Mosaic, to verify that one export picks up headers and
transitive definitions from each selected installation.

The [native regression](../tests/cli/incremental.rs) tests two SDKs with
identical linker filenames and different ABI names. Easypp compares the
ELF `DT_SONAME` of the SDK library next to the headers with the
`DT_NEEDED` entry in the linked output. This catches the original mixed
Boost installation when the headers have a companion library. It also
handles names such as `libmosaic_json.so.7` without interpreting the number
as a package release. A library dropped by `--as-needed` is ignored.

The [native host test](../tests/native_host.rs) builds a matching SDK,
changes its library identity, then repairs the link search path. The
[binary format tests](../crates/build/src/builder/library_identity/tests.rs)
exercise Mach-O install names, universal dylibs, PE imports, Windows import
libraries and DLL export names with LLVM cross-linkers on Linux.

Matching names cannot prove ABI compatibility. Static archives, unversioned
names, standalone header trees and runtime substitutions remain outside
this check. Header version macros have no common encoding across libraries.
Use an explicit selection for ambiguous providers or runtime plugins.
For projects needing arbitrary target-specific toolchains or language modes,
keep CMake export as the documented handoff and identify any settings it loses.

## 1.0 follow-up from the two code reviews

These checks use the issues recorded above as a checklist. The baseline
was `3f0089a` with example catalog `182132a`. The table distinguishes
local Linux results from work that still needs a release artifact or a
different host.

| Priority | Area | Result and remaining work |
| --- | --- | --- |
| BLOCKING | Reliability of the example suite | Fixed failure masking in [the catalog test](../tests/cli/examples.rs). Compiler errors and failed executables with dependency-like messages now fail the suite. The pinned catalog passed with loopback access and a writable copy of the Conan cache. MXE, Spack and vcpkg were unavailable and their examples were skipped. |
| HIGH | Public headers and shared flags | [Consumer tests](../paper/eval/visibility/README.md) cover private and public dependencies for native and CMake installs. Replacing an SDK with one that adds or overrides an ABI flag used to produce a working link and an incorrect runtime result. Generated CMake now compares the complete set of recognized ABI flags. |
| HIGH | Compiler overrides | The second pass reproduced a library installed with a different libstdc++ ABI from its advertised flags. The [ABI check](../crates/build/src/project/abi.rs) now rejects an explicit macro undefinition and checks split macro arguments before compilation. |
| HIGH | Toolchain discovery | The module scanner and compiler test wrappers share executable lookup. The tests exercise non-executable files and compiler-named cache symlinks. Keep package resolution generic and use binary identities where available. |
| MEDIUM | First use and automation | Completion generation works without a valid project environment. Option parsing still accepts the same command lines. Linux checks covered the starter project, grading, staged static and shared consumers, and a cached Conan install. |
| INFO | Documentation and CI | Both MrDocs extraction tests ran with release 2026.11.10. The local ReFrame tests passed with 4.11.1. The documentation and ReFrame jobs remain separate from the main build. |
| Pending | Distribution and portability | Repeat the classroom pilot and fresh-cache checks on the actual archive. Qualify Windows and macOS on their own hosts. Linux fixture tests cannot qualify MSVC or Apple Clang. |

A provider can omit ABI metadata, an application can choose macros unknown to
the producer, and a runtime loader can select a different binary. The checks
above cannot prove compatibility in those cases. Preserve the selected build
report when investigating a mismatch. CMake export remains the handoff for
projects that need more control over individual targets.

### Where inference stops

[In his review](https://gist.github.com/vinniefalco/2f59daa1296c3f8cc4f3852ba225528f),
Vinnie Falco asks how Easypp can recover decisions that source layout
alone cannot express. These are the boundaries for 1.0.

| Build decision | What works today | What needs an explicit choice |
| --- | --- | --- |
| Several packages install the same header | [Provider tests](../tests/cli/doctor.rs) switch between SDKs and check the selected header and build report. | Use `EASYPP_HEADER_PROVIDERS` to select an installed package when the default is unsuitable. |
| A dependency depends on configuration | [Incremental tests](../tests/cli/incremental.rs) add optional and shadowing headers. Public header probes use the active compiler settings. | Test each supported configuration. A probe cannot infer the options a future client will choose. |
| Binary compatibility | The [visibility matrix](../paper/eval/visibility/README.md) checks recognized ABI options for static and shared consumers. | SDK authors must describe the flags used to produce their binaries. An identical version string cannot guarantee identical layout. |
| Runtime plugins | Normal links and their dependencies can be inspected. | The host can select a plugin from user input at runtime. Specify and test deployment separately. |
| Interchangeable implementations | A project can exclude sources for unused platforms or pin a header provider. | Two implementations of the same symbol expose no reliable clue about the intended backend. Select the backend explicitly. |
| Different requirements per consumer | [Install tests](../tests/cli/install.rs) distinguish public usage, implementation details and final static link needs. | Build separate variants if consumers need incompatible object layouts. A shared compiled artifact has one ABI. |
| Different language modes | C++23 is the default. Scoped compile rules accept file-specific options. | A file option cannot describe the minimum standard for all users of a public template. Use explicit target requirements in the exported CMake project when needed. |

A small program using only the installed Boost.JSON header and the standard
library parsed a JSON number and printed `42` with plain `easypp run`, with
`--release --linkage shared` and with GCC in release mode. The shared option
selects project linkage. This probe does not establish which Boost binary a
loader will choose on a different host. Component versions, definitions and
transitive requirements still depend on upstream package metadata.

Keep release qualification focused on small projects and independent clients.
The specialized workflows retain their own tests. The Linux smoke tests
cannot substitute for a published binary, native platform qualification or
an observed first-use session with students.
